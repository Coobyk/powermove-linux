//! Portable Store helper process launching and IPC endpoint naming.
//! The helper is a separate executable so its untrusted V8 workload can be
//! confined after trusted initialization without confining the host process.
use crate::{Error, Result, hex};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The production helper executable shipped beside the host executable.
pub const HELPER_BINARY: &str = "pm-store-helper";

fn executable_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 128
        || name.contains(['/', '\\', '\0'])
        || name.starts_with('.')
    {
        return Err(Error::Invalid("helper executable name"));
    }
    Ok(())
}

/// Resolve a helper beside `std::env::current_exe()`. This one rule is correct
/// for a macOS bundle (`*.app/Contents/MacOS/host` next to the helper), Cargo
/// target directories, and Linux installation layouts: none of them requires
/// Linux code to know whether the macOS path contains `.app/Contents/MacOS`.
pub fn helper_executable() -> Result<PathBuf> {
    helper_executable_named(HELPER_BINARY)
}

/// Resolve another same-package helper beside the current executable. The
/// binary name is a single file name, never caller-controlled path syntax.
pub fn helper_executable_named(name: &str) -> Result<PathBuf> {
    executable_name(name)?;
    let current = std::env::current_exe()?;
    let directory = current
        .parent()
        .ok_or(Error::Invalid("current executable directory"))?;
    Ok(directory.join(name))
}

/// Construct the confined-helper process with no inherited environment or
/// caller-controlled working directory. Platform syscall confinement is applied
/// inside the helper after trusted runtime initialization; this wrapper is the
/// portable outer half and deliberately does not use a macOS-only launcher.
pub fn sandboxed_helper_command(executable: impl AsRef<Path>) -> Command {
    let mut command = Command::new(executable.as_ref());
    command
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

/// The directory for path-based Unix IPC endpoints. Linux prefers the private
/// per-user runtime directory; `/tmp` is only a fallback. macOS keeps using its
/// per-user temporary directory, which is also where its existing short socket
/// names live. Callers still bind and authenticate one endpoint per session.
pub fn ipc_root() -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(path) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
        && path.is_absolute()
    {
        return path;
    }
    #[cfg(target_os = "macos")]
    if let Some(path) = std::env::var_os("TMPDIR").map(PathBuf::from)
        && path.is_absolute()
    {
        return path;
    }
    std::env::temp_dir()
}

fn endpoint_text(kind: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 512
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(Error::Invalid(match kind {
            "scope" => "IPC scope",
            _ => "IPC cluster",
        }));
    }
    Ok(())
}

/// A short, non-enumerating Unix socket path for one Store helper session.
/// Both Linux (108 bytes) and macOS (104 bytes) have small `sun_path` limits,
/// so scopes and cluster names contribute to a digest rather than appearing in
/// the filesystem name. `session` must be process/session unique.
pub fn ipc_socket_path(scope: &str, cluster: &str, session: u64) -> Result<PathBuf> {
    endpoint_text("scope", scope)?;
    endpoint_text("cluster", cluster)?;
    if session == 0 {
        return Err(Error::Invalid("IPC session"));
    }
    let mut hash = Sha256::new();
    hash.update(b"powermove.store-ipc.v1\0");
    for value in [scope, cluster] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    let digest = &hex(&hash.finalize())[..24];
    let path = ipc_root().join(format!(
        "pm-store-{}-{session:x}-{digest}.sock",
        std::process::id()
    ));
    // Keep a margin below the 104-byte macOS sun_path limit for NUL/encoding.
    if path.as_os_str().len() > 96 {
        return Err(Error::Invalid("IPC socket path length"));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_resolution_is_beside_current_executable_on_every_platform() {
        let helper = helper_executable().unwrap();
        assert_eq!(helper.file_name().unwrap(), HELPER_BINARY);
        assert_eq!(helper.parent(), std::env::current_exe().unwrap().parent());
        assert!(helper_executable_named("../pm-store-helper").is_err());
        assert!(helper_executable_named("").is_err());
    }

    #[test]
    fn ipc_paths_are_short_scoped_and_session_fenced() {
        let a = ipc_socket_path("store-window", "cluster.a", 7).unwrap();
        let b = ipc_socket_path("store-window", "cluster.a", 8).unwrap();
        assert_ne!(a, b);
        assert!(a.as_os_str().len() <= 96);
        let name = a.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("pm-store-"));
        assert!(!name.contains("cluster.a"));
        assert!(ipc_socket_path("bad/scope", "cluster", 1).is_err());
        assert!(ipc_socket_path("scope", "cluster", 0).is_err());
    }

    #[test]
    fn helper_command_has_controlled_stdio_and_empty_environment() {
        let command = sandboxed_helper_command(helper_executable().unwrap());
        assert_eq!(command.get_current_dir(), Some(Path::new("/")));
        assert_eq!(command.get_envs().count(), 0);
    }
}
