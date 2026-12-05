//! One Powermove per profile receives `powermove://` and `file://` links on
//! Linux, as LaunchServices hands them to the running app on macOS. The
//! desktop starts `powermove-native %U` for a link (a browser back from Google
//! sign-in opens `powermove://auth?…`); that launch hands its links to the
//! instance already running on the profile over a socket in the user's
//! runtime directory and exits, or becomes that instance. The scheme is
//! registered with the desktop (`x-scheme-handler/powermove`) the way the
//! packaged `.desktop` file declares it, for builds run outside a package.
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The most one hand-off carries.
const LIMIT: u64 = 64 * 1024;
/// The line that carries the desktop's activation token (Wayland's
/// `XDG_ACTIVATION_TOKEN`, X11's `DESKTOP_STARTUP_ID`), so the running
/// instance may take the focus the launch was granted.
const TOKEN: &str = "activation-token ";

/// One launch's links and its activation token.
#[derive(Debug, Default, PartialEq)]
pub struct Handoff {
    pub links: Vec<String>,
    pub token: Option<String>,
}

/// Whether `arg` is a link the app takes from the command line.
pub fn is_link(arg: &str) -> bool {
    arg.starts_with("powermove:") || arg.starts_with("file://")
}

/// The socket a profile's instance listens on: owner-only, in the runtime
/// directory (or a private folder under the temporary directory).
pub fn socket_path(profile: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    profile.hash(&mut hash);
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        // A set-but-missing runtime directory (a session bus or desktop
        // started outside systemd-logind) can't hold the socket: the
        // temporary fallback keeps one instance per profile everywhere.
        .filter(|d| d.is_absolute() && d.is_dir())
        .map(|d| d.join("powermove"))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("powermove-{}", unsafe { libc::getuid() }))
        });
    dir.join(format!("{:016x}.sock", hash.finish()))
}

pub enum Claim {
    /// Another instance took the links: this launch is done.
    Forwarded,
    /// This launch is the profile's instance, its own links still to open.
    Primary(Option<UnixListener>, Vec<String>),
}

/// Hands `links` to the profile's running instance, or claims the socket.
/// A launch with no links never forwards (a second window of the app stays
/// what it was); it still listens when no instance does.
pub fn claim(socket: &Path, links: Vec<String>) -> Claim {
    if let Ok(mut stream) = UnixStream::connect(socket) {
        if links.is_empty() {
            return Claim::Primary(None, links);
        }
        let mut message = links.join("\n");
        if let Some(token) = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
            .iter()
            .find_map(|k| {
                std::env::var(k)
                    .ok()
                    .filter(|t| !t.is_empty() && !t.contains('\n'))
            })
        {
            message.push_str(&format!("\n{TOKEN}{token}"));
        }
        if stream.write_all(message.as_bytes()).is_ok()
            && stream.shutdown(std::net::Shutdown::Write).is_ok()
        {
            // The instance answers once it has the links.
            let mut ack = [0u8; 2];
            if stream.read_exact(&mut ack).is_ok() && &ack == b"ok" {
                return Claim::Forwarded;
            }
        }
        return Claim::Primary(None, links);
    }
    if let Some(dir) = socket.parent() {
        let _ = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir);
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    // Nothing answered: a socket left by an instance that ended.
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).ok();
    if listener.is_some() {
        let _ = std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600));
    }
    Claim::Primary(listener, links)
}

/// Reads one hand-off: newline-separated links, each one the app's own.
fn receive(stream: &mut UnixStream) -> Handoff {
    let mut text = String::new();
    if (&mut *stream)
        .take(LIMIT)
        .read_to_string(&mut text)
        .is_err()
    {
        return Handoff::default();
    }
    let mut handoff = Handoff::default();
    for line in text.lines().map(str::trim) {
        if let Some(token) = line.strip_prefix(TOKEN) {
            handoff.token = Some(token.to_owned());
        } else if is_link(line) {
            handoff.links.push(line.to_owned());
        }
    }
    let _ = stream.write_all(b"ok");
    handoff
}

/// Accepts hand-offs on a thread of its own; each arrives through `deliver`.
pub fn serve(listener: UnixListener, deliver: impl Fn(Handoff) + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("powermove-links".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                // Only this user's processes may hand links over.
                if !same_user(&stream) {
                    continue;
                }
                let handoff = receive(&mut stream);
                if !handoff.links.is_empty() {
                    deliver(handoff);
                }
            }
        });
}

fn same_user(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: a valid socket and a correctly sized out-parameter.
    let ok = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    } == 0;
    ok && cred.uid == unsafe { libc::getuid() }
}

/// The profile a link launch must name (`PM_NATIVE_PROFILE`), when this
/// instance runs on one of its own; the desktop's launch carries no flags.
static PROFILE: OnceLock<Option<PathBuf>> = OnceLock::new();
pub fn set_profile_override(profile: Option<PathBuf>) {
    let _ = PROFILE.set(profile);
}

const HANDLER: &str = "com.trypowermove.Powermove-url-handler.desktop";

/// Makes this executable the desktop's handler for `scheme://` links when
/// no installed Powermove is (a package's `.desktop` declares it), writing a
/// hidden launcher to the user's applications folder. Sandboxed builds leave
/// it to their manifest.
pub fn register_scheme(scheme: &str) {
    if std::env::var_os("FLATPAK_ID").is_some() || std::env::var_os("SNAP").is_some() {
        return;
    }
    let scheme = scheme.to_owned();
    let profile = PROFILE.get().cloned().flatten();
    let _ = std::thread::Builder::new()
        .name("powermove-scheme".into())
        .spawn(move || {
            let mime = format!("x-scheme-handler/{scheme}");
            let current = query_default(&mime);
            if current
                .as_deref()
                .is_some_and(|c| !c.is_empty() && c != HANDLER)
            {
                return;
            }
            let Some(exe) = launcher() else {
                return;
            };
            let Some(dir) = applications_dir() else {
                return;
            };
            let entry = handler_entry(&exe, profile.as_deref(), &mime);
            let path = dir.join(HANDLER);
            if std::fs::read_to_string(&path).ok().as_deref() != Some(&entry) {
                if std::fs::create_dir_all(&dir).is_err() || std::fs::write(&path, &entry).is_err()
                {
                    return;
                }
                let _ = std::process::Command::new("update-desktop-database")
                    .arg(&dir)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            if current.as_deref() != Some(HANDLER) {
                let _ = std::process::Command::new("xdg-mime")
                    .args(["default", HANDLER, &mime])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        });
}

/// What the desktop should start: the AppImage, the AppDir's `AppRun`
/// (which sets the library path), or this executable.
fn launcher() -> Option<PathBuf> {
    if let Some(image) = std::env::var_os("APPIMAGE").map(PathBuf::from)
        && image.is_absolute()
    {
        return Some(image);
    }
    let exe = std::env::current_exe().ok()?;
    let app_run = exe.parent()?.parent()?.parent()?.join("AppRun");
    Some(if app_run.is_file() { app_run } else { exe })
}

fn query_default(mime: &str) -> Option<String> {
    let out = std::process::Command::new("xdg-mime")
        .args(["query", "default", mime])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn applications_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .map(|d| d.join("applications"))
}

/// A desktop-entry string with its reserved characters escaped.
fn quote(arg: &str) -> String {
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push_str("\\\\");
                out.push(c);
            }
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn handler_entry(exe: &Path, profile: Option<&Path>, mime: &str) -> String {
    let mut exec = String::new();
    if let Some(profile) = profile {
        exec.push_str(&format!(
            "env {} ",
            quote(&format!("PM_NATIVE_PROFILE={}", profile.display()))
        ));
    }
    exec.push_str(&quote(&exe.to_string_lossy()));
    exec.push_str(" %U");
    format!(
        "[Desktop Entry]\nType=Application\nName=Powermove\nExec={exec}\nNoDisplay=true\nTerminal=false\nMimeType={mime};\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_launch_hands_its_links_to_the_running_instance() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("run/p.sock");
        let Claim::Primary(Some(listener), links) = claim(&socket, vec![]) else {
            panic!("the first launch listens");
        };
        assert!(links.is_empty());
        let (tx, rx) = std::sync::mpsc::channel();
        serve(listener, move |links| tx.send(links).unwrap());
        let link = "powermove://auth?state=s&token=t".to_owned();
        assert!(matches!(
            claim(&socket, vec![link.clone(), "--junk".into()]),
            Claim::Forwarded
        ));
        assert_eq!(rx.recv().unwrap().links, vec![link]);
        // A plain second launch never forwards.
        assert!(matches!(claim(&socket, vec![]), Claim::Primary(None, _)));
    }

    #[test]
    fn a_stale_socket_is_reclaimed() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("p.sock");
        drop(UnixListener::bind(&socket).unwrap());
        let link = "powermove://auth?state=s&token=t".to_owned();
        let Claim::Primary(Some(_), links) = claim(&socket, vec![link.clone()]) else {
            panic!("nothing answered, so this launch is the instance");
        };
        assert_eq!(links, vec![link]);
    }

    #[test]
    fn links_are_the_app_schemes_only() {
        assert!(is_link("powermove://auth?state=s&token=t"));
        assert!(is_link("file:///home/me/a.pmv"));
        assert!(!is_link("https://example.com"));
        assert!(!is_link("/home/me/a.pmv"));
    }

    #[test]
    fn the_handler_entry_opens_links_on_the_profile() {
        let entry = handler_entry(
            Path::new("/opt/Power move/powermove-native"),
            Some(Path::new("/lane/100%")),
            "x-scheme-handler/powermove",
        );
        assert!(entry.contains(
            "Exec=env \"PM_NATIVE_PROFILE=/lane/100%%\" \"/opt/Power move/powermove-native\" %U\n"
        ));
        assert!(entry.contains("MimeType=x-scheme-handler/powermove;\n"));
        assert!(entry.contains("NoDisplay=true\n"));
    }
}
