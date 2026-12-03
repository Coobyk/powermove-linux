//! Offscreen first-run stage capture. The Metal/AppKit capture harness is
//! macOS-only; Linux keeps the module present so debug builds and tests can
//! gate the same entry points without platform conditionals at every caller.
#[cfg(target_os = "macos")]
mod stage_capture_macos;
#[cfg(target_os = "macos")]
pub use stage_capture_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux {
    fn unsupported() -> anyhow::Error {
        anyhow::anyhow!("offscreen stage capture is not implemented by the Linux debug harness")
    }
    pub fn offer_stills(_out: std::path::PathBuf) -> anyhow::Result<()> {
        Err(unsupported())
    }
    pub fn run(_out: std::path::PathBuf, _stills_only: bool, _reduced: bool) -> anyhow::Result<()> {
        Err(unsupported())
    }
    pub fn pacing(_out: &std::path::Path) -> anyhow::Result<()> {
        Err(unsupported())
    }
    pub(crate) fn native_stills(_out: std::path::PathBuf, _device: ()) -> anyhow::Result<()> {
        Err(unsupported())
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux::*;
