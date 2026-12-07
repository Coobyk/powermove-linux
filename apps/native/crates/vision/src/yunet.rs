//! YuNet (OpenCV Zoo `face_detection_yunet_2023mar.onnx`, MIT): a 640×640
//! BGR input of 0–255 values; at strides 8, 16 and 32, per cell a class
//! score, an objectness, a box (centre offset in cells, log size in
//! strides) and five landmarks. Decoded as OpenCV's `FaceDetectorYN`.
use crate::prep::{self, Detection};

pub const SIDE: usize = 640;
/// Lower than OpenCV's 0.9 demo default: Vision also reports small and
/// turned faces, and a caption that misses one lands on it.
pub const SCORE: f32 = 0.75;
const NMS: f64 = 0.3;
pub const STRIDES: [usize; 3] = [8, 16, 32];

/// Faces in the input's pixels from YuNet's outputs `(rows, columns, values)`.
pub fn decode(outputs: &[(usize, usize, Vec<f32>)], threshold: f32) -> Vec<Detection> {
    let mut found = vec![];
    for stride in STRIDES {
        let cols = SIDE / stride;
        let rows = cols * cols;
        // Class and objectness are both one column; their product is all
        // that's used, so their order doesn't matter.
        let scores: Vec<&[f32]> = prep::level(outputs, rows, 1).collect();
        let (Some(cls), Some(obj), Some(bbox)) = (
            scores.first(),
            scores.get(1),
            prep::level(outputs, rows, 4).next(),
        ) else {
            continue;
        };
        for i in 0..rows {
            let score = (cls[i].clamp(0., 1.) * obj[i].clamp(0., 1.)).sqrt();
            if score < threshold {
                continue;
            }
            let (r, c, s) = ((i / cols) as f64, (i % cols) as f64, stride as f64);
            let b = &bbox[i * 4..i * 4 + 4];
            let cx = (c + b[0] as f64) * s;
            let cy = (r + b[1] as f64) * s;
            let w = (b[2] as f64).exp() * s;
            let h = (b[3] as f64).exp() * s;
            found.push(Detection {
                rect: [cx - w / 2., cy - h / 2., cx + w / 2., cy + h / 2.],
                score,
            });
        }
    }
    prep::nms(found, NMS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Empty YuNet outputs (every score 0) in the model's order.
    fn blank() -> Vec<(usize, usize, Vec<f32>)> {
        let mut out = vec![];
        for columns in [1, 1, 4, 10] {
            for stride in STRIDES {
                let rows = (SIDE / stride).pow(2);
                out.push((rows, columns, vec![0.; rows * columns]));
            }
        }
        out
    }

    #[test]
    fn a_confident_cell_decodes_to_its_box_and_duplicates_merge() {
        let mut out = blank();
        // Stride 16 (40×40 cells): row 10, column 20.
        let i = 10 * 40 + 20;
        out[1].2[i] = 0.9; // class
        out[4].2[i] = 0.9; // objectness
        out[7].2[i * 4..i * 4 + 4].copy_from_slice(&[0.5, 0.5, 2f32.ln(), 3f32.ln()]);
        // The same face from the neighbouring cell, a little less sure.
        let j = i + 1;
        out[1].2[j] = 0.85;
        out[4].2[j] = 0.85;
        out[7].2[j * 4..j * 4 + 4].copy_from_slice(&[-0.5, 0.5, 2f32.ln(), 3f32.ln()]);
        // A weak cell at stride 8 stays below the threshold.
        out[0].2[5] = 0.5;
        out[3].2[5] = 0.5;
        let found = decode(&out, SCORE);
        assert_eq!(found.len(), 1, "{found:?}");
        let r = found[0].rect;
        let close = |a: f64, b: f64| (a - b).abs() < 1e-4;
        // Centre (20.5, 10.5) cells × 16 = (328, 168); 32 × 48 px.
        assert!(
            close(r[0], 312.) && close(r[1], 144.) && close(r[2], 344.) && close(r[3], 192.),
            "{r:?}"
        );
        assert!((found[0].score - 0.9).abs() < 1e-6);
    }

    #[test]
    fn nothing_scores_nothing() {
        assert!(decode(&blank(), SCORE).is_empty());
        assert!(decode(&[], SCORE).is_empty());
    }
}
