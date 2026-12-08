//! Faces and people's upper bodies in one RGBA8 frame, for platforms without
//! Apple's Vision. macOS asks `VNDetectFaceRectanglesRequest` and
//! `VNDetectHumanRectanglesRequest` (upper bodies); this crate answers the
//! same questions in-process with two permissively licensed ONNX models run
//! by tract (pure Rust, no system library):
//!
//! - faces: YuNet (`face_detection_yunet_2023mar`, MIT, OpenCV Zoo);
//! - people: NanoDet-Plus (`object_detection_nanodet_2022nov`, Apache-2.0,
//!   OpenCV Zoo), its COCO `person` boxes cut to the head and shoulders.
//!
//! Rectangles are Vision's, turned the way `faces.rs` turns them:
//! `[x0, y0, x1, y1]` fractions of the frame from the top left, clamped to
//! the frame, empty ones dropped. The models are not committed: they are
//! found beside the app or in the user's cache, and fetched (pinned URL,
//! SHA-256 checked) on first use ([`models`]).
pub mod models;
pub mod nanodet;
mod prep;
pub mod yunet;

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tract_onnx::prelude::*;

/// A box: `[x0, y0, x1, y1]` fractions of the frame from the top left.
pub type Rect = [f64; 4];

type Plan = std::sync::Arc<TypedRunnableModel>;

/// Why a detector can't answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The model isn't on disk and couldn't be fetched.
    Unavailable(String),
    /// The model is there but tract couldn't load or run it.
    Model(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unavailable(why) => write!(f, "vision model unavailable: {why}"),
            Error::Model(why) => write!(f, "vision model failed: {why}"),
        }
    }
}

impl std::error::Error for Error {}

/// A loaded model, or why it isn't, kept for the process; a failure is
/// tried again after [`RETRY`] (a connection that came back).
struct Slot {
    state: Mutex<Option<(Result<Plan, Error>, Instant)>>,
}

const RETRY: Duration = Duration::from_secs(300);

impl Slot {
    const fn new() -> Self {
        Self {
            state: Mutex::new(None),
        }
    }
    fn get(&self, model: &models::Model, side: usize) -> Result<Plan, Error> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((found, at)) = &*state
            && (found.is_ok() || at.elapsed() < RETRY)
        {
            return found.clone();
        }
        let found = models::locate(model).and_then(|path| load(&path, side));
        if let Err(e) = &found {
            warn_once(model.file, e);
        }
        *state = Some((found.clone(), Instant::now()));
        found
    }
}

fn warn_once(file: &str, e: &Error) {
    static SAID: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    let mut said = SAID
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !said.iter().any(|s| s == file) {
        said.push(file.to_string());
        eprintln!("powermove: {file}: {e}");
    }
}

/// An ONNX file as a runnable plan for one `1×3×side×side` input.
pub fn load(path: &std::path::Path, side: usize) -> Result<Plan, Error> {
    let fail = |e: TractError| Error::Model(format!("{}: {e}", path.display()));
    tract_onnx::onnx()
        .model_for_path(path)
        .and_then(|m| m.with_input_fact(0, f32::fact([1, 3, side, side]).into()))
        .and_then(|m| m.into_optimized())
        .and_then(|m| m.into_runnable())
        .map_err(fail)
}

/// Runs `plan` on one NCHW input, the outputs as `(rows, columns, values)`.
fn run(plan: &Plan, input: Vec<f32>, side: usize) -> Result<Vec<(usize, usize, Vec<f32>)>, Error> {
    let tensor = tract_ndarray::Array4::from_shape_vec((1, 3, side, side), input)
        .map_err(|e| Error::Model(e.to_string()))?;
    let outputs = plan
        .run(tvec!(Tensor::from(tensor).into()))
        .map_err(|e| Error::Model(e.to_string()))?;
    outputs
        .iter()
        .map(|t| {
            let shape = t.shape();
            let columns = *shape.last().unwrap_or(&1);
            let view = t
                .to_plain_array_view::<f32>()
                .map_err(|e| Error::Model(e.to_string()))?;
            let values: Vec<f32> = view.iter().copied().collect();
            Ok((values.len() / columns.max(1), columns, values))
        })
        .collect()
}

fn usable(pixels: &[u8], w: u32, h: u32) -> bool {
    let (w, h) = (w as usize, h as usize);
    w >= 16 && h >= 16 && pixels.len() >= w * h * 4
}

/// Faces in one RGBA8 frame, as found (no merging across frames). An
/// unusable frame (smaller than 16×16, short buffer) has none, as on macOS.
pub fn faces(pixels: &[u8], w: u32, h: u32) -> Result<Vec<Rect>, Error> {
    static SLOT: Slot = Slot::new();
    if !usable(pixels, w, h) {
        return Ok(vec![]);
    }
    let plan = SLOT.get(&models::YUNET, yunet::SIDE)?;
    let fit = prep::Letterbox::new(w, h, yunet::SIDE);
    let out = run(&plan, fit.bgr(pixels, [0.; 3], [1.; 3], 0.), yunet::SIDE)?;
    Ok(yunet::decode(&out, yunet::SCORE)
        .into_iter()
        .filter_map(|d| fit.to_frame(d.rect))
        .collect())
}

/// People in one RGBA8 frame as whole-person boxes (NanoDet `person`).
pub fn people(pixels: &[u8], w: u32, h: u32) -> Result<Vec<Rect>, Error> {
    static SLOT: Slot = Slot::new();
    if !usable(pixels, w, h) {
        return Ok(vec![]);
    }
    let plan = SLOT.get(&models::NANODET, nanodet::SIDE)?;
    let fit = prep::Letterbox::new(w, h, nanodet::SIDE);
    let input = fit.bgr(pixels, nanodet::MEAN, nanodet::STD, 0.);
    let out = run(&plan, input, nanodet::SIDE)?;
    Ok(nanodet::decode(&out, nanodet::SCORE)
        .into_iter()
        .filter_map(|d| fit.to_frame(d.rect))
        .collect())
}

/// People's upper bodies (head and shoulders) in one RGBA8 frame, as
/// Vision's human rectangles with `upperBodyOnly` (its default).
pub fn upper_bodies(pixels: &[u8], w: u32, h: u32) -> Result<Vec<Rect>, Error> {
    Ok(people(pixels, w, h)?
        .into_iter()
        .map(|r| upper_body(r, w as f64 / h.max(1) as f64))
        .collect())
}

/// A whole-person box cut to its head and shoulders. `aspect` is the
/// frame's width over height, so the cut is in pixels, not fractions: a
/// person standing (taller than about 2.5 widths) keeps the top 40%; one cut
/// off by the frame (a speaker at a desk) keeps up to 1.2 of its widths.
pub fn upper_body(r: Rect, aspect: f64) -> Rect {
    let (w, h) = ((r[2] - r[0]) * aspect, r[3] - r[1]);
    let keep = h.min((1.2 * w).max(0.4 * h));
    [r[0], r[1], r[2], r[1] + keep]
}

/// Whether both models are on disk now (no fetch): for a doctor check.
pub fn ready() -> bool {
    models::ALL.iter().all(|m| models::find(m).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tall_person_keeps_head_and_shoulders_and_a_cut_off_one_stays() {
        // Standing in a square frame: 0.2 wide, 0.8 tall → top 40%.
        let r = upper_body([0.4, 0.1, 0.6, 0.9], 1.);
        assert!((r[3] - (0.1 + 0.32)).abs() < 1e-9, "{r:?}");
        // A speaker cut off by a 16:9 frame: as wide (in pixels) as tall.
        let r = upper_body([0.3, 0.2, 0.75, 1.0], 16. / 9.);
        assert_eq!(r, [0.3, 0.2, 0.75, 1.0]);
    }

    #[test]
    fn an_unusable_frame_has_nothing_and_needs_no_model() {
        assert_eq!(faces(&[0; 15 * 15 * 4], 15, 15), Ok(vec![]));
        assert_eq!(upper_bodies(&[0; 10], 64, 64), Ok(vec![]));
    }
}
