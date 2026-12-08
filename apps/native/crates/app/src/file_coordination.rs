//! Coordinated writes of project files through the system's file
//! coordination (`NSFileCoordinator`), for the kernel's saves and the moves
//! of a recovery ([`pm_kernel::project_io::WriteCoordinator`] says what
//! that covers and what it does not).
//!
//! The system's call blocks until every other coordinated reader and writer
//! of the file is done and every program presenting it has answered. That
//! can be never (a program that hangs). So the call is made on a thread of
//! its own and the save waits for its turn only so long; then it cancels
//! the request and goes ahead without one.

use std::path::Path;
#[cfg(target_os = "macos")]
use std::ptr::NonNull;
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::{Condvar, Mutex};
#[cfg(target_os = "macos")]
use std::time::Duration;

#[cfg(target_os = "macos")]
use block2::RcBlock;
#[cfg(target_os = "macos")]
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2_foundation::{
    NSError, NSFileCoordinator, NSFileCoordinatorWritingOptions, NSFileManager, NSString, NSURL,
};
use pm_kernel::project_io::{SharedWriteCoordinator, TrashHook, WriteCoordinator};

/// How long a save waits for its turn before it goes ahead without one.
#[cfg(target_os = "macos")]
const WAIT: Duration = Duration::from_secs(5);

/// The system's file coordination, for the kernel.
#[cfg(target_os = "macos")]
pub fn system() -> SharedWriteCoordinator {
    SharedWriteCoordinator(Arc::new(System { wait: WAIT }))
}

/// Linux: a coordinated write is an exclusive `flock` on the place's
/// coordination lock in the user's lock folder ([`Flock`]), which every
/// Powermove instance and profile of this user takes around the steps that
/// move project files. The wait is bounded as on macOS.
#[cfg(target_os = "linux")]
pub fn system() -> SharedWriteCoordinator {
    SharedWriteCoordinator(Arc::new(Flock {
        root: pm_kernel::locks::user_lock_root().join("coordination"),
        wait: std::time::Duration::from_secs(5),
    }))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn system() -> SharedWriteCoordinator {
    struct Direct;
    impl WriteCoordinator for Direct {
        fn coordinate(&self, _: &Path, work: &mut dyn FnMut(bool)) {
            work(false);
        }
    }
    SharedWriteCoordinator(Arc::new(Direct))
}

/// Cross-process write coordination on Linux, where there is no
/// `NSFileCoordinator`: one lock file per place (the folder's device and
/// inode and the file name, [`pm_kernel::locks::local_lock_path`]), kept
/// apart from the project's open lock so a save never waits on its own
/// session. The lock is an open-file-description `flock`, released when the
/// work ends however it ends (the descriptor closes, also at a crash). A
/// writer that does not let go within `wait` is not waited for: the work
/// runs with `false`, as a macOS save does when coordination times out.
#[cfg(target_os = "linux")]
struct Flock {
    root: std::path::PathBuf,
    wait: std::time::Duration,
}

#[cfg(target_os = "linux")]
impl Flock {
    fn open(&self, path: &Path) -> Option<std::fs::File> {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)
            .ok()?;
        let lock = pm_kernel::locks::local_lock_path(&self.root, path).ok()?;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC)
            .open(lock)
            .ok()
    }

    /// The exclusive lock on `file`, waited for until `deadline`.
    fn take(file: &std::fs::File, deadline: std::time::Instant) -> bool {
        use std::os::fd::AsRawFd as _;
        let mut pause = std::time::Duration::from_millis(5);
        loop {
            // SAFETY: a live descriptor owned by `file`.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return true;
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::WouldBlock
                && error.raw_os_error() != Some(libc::EINTR)
            {
                return false;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            std::thread::sleep(pause.min(deadline - now));
            pause = (pause * 2).min(std::time::Duration::from_millis(50));
        }
    }
}

#[cfg(target_os = "linux")]
impl WriteCoordinator for Flock {
    fn coordinate(&self, path: &Path, work: &mut dyn FnMut(bool)) {
        let deadline = std::time::Instant::now() + self.wait;
        let held = self.open(path).filter(|file| Self::take(file, deadline));
        work(held.is_some());
        // Closing the descriptor releases the lock.
        drop(held);
    }
}

#[cfg(target_os = "macos")]
struct System {
    wait: Duration,
}

/// The person's Trash (`NSFileManager`'s `trashItemAtURL`), where the
/// kernel puts versions of a project a save no longer needs instead of
/// deleting them. An error where the volume has no Trash: the kernel then
/// leaves the file where it is and lists it.
#[cfg(target_os = "macos")]
pub fn trash() -> TrashHook {
    TrashHook(Arc::new(|path: &Path| {
        objc2::rc::autoreleasepool(|_| {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            let mut moved: Option<Retained<NSURL>> = None;
            NSFileManager::defaultManager()
                .trashItemAtURL_resultingItemURL_error(&url, Some(&mut moved))
                .map_err(|e| std::io::Error::other(e.localizedDescription().to_string()))?;
            Ok(moved
                .and_then(|url| url.path())
                .map_or_else(|| path.to_owned(), |p| p.to_string().into()))
        })
    }))
}

/// The person's Trash on Linux, by the freedesktop.org Trash specification:
/// the home trash (`$XDG_DATA_HOME/Trash`) for files on its volume, else the
/// volume's own `.Trash-$uid` so nothing is copied across volumes. An error
/// where neither can take the file: the kernel then leaves it where it is
/// and lists it, as on a Mac volume without a Trash.
#[cfg(target_os = "linux")]
pub fn trash() -> TrashHook {
    TrashHook(Arc::new(|path: &Path| {
        let home = std::env::var_os("HOME").ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "HOME is not set")
        })?;
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(home).join(".local/share"));
        trash_from(path, &data.join("Trash"))
    }))
}

#[cfg(target_os = "linux")]
fn trash_from(path: &Path, home_trash: &Path) -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let absolute = std::path::absolute(path)?;
    let device = std::fs::symlink_metadata(&absolute)?.dev();
    let home_device = home_trash
        .ancestors()
        .find_map(|dir| std::fs::metadata(dir).ok())
        .map(|m| m.dev());
    if home_device == Some(device) {
        return trash_into(&absolute, home_trash, &percent_encode_path(&absolute), now);
    }
    // Another volume: its top directory's per-user trash, with the original
    // location recorded relative to that directory.
    let top = volume_top(&absolute, device);
    let relative = absolute.strip_prefix(&top).unwrap_or(&absolute);
    let uid = unsafe { libc::getuid() };
    trash_into(
        &absolute,
        &top.join(format!(".Trash-{uid}")),
        &percent_encode_path(relative),
        now,
    )
}

/// The highest ancestor of `path` still on `device`.
#[cfg(target_os = "linux")]
fn volume_top(path: &Path, device: u64) -> std::path::PathBuf {
    use std::os::unix::fs::MetadataExt as _;
    let mut top = path.parent().unwrap_or(path);
    while let Some(parent) = top.parent() {
        if std::fs::metadata(parent).map(|m| m.dev()).ok() != Some(device) {
            break;
        }
        top = parent;
    }
    top.to_owned()
}

/// Moves `path` into `trash/files` and records it in `trash/info`. The
/// record is claimed first (exclusively), so two trashings of one name never
/// share it; a taken name gets a numeric suffix.
#[cfg(target_os = "linux")]
fn trash_into(
    path: &Path,
    trash: &Path,
    recorded: &str,
    now: i64,
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let (files, info) = (trash.join("files"), trash.join("info"));
    for dir in [&files, &info] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name")
    })?;
    for n in 0..1000 {
        let mut trashed = name.to_owned();
        if n > 0 {
            trashed.push(format!(".{n}"));
        }
        let candidate = files.join(&trashed);
        let mut record_name = trashed;
        record_name.push(".trashinfo");
        let record_path = info.join(record_name);
        if candidate.symlink_metadata().is_ok() {
            continue;
        }
        let mut record = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&record_path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let written = record
            .write_all(
                format!(
                    "[Trash Info]\nPath={recorded}\nDeletionDate={}\n",
                    trash_date(now)
                )
                .as_bytes(),
            )
            .and_then(|()| std::fs::rename(path, &candidate));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&record_path);
            return Err(e);
        }
        return Ok(candidate);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free trash name",
    ))
}

/// The specification's `DeletionDate`: local time as `YYYY-MM-DDThh:mm:ss`.
#[cfg(target_os = "linux")]
fn trash_date(seconds: i64) -> String {
    let seconds = seconds as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&seconds, &mut tm) }.is_null() {
        unsafe { libc::gmtime_r(&seconds, &mut tm) };
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(target_os = "linux")]
fn percent_encode_path(path: &Path) -> String {
    let mut out = String::new();
    for byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'/' | b'.' | b'-' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(all(test, target_os = "linux"))]
mod linux_trash_tests {
    use super::*;

    #[test]
    fn a_trashed_file_is_recorded_as_the_specification_says() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("My Cut.pmv");
        std::fs::write(&file, b"one").unwrap();
        let trash = dir.path().join("Trash");
        let moved = trash_from(&file, &trash).unwrap();
        assert_eq!(moved, trash.join("files/My Cut.pmv"));
        assert!(!file.exists());
        assert_eq!(std::fs::read(&moved).unwrap(), b"one");
        let record = std::fs::read_to_string(trash.join("info/My Cut.pmv.trashinfo")).unwrap();
        let mut lines = record.lines();
        assert_eq!(lines.next(), Some("[Trash Info]"));
        assert_eq!(
            lines.next().unwrap(),
            format!("Path={}", percent_encode_path(&file))
        );
        assert!(record.contains("My%20Cut.pmv"), "{record}");
        let date = lines.next().unwrap().strip_prefix("DeletionDate=").unwrap();
        let shape: String = date
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        assert_eq!(shape, "0000-00-00T00:00:00");
    }

    #[test]
    fn a_second_file_of_the_same_name_keeps_both() {
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path().join("Trash");
        let file = dir.path().join("cut.pmv");
        std::fs::write(&file, b"one").unwrap();
        let first = trash_from(&file, &trash).unwrap();
        std::fs::write(&file, b"two").unwrap();
        let second = trash_from(&file, &trash).unwrap();
        assert_eq!(second, trash.join("files/cut.pmv.1"));
        assert_eq!(std::fs::read(first).unwrap(), b"one");
        assert_eq!(std::fs::read(second).unwrap(), b"two");
        assert!(trash.join("info/cut.pmv.trashinfo").is_file());
        assert!(trash.join("info/cut.pmv.1.trashinfo").is_file());
    }

    #[test]
    fn a_file_that_is_gone_leaves_no_record() {
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path().join("Trash");
        assert!(trash_from(&dir.path().join("missing.pmv"), &trash).is_err());
        assert!(
            std::fs::read_dir(trash.join("info"))
                .map(|mut d| d.next().is_none())
                .unwrap_or(true)
        );
    }

    #[test]
    fn the_deletion_date_is_local_iso_time() {
        assert_eq!(trash_date(0).len(), 19);
        assert_eq!(&trash_date(86_400 * 366)[4..5], "-");
    }

    #[test]
    fn a_volume_top_is_an_ancestor_on_the_same_device() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.pmv");
        std::fs::write(&file, b"").unwrap();
        let device = std::fs::metadata(&file).unwrap().dev();
        let top = volume_top(&file, device);
        assert!(file.starts_with(&top));
        assert_eq!(std::fs::metadata(&top).unwrap().dev(), device);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn trash() -> TrashHook {
    TrashHook(Arc::new(|path: &Path| {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!("no Trash implementation for {}", path.display()),
        ))
    }))
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, PartialEq)]
enum Turn {
    Asking,
    Granted,
    GaveUp,
    Done,
}

#[cfg(target_os = "macos")]
type Shared = Arc<(Mutex<Turn>, Condvar)>;

/// The coordinator object on its way to the thread that asks. The asking
/// thread is the only one that uses it, apart from `cancel`, which the
/// system allows from any thread.
#[cfg(target_os = "macos")]
struct Asking(Retained<NSFileCoordinator>);
// SAFETY: see above; the object is not used from two threads at once
// except for `cancel`.
#[cfg(target_os = "macos")]
unsafe impl Send for Asking {}

/// Lets the write go when the work is over, however it ends.
#[cfg(target_os = "macos")]
struct Release(Shared);
#[cfg(target_os = "macos")]
impl Drop for Release {
    fn drop(&mut self) {
        let (turn, changed) = &*self.0;
        *turn.lock().unwrap_or_else(|e| e.into_inner()) = Turn::Done;
        changed.notify_all();
    }
}

#[cfg(target_os = "macos")]
impl WriteCoordinator for System {
    fn coordinate(&self, path: &Path, work: &mut dyn FnMut(bool)) {
        let shared: Shared = Arc::new((Mutex::new(Turn::Asking), Condvar::new()));
        let coordinator = objc2::rc::autoreleasepool(|_| NSFileCoordinator::new());
        let asking = Asking(coordinator.clone());
        let (theirs, file) = (shared.clone(), path.to_owned());
        let asked = std::thread::Builder::new()
            .name("pm-file-coordination".into())
            .spawn(move || objc2::rc::autoreleasepool(|_| {
                let asking = asking;
                let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
                let held = theirs.clone();
                let accessor = RcBlock::new(move |_: NonNull<NSURL>| {
                    let (turn, changed) = &*held;
                    let mut turn = turn.lock().unwrap_or_else(|e| e.into_inner());
                    // Granted after the save stopped waiting: not taken.
                    if *turn != Turn::Asking {
                        return;
                    }
                    *turn = Turn::Granted;
                    changed.notify_all();
                    // The write is held until the work is over.
                    while *turn != Turn::Done {
                        turn = changed.wait(turn).unwrap_or_else(|e| e.into_inner());
                    }
                });
                let mut error: Option<Retained<NSError>> = None;
                // Merging: a program that presents the file and holds
                // unsaved changes to it is asked to write them first.
                asking
                    .0
                    .coordinateWritingItemAtURL_options_error_byAccessor(
                        &url,
                        NSFileCoordinatorWritingOptions::ForMerging,
                        Some(&mut error),
                        &accessor,
                    );
                // Back without the accessor having run: refused or cancelled.
                let (turn, changed) = &*theirs;
                let mut turn = turn.lock().unwrap_or_else(|e| e.into_inner());
                if *turn == Turn::Asking {
                    *turn = Turn::GaveUp;
                    changed.notify_all();
                }
            }));
        let (turn, changed) = &*shared;
        let granted = asked.is_ok() && {
            let (mut now, _) = changed
                .wait_timeout_while(
                    turn.lock().unwrap_or_else(|e| e.into_inner()),
                    self.wait,
                    |turn| *turn == Turn::Asking,
                )
                .unwrap_or_else(|e| e.into_inner());
            if *now == Turn::Asking {
                *now = Turn::GaveUp;
            }
            *now == Turn::Granted
        };
        if !granted {
            coordinator.cancel();
        }
        {
            let _release = Release(shared.clone());
            work(granted);
        }
        if granted && let Ok(asked) = asked {
            let _ = asked.join();
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pm-file-coordination-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cut.pmv");
        std::fs::write(&file, b"project").unwrap();
        file
    }

    /// Another writer in a coordinated write of `file` for `hold`. Returns
    /// once it has the write; the receiver says when it let go.
    fn another_writer(file: &Path, hold: Duration) -> mpsc::Receiver<Instant> {
        let (has_it, wait_for_it) = mpsc::channel();
        let (let_go, released) = mpsc::channel();
        let file = file.to_owned();
        std::thread::spawn(move || objc2::rc::autoreleasepool(|_| {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
            let accessor = RcBlock::new(move |_: NonNull<NSURL>| {
                has_it.send(()).unwrap();
                std::thread::sleep(hold);
                let_go.send(Instant::now()).unwrap();
            });
            NSFileCoordinator::new().coordinateWritingItemAtURL_options_error_byAccessor(
                &url,
                NSFileCoordinatorWritingOptions::ForMerging,
                None,
                &accessor,
            );
        }));
        wait_for_it.recv().unwrap();
        released
    }

    #[test]
    fn a_save_waits_for_another_coordinated_writer_and_then_has_its_turn() {
        let file = scratch("waits");
        let released = another_writer(&file, Duration::from_millis(400));
        let mut ran = None;
        System {
            wait: Duration::from_secs(10),
        }
        .coordinate(&file, &mut |granted| ran = Some((granted, Instant::now())));
        let (granted, at) = ran.expect("the work ran");
        assert!(granted, "the write was granted once the other let go");
        assert!(at >= released.recv().unwrap(), "and not before");
        // And the write is given up afterwards: the next one is granted.
        let mut again = None;
        System {
            wait: Duration::from_secs(10),
        }
        .coordinate(&file, &mut |granted| again = Some(granted));
        assert_eq!(again, Some(true));
    }

    #[test]
    fn a_writer_that_does_not_let_go_is_waited_for_only_so_long() {
        let file = scratch("bounded");
        let released = another_writer(&file, Duration::from_secs(3));
        let asked = Instant::now();
        let mut ran = None;
        System {
            wait: Duration::from_millis(300),
        }
        .coordinate(&file, &mut |granted| ran = Some((granted, Instant::now())));
        let (granted, at) = ran.expect("the work ran all the same");
        assert!(!granted, "without a coordinated write");
        assert!(at - asked < Duration::from_secs(2), "{:?}", at - asked);
        assert!(
            at < released.recv().unwrap(),
            "while the other still held it"
        );
    }

    #[test]
    fn a_file_nobody_else_touches_is_granted_at_once() {
        let file = scratch("free");
        let asked = Instant::now();
        let mut ran = None;
        system()
            .0
            .coordinate(&file, &mut |granted| ran = Some(granted));
        assert_eq!(ran, Some(true));
        assert!(asked.elapsed() < Duration::from_secs(2));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_coordination_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn coordinator(dir: &Path, wait: Duration) -> Flock {
        Flock {
            root: dir.join("locks/coordination"),
            wait,
        }
    }

    /// Another instance's coordinated write of `file`, held for `hold`; the
    /// receiver says when it let go.
    fn another_writer(
        dir: &Path,
        file: &Path,
        hold: Duration,
    ) -> std::sync::mpsc::Receiver<Instant> {
        let (taken, wait_for_it) = std::sync::mpsc::channel();
        let (let_go, released) = std::sync::mpsc::channel();
        let (dir, file) = (dir.to_owned(), file.to_owned());
        std::thread::spawn(move || {
            coordinator(&dir, Duration::from_secs(10)).coordinate(&file, &mut |granted| {
                assert!(granted);
                taken.send(()).unwrap();
                std::thread::sleep(hold);
                let_go.send(Instant::now()).unwrap();
            });
        });
        wait_for_it.recv().unwrap();
        released
    }

    fn project(dir: &Path) -> std::path::PathBuf {
        let file = dir.join("Trip.pmv");
        std::fs::write(&file, b"v1").unwrap();
        file
    }

    #[test]
    fn a_file_nobody_else_touches_is_granted_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = project(dir.path());
        let asked = Instant::now();
        let mut ran = None;
        coordinator(dir.path(), Duration::from_secs(5)).coordinate(&file, &mut |g| ran = Some(g));
        assert_eq!(ran, Some(true));
        assert!(asked.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_save_waits_for_another_coordinated_writer_and_then_has_its_turn() {
        let dir = tempfile::tempdir().unwrap();
        let file = project(dir.path());
        let released = another_writer(dir.path(), &file, Duration::from_millis(300));
        let mut ran = None;
        coordinator(dir.path(), Duration::from_secs(10))
            .coordinate(&file, &mut |granted| ran = Some((granted, Instant::now())));
        let (granted, at) = ran.expect("the work ran");
        assert!(granted, "granted once the other let go");
        assert!(at >= released.recv().unwrap(), "and not before");
        let mut again = None;
        coordinator(dir.path(), Duration::from_secs(1)).coordinate(&file, &mut |g| again = Some(g));
        assert_eq!(again, Some(true), "and given up afterwards");
    }

    #[test]
    fn a_writer_that_does_not_let_go_is_waited_for_only_so_long() {
        let dir = tempfile::tempdir().unwrap();
        let file = project(dir.path());
        let released = another_writer(dir.path(), &file, Duration::from_secs(2));
        let asked = Instant::now();
        let mut ran = None;
        coordinator(dir.path(), Duration::from_millis(200))
            .coordinate(&file, &mut |granted| ran = Some((granted, Instant::now())));
        let (granted, at) = ran.expect("the work ran all the same");
        assert!(!granted, "without a coordinated write");
        assert!(at - asked < Duration::from_secs(1), "{:?}", at - asked);
        assert!(at < released.recv().unwrap(), "while the other still held it");
    }

    #[test]
    fn the_place_is_coordinated_across_a_save_that_replaces_the_file() {
        // A save replaces the file's inode; the lock follows the place.
        let dir = tempfile::tempdir().unwrap();
        let file = project(dir.path());
        let released = another_writer(dir.path(), &file, Duration::from_millis(300));
        let replacement = dir.path().join(".Trip.pmv.new");
        std::fs::write(&replacement, b"v2").unwrap();
        std::fs::rename(&replacement, &file).unwrap();
        let mut ran = None;
        coordinator(dir.path(), Duration::from_secs(10))
            .coordinate(&file, &mut |granted| ran = Some((granted, Instant::now())));
        let (granted, at) = ran.unwrap();
        assert!(granted && at >= released.recv().unwrap());
    }

    #[test]
    fn other_files_in_the_folder_are_not_held() {
        let dir = tempfile::tempdir().unwrap();
        let file = project(dir.path());
        let other = dir.path().join("Other.pmv");
        std::fs::write(&other, b"o").unwrap();
        let _released = another_writer(dir.path(), &file, Duration::from_secs(2));
        let asked = Instant::now();
        let mut ran = None;
        coordinator(dir.path(), Duration::from_secs(5)).coordinate(&other, &mut |g| ran = Some(g));
        assert_eq!(ran, Some(true));
        assert!(asked.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn an_unreachable_lock_folder_still_runs_the_work_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = project(dir.path());
        let blocker = dir.path().join("locks");
        std::fs::write(&blocker, b"not a folder").unwrap();
        let mut runs = Vec::new();
        coordinator(dir.path(), Duration::from_secs(1)).coordinate(&file, &mut |g| runs.push(g));
        assert_eq!(runs, [false]);
    }

    #[test]
    fn the_coordination_lock_is_not_the_projects_open_lock() {
        // The session holds the project's open lock while it saves.
        let dir = tempfile::tempdir().unwrap();
        let file = project(dir.path());
        let root = dir.path().join("locks");
        std::fs::create_dir_all(&root).unwrap();
        let _open = pm_kernel::locks::lock_project(&root, &file).unwrap();
        let mut ran = None;
        Flock {
            root: root.join("coordination"),
            wait: Duration::from_millis(200),
        }
        .coordinate(&file, &mut |g| ran = Some(g));
        assert_eq!(ran, Some(true));
    }
}
