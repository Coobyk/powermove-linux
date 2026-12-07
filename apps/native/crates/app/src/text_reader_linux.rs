//! Reading text in frames off macOS. macOS asks the system's detector
//! (Vision); elsewhere `pm-ocr` asks Tesseract (`tesseract-ocr` with
//! `tesseract-ocr-eng`) and finds nothing when it is not installed, saying
//! why through [`unavailable`]. Faces and bodies are `pm-vision`'s (see
//! `faces.rs`).

/// The lines of text in one RGBA8 frame: each line's text and its box
/// (`[x0, y0, x1, y1]` fractions of the frame from the top left).
pub(crate) fn lines(pixels: &[u8], w: u32, h: u32) -> Vec<(String, [f64; 4])> {
    pm_ocr::lines(pixels, w, h).into_iter().map(|l| (l.text, l.bounds)).collect()
}

/// Why text in frames can't be read on this machine; `None` when it can.
pub(crate) fn unavailable() -> Option<&'static str> {
    pm_ocr::unavailable()
}
