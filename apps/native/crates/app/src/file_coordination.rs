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

/// XDG Trash fallback for Linux. Files and their `.trashinfo` records are
/// owner-private; a name collision gets a numeric suffix, as desktop trash
/// implementations do.
#[cfg(target_os = "linux")]
pub fn trash() -> TrashHook {
    TrashHook(Arc::new(|path: &Path| {
        use std::io::Write as _;
        use std::os::unix::fs::DirBuilderExt as _;
        let home = std::env::var_os("HOME").ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "HOME is not set")
        })?;
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(home).join(".local/share"));
        let trash = data.join("Trash");
        let files = trash.join("files");
        let info = trash.join("info");
        for dir in [&files, &info] {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        let name = path.file_name().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name")
        })?;
        let mut candidate = files.join(name);
        let mut info_name = std::ffi::OsString::from(name);
        for n in 1.. {
            if !candidate.exists() && !info.join(&info_name).with_extension("trashinfo").exists() {
                break;
            }
            let numbered = format!("{}.{n}", name.to_string_lossy());
            candidate = files.join(&numbered);
            info_name = std::ffi::OsString::from(numbered);
            if n == 999 {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free trash name"));
            }
        }
        std::fs::rename(path, &candidate)?;
        let deletion = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // The XDG field wants local ISO time; a compact UTC timestamp is
        // accepted by common desktop implementations and avoids a chrono dependency.
        let record = format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            percent_encode_path(path),
            deletion
        );
        let info_path = info.join(format!("{}.trashinfo", info_name.to_string_lossy()));
        let mut file = std::fs::File::create(info_path)?;
        file.write_all(record.as_bytes())?;
        Ok(candidate)
    }))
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
