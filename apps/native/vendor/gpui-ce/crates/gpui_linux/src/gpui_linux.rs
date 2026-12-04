#![cfg(any(target_os = "linux", target_os = "freebsd"))]
pub mod feel;
mod linux;
pub mod perf;

pub use linux::current_platform;
