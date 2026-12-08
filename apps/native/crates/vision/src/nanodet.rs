//! NanoDet-Plus (OpenCV Zoo `object_detection_nanodet_2022nov.onnx`,
//! Apache-2.0): a 416×416 BGR input normalised by ImageNet mean and std; at
//! strides 8, 16 and 32, per cell 80 COCO class scores (sigmoid applied) and
//! four side distances as 8-bin distributions (General Focal Loss), decoded
//! as NanoDet-Plus's head does. Only `person` (class 0) is read.
use crate::prep::{self, Detection};

pub const SIDE: usize = 416;
pub const MEAN: [f32; 3] = [103.53, 116.28, 123.675];
pub const STD: [f32; 3] = [57.375, 57.12, 58.395];
pub const SCORE: f32 = 0.4;
const NMS: f64 = 0.5;
pub const STRIDES: [usize; 3] = [8, 16, 32];
const CLASSES: usize = 80;
const BINS: usize = 8;
const PERSON: usize = 0;

/// People in the input's pixels from NanoDet's outputs `(rows, columns, values)`.
pub fn decode(outputs: &[(usize, usize, Vec<f32>)], threshold: f32) -> Vec<Detection> {
    let mut found = vec![];
    for stride in STRIDES {
        let cols = SIDE.div_ceil(stride);
        let rows = cols * cols;
        let (Some(cls), Some(reg)) = (
            prep::level(outputs, rows, CLASSES).next(),
            prep::level(outputs, rows, 4 * BINS).next(),
        ) else {
            continue;
        };
        for i in 0..rows {
            let score = cls[i * CLASSES + PERSON];
            if score < threshold {
                continue;
            }
            let s = stride as f64;
            let (cx, cy) = ((i % cols) as f64 * s, (i / cols) as f64 * s);
            let d: Vec<f64> = reg[i * 4 * BINS..(i + 1) * 4 * BINS]
                .chunks_exact(BINS)
                .map(|bins| expected(bins) * s)
                .collect();
            let side = SIDE as f64;
            found.push(Detection {
                rect: [
                    (cx - d[0]).clamp(0., side),
                    (cy - d[1]).clamp(0., side),
                    (cx + d[2]).clamp(0., side),
                    (cy + d[3]).clamp(0., side),
                ],
                score,
            });
        }
    }
    prep::nms(found, NMS)
}

/// A distance's expected bin under the softmax of its logits.
fn expected(logits: &[f32]) -> f64 {
    let max = logits.iter().copied().fold(f32::MIN, f32::max) as f64;
    let e: Vec<f64> = logits.iter().map(|&l| (l as f64 - max).exp()).collect();
    let sum: f64 = e.iter().sum();
    e.iter().enumerate().map(|(k, p)| k as f64 * p).sum::<f64>() / sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank() -> Vec<(usize, usize, Vec<f32>)> {
        let mut out = vec![];
        for columns in [CLASSES, 4 * BINS] {
            for stride in STRIDES {
                let rows = SIDE.div_ceil(stride).pow(2);
                out.push((rows, columns, vec![0.; rows * columns]));
            }
        }
        out
    }

    /// Logits whose softmax puts nearly all of its weight on bin `k`.
    fn peak(k: usize) -> [f32; BINS] {
        let mut l = [-30.; BINS];
        l[k] = 30.;
        l
    }

    #[test]
    fn a_person_cell_decodes_to_its_distances_and_other_classes_are_ignored() {
        let mut out = blank();
        // Stride 32 (13×13): row 4, column 6 → centre (192, 128).
        let i = 4 * 13 + 6;
        out[2].2[i * CLASSES + PERSON] = 0.8;
        for (side, k) in [3usize, 2, 1, 5].into_iter().enumerate() {
            out[5].2[i * 32 + side * BINS..i * 32 + (side + 1) * BINS].copy_from_slice(&peak(k));
        }
        // A confident dog at stride 8 is not a person.
        out[0].2[100 * CLASSES + 16] = 0.99;
        let found = decode(&out, SCORE);
        assert_eq!(found.len(), 1, "{found:?}");
        let r = found[0].rect;
        let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
        assert!(
            close(r[0], 192. - 96.)
                && close(r[1], 128. - 64.)
                && close(r[2], 192. + 32.)
                && close(r[3], 128. + 160.),
            "{r:?}"
        );
    }

    #[test]
    fn the_expected_bin_is_the_softmax_mean() {
        assert!((expected(&[0.; BINS]) - 3.5).abs() < 1e-12);
        assert!((expected(&peak(7)) - 7.).abs() < 1e-9);
    }
}
