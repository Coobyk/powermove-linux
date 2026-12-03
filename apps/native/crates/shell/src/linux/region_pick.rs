//! Linux region-picking fallback.
//!
//! Wayland and X11 do not offer one cross-desktop transparent screen-overlay
//! primitive through GPUI. Until a compositor-specific picker is implemented,
//! picks cancel deterministically rather than leaving the composer waiting.

/// The box, in the window's content (top-left points), or `None` (Escape).
pub type Picked = Option<(f64, f64, f64, f64)>;

pub fn cancel() -> bool {
    false
}

pub fn cancel_over<W>(_window: &W) -> bool {
    false
}

pub fn pick<W>(_window: &W) -> async_channel::Receiver<Picked> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(None);
    rx
}

pub fn check_region_pick() {}
