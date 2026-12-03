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

/// A cross-platform stand-in for the owning native window. Linux native
/// windows are owned by GPUI rather than an Objective-C object graph, so the
/// token carries identity only; window operations are GPUI or no-ops.
#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug, Default)]
pub struct NSWindow {
    pub(crate) id: String,
}

#[cfg(not(target_os = "macos"))]
impl NSWindow {
    pub(crate) fn new(id: String) -> Self {
        Self { id }
    }
    #[allow(non_snake_case)]
    pub fn isKeyWindow(&self) -> bool {
        true
    }
    #[allow(non_snake_case)]
    pub fn attachedSheet(&self) -> Option<Retained<NSWindow>> {
        None
    }
    pub fn title(&self) -> String {
        "Powermove".to_owned()
    }
}

#[cfg(not(target_os = "macos"))]
impl From<&NSWindow> for Retained<NSWindow> {
    fn from(window: &NSWindow) -> Self {
        std::sync::Arc::new(window.clone())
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
