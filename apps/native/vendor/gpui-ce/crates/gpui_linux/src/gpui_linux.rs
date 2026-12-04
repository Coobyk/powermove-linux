#![cfg(any(target_os = "linux", target_os = "freebsd"))]
pub mod feel;
mod linux;

pub use linux::current_platform;
