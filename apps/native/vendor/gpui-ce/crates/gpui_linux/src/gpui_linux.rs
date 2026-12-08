#![cfg(any(target_os = "linux", target_os = "freebsd"))]
pub mod child_window;
pub mod feel;
mod linux;
pub mod perf;

pub use linux::current_platform;
#[cfg(any(feature = "wayland", feature = "x11"))]
pub use linux::register_cursor_png;
