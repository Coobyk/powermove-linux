//! Linux slot placement. Native slots are pure GPUI on Linux, so staging is a no-op.
use gpui::{Bounds, ContentMask, Pixels, Window};
pub enum Place {
    Window { fade: [f64; 2] },
    Region { id: usize },
}
pub fn place(_bounds: Bounds<Pixels>, mask: ContentMask<Pixels>, window: &Window) -> Place {
    match window.slot_region() {
        Some(r) => Place::Region { id: r.id },
        None => Place::Window {
            fade: [mask.fade_out.top, mask.fade_out.bottom].map(|v| f64::from(f32::from(v))),
        },
    }
}
pub fn stage_text(
    _slot: &(),
    _bounds: Bounds<Pixels>,
    _mask: ContentMask<Pixels>,
    _window: &Window,
) {
}
