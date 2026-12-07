//! Platform integration. The macOS implementation lives in `platform_macos`;
//! Linux uses the desktop's portal-adjacent command line facilities where a
//! small process is the supported interface (xdg-open, zenity/kdialog, the
//! clipboard utilities), with deterministic no-op fallbacks off the desktop.

#[cfg(target_os = "macos")]
#[path = "platform_macos.rs"]
mod platform_macos;
#[cfg(target_os = "macos")]
pub use platform_macos::*;

#[cfg(not(target_os = "macos"))]
#[path = "platform_linux.rs"]
mod platform_linux;
#[cfg(not(target_os = "macos"))]
pub use platform_linux::*;

#[cfg(target_os = "macos")]
pub use gpui_macos::ReceivedDrop;
#[cfg(target_os = "macos")]
pub use objc2::rc::Retained;
#[cfg(target_os = "macos")]
pub use objc2_app_kit::{NSView, NSWindow};

#[cfg(not(target_os = "macos"))]
pub type Retained<T> = std::sync::Arc<T>;

/// Linux native windows are owned by GPUI; the shell's portable window token
/// carries identity only and window operations are GPUI or no-ops.
#[cfg(not(target_os = "macos"))]
pub use pm_shell::NativeWindow as NSWindow;

/// Whether two retained native-window tokens denote the same window. macOS
/// tokens are object identity; Linux tokens are lightweight lookups and must
/// compare the carried window identity instead.
#[cfg(target_os = "macos")]
pub fn same_window(a: &NSWindow, b: &NSWindow) -> bool {
    std::ptr::eq(a, b)
}
/// Whether two retained native-window tokens denote the same window. macOS
/// tokens are object identity; Linux tokens are lightweight lookups and must
/// compare the carried window identity instead.
#[cfg(not(target_os = "macos"))]
pub fn same_window(a: &NSWindow, b: &NSWindow) -> bool {
    match (a.xid(), b.xid()) {
        (Some(a), Some(b)) => a == b,
        _ => a.id() == b.id(),
    }
}

/// Linux native views are GPUI scene nodes rather than Objective-C objects.
#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug, Default)]
pub struct NSView;

/// A file-drop/permission token for files handed to the app. Linux portal and
/// desktop file drops do not need macOS security-scope retention, so the token
/// carries the paths already delivered by GPUI.
#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug, Default)]
pub struct ReceivedDrop;

/// Strips a trailing `:line` or `:line:col` suffix from a path string.
fn strip_line_col_suffix(raw: &str) -> Option<&str> {
    let (prefix, last) = raw.rsplit_once(':')?;
    if last.is_empty() || !last.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some((earlier, prev)) = prefix.rsplit_once(':') {
        if !prev.is_empty() && prev.bytes().all(|b| b.is_ascii_digit()) && !earlier.is_empty() {
            return Some(earlier);
        }
    }
    (!prefix.is_empty()).then_some(prefix)
}

/// Resolves a `file://` URL, absolute path, or `~/…` path (with optional
/// `#L10-L20` fragment or `:line[:col]` suffix) to a filesystem path.
pub(crate) fn resolve_local_link_path(raw: &str, home: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let candidate = if let Ok(parsed) = url::Url::parse(trimmed) {
        if parsed.scheme() != "file" {
            return None;
        }
        parsed.to_file_path().ok()?
    } else {
        let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
        if let Some(rest) = without_fragment.strip_prefix("~/") {
            home?.join(rest)
        } else if without_fragment.starts_with('/') && !without_fragment.starts_with("//") {
            std::path::PathBuf::from(without_fragment)
        } else {
            return None;
        }
    };
    if candidate.exists() {
        return Some(candidate);
    }
    if let Some(as_str) = candidate.to_str() {
        if let Some(stripped) = strip_line_col_suffix(as_str) {
            let trimmed_path = std::path::PathBuf::from(stripped);
            if trimmed_path.exists() {
                return Some(trimmed_path);
            }
        }
    }
    Some(candidate)
}

/// True when `path` is an executable file, script, or macOS bundle/installer
/// that must never be launched directly from an agent prose link.
pub(crate) fn is_bundle_or_executable(path: &std::path::Path, metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 {
        return true;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "app"
                | "command"
                | "tool"
                | "workflow"
                | "action"
                | "pkg"
                | "mpkg"
                | "dmg"
                | "scpt"
                | "applescript"
                | "osascript"
                | "prefpane"
                | "qlgenerator"
                | "kext"
                | "plugin"
                | "bundle"
                | "xpc"
                | "framework"
                | "sh"
                | "zsh"
                | "bash"
                | "csh"
                | "ksh"
                | "fish"
                | "py"
                | "rb"
                | "pl"
                | "jar"
                | "exe"
                | "bat"
                | "cmd"
                | "msi"
        )
    )
}
