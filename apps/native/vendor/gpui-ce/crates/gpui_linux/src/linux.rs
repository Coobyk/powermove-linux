#[cfg(any(feature = "wayland", feature = "x11"))]
mod character_palette;
mod dispatcher;
mod headless;
mod keyboard;
mod platform;
mod system_notifications;
#[cfg(feature = "wayland")]
mod wayland;
#[cfg(feature = "x11")]
mod x11;

#[cfg(any(feature = "wayland", feature = "x11"))]
mod xdg_desktop_portal;

pub use dispatcher::*;
pub(crate) use headless::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
#[cfg(any(feature = "wayland", feature = "x11"))]
pub use platform::register_cursor_png;
#[cfg(feature = "wayland")]
pub(crate) use wayland::*;
#[cfg(feature = "x11")]
pub(crate) use x11::*;

use std::rc::Rc;

/// Powermove: a stale or unreachable `WAYLAND_DISPLAY` (for example an X11
/// session started from a Wayland terminal) falls back to X11 when `DISPLAY` is
/// set, instead of panicking while connecting.
fn fallback_backend(
    guessed: &'static str,
    wayland_connects: impl FnOnce() -> bool,
    x11_available: bool,
) -> &'static str {
    if guessed == "Wayland" && x11_available && !wayland_connects() {
        log::warn!("Wayland display is unreachable; falling back to X11");
        return "X11";
    }
    guessed
}

#[cfg(feature = "wayland")]
fn wayland_connects() -> bool {
    wayland_client::Connection::connect_to_env().is_ok()
}

#[cfg(not(feature = "wayland"))]
fn wayland_connects() -> bool {
    false
}

#[cfg(test)]
mod fallback_backend_tests {
    use super::fallback_backend;

    #[test]
    fn unreachable_wayland_falls_back_to_x11_only_when_x11_is_available() {
        assert_eq!(fallback_backend("Wayland", || true, true), "Wayland");
        assert_eq!(fallback_backend("Wayland", || false, true), "X11");
        assert_eq!(fallback_backend("Wayland", || false, false), "Wayland");
        assert_eq!(fallback_backend("X11", || unreachable!(), true), "X11");
        assert_eq!(fallback_backend("Headless", || unreachable!(), false), "Headless");
    }
}

/// Returns the default platform implementation for the current OS.
pub fn current_platform(headless: bool) -> Rc<dyn gpui::Platform> {
    #[cfg(feature = "x11")]
    use anyhow::Context as _;

    if headless {
        return Rc::new(LinuxPlatform {
            inner: HeadlessClient::new(),
        });
    }

    match fallback_backend(
        gpui::guess_compositor(),
        wayland_connects,
        cfg!(feature = "x11") && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()),
    ) {
        #[cfg(feature = "wayland")]
        "Wayland" => Rc::new(LinuxPlatform {
            inner: WaylandClient::new(),
        }),

        #[cfg(feature = "x11")]
        "X11" => Rc::new(LinuxPlatform {
            inner: X11Client::new()
                .context("Failed to initialize X11 client.")
                .unwrap(),
        }),

        "Headless" => Rc::new(LinuxPlatform {
            inner: HeadlessClient::new(),
        }),
        _ => unreachable!(
            r#"At least one of the "wayland" or "x11" features must be enabled on gpui_linux or gpui_platform."#
        ),
    }
}
