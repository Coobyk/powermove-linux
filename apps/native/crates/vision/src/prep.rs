//! The frame as a model's square input, and back: a letterbox (the frame
//! scaled to fit, top left, the rest padded) so boxes map back by one scale.
use crate::Rect;

/// One detection in the model's input pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detection {
    pub rect: Rect,
    pub score: f32,
}

pub(crate) struct Letterbox {
    w: usize,
    h: usize,
    side: usize,
    /// The frame's size inside the square.
    nw: usize,
    nh: usize,
}

impl Letterbox {
    pub(crate) fn new(w: u32, h: u32, side: usize) -> Self {
        let (w, h) = (w.max(1) as usize, h.max(1) as usize);
        let scale = (side as f64 / w as f64).min(side as f64 / h as f64);
        let fit = |n: usize| ((n as f64 * scale).round() as usize).clamp(1, side);
        Self {
            w,
            h,
            side,
            nw: fit(w),
            nh: fit(h),
        }
    }

    /// The frame (RGBA8) resized bilinearly into the square as planar BGR
    /// floats, `(value - mean) / std` per channel (B, G, R order); `pad`
    /// fills the rest.
    pub(crate) fn bgr(&self, pixels: &[u8], mean: [f32; 3], std: [f32; 3], pad: f32) -> Vec<f32> {
        let plane = self.side * self.side;
        let mut out = vec![pad; 3 * plane];
        let (sx, sy) = (
            self.w as f32 / self.nw as f32,
            self.h as f32 / self.nh as f32,
        );
        let axis = |o: usize, s: f32, n: usize| {
            let f = ((o as f32 + 0.5) * s - 0.5).clamp(0., (n - 1) as f32);
            let i = f.floor() as usize;
            (i, (i + 1).min(n - 1), f - i as f32)
        };
        let xs: Vec<_> = (0..self.nw).map(|x| axis(x, sx, self.w)).collect();
        for y in 0..self.nh {
            let (y0, y1, fy) = axis(y, sy, self.h);
            for (x, &(x0, x1, fx)) in xs.iter().enumerate() {
                let at = |xx: usize, yy: usize, c: usize| pixels[(yy * self.w + xx) * 4 + c] as f32;
                for (plane_i, c) in [2usize, 1, 0].into_iter().enumerate() {
                    let top = at(x0, y0, c) * (1. - fx) + at(x1, y0, c) * fx;
                    let bottom = at(x0, y1, c) * (1. - fx) + at(x1, y1, c) * fx;
                    let v = top * (1. - fy) + bottom * fy;
                    out[plane_i * plane + y * self.side + x] = (v - mean[plane_i]) / std[plane_i];
                }
            }
        }
        out
    }

    /// A box in the square's pixels as fractions of the frame, clamped;
    /// `None` when nothing of it is in the frame.
    pub(crate) fn to_frame(&self, r: Rect) -> Option<Rect> {
        let (nw, nh) = (self.nw as f64, self.nh as f64);
        let r = [
            (r[0] / nw).clamp(0., 1.),
            (r[1] / nh).clamp(0., 1.),
            (r[2] / nw).clamp(0., 1.),
            (r[3] / nh).clamp(0., 1.),
        ];
        (r[2] > r[0] && r[3] > r[1]).then_some(r)
    }
}

fn iou(a: &Rect, b: &Rect) -> f64 {
    let iw = (a[2].min(b[2]) - a[0].max(b[0])).max(0.);
    let ih = (a[3].min(b[3]) - a[1].max(b[1])).max(0.);
    let inter = iw * ih;
    let area = |r: &Rect| (r[2] - r[0]).max(0.) * (r[3] - r[1]).max(0.);
    let union = area(a) + area(b) - inter;
    if union > 0. { inter / union } else { 0. }
}

/// Greedy non-maximum suppression: best first, dropping any box that
/// overlaps a kept one by more than `threshold` (IoU). Ties keep input order.
pub(crate) fn nms(mut found: Vec<Detection>, threshold: f64) -> Vec<Detection> {
    found.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Detection> = vec![];
    for d in found {
        if kept.iter().all(|k| iou(&k.rect, &d.rect) <= threshold) {
            kept.push(d);
        }
    }
    kept
}

/// The model outputs at one feature-map level: `rows` cells of `columns`.
pub(crate) fn level(
    outputs: &[(usize, usize, Vec<f32>)],
    rows: usize,
    columns: usize,
) -> impl Iterator<Item = &[f32]> {
    outputs
        .iter()
        .filter(move |(r, c, _)| *r == rows && *c == columns)
        .map(|(_, _, v)| v.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_frame_fills_the_width_and_maps_back() {
        let fit = Letterbox::new(1920, 1080, 640);
        assert_eq!((fit.nw, fit.nh), (640, 360));
        assert_eq!(
            fit.to_frame([320., 90., 480., 270.]),
            Some([0.5, 0.25, 0.75, 0.75])
        );
        // Padding below the picture is outside the frame.
        assert_eq!(fit.to_frame([0., 400., 10., 500.]), None);
        assert_eq!(fit.to_frame([-5., -5., 64., 36.]), Some([0., 0., 0.1, 0.1]));
    }

    #[test]
    fn bgr_planes_are_ordered_blue_green_red_and_padded() {
        // 2×1 frame: a red pixel then a blue one, into a 4×4 square.
        let px = [255, 0, 0, 255, 0, 0, 255, 255];
        let fit = Letterbox::new(2, 1, 4);
        assert_eq!((fit.nw, fit.nh), (4, 2));
        let v = fit.bgr(&px, [0.; 3], [1.; 3], -1.);
        let p = 16;
        // Left edge red (R plane = 2), right edge blue (B plane = 0).
        assert_eq!((v[0], v[2 * p]), (0., 255.));
        assert_eq!((v[3], v[2 * p + 3]), (255., 0.));
        // Rows 2 and 3 are padding.
        assert!(v[8..16].iter().all(|&x| x == -1.));
        let n = fit.bgr(&px, [10., 20., 30.], [2., 4., 5.], 0.);
        assert_eq!(n[2 * p], (255. - 30.) / 5.);
        assert_eq!(n[p], -5.);
    }

    #[test]
    fn nms_keeps_the_best_of_overlapping_boxes() {
        let d = |rect, score| Detection { rect, score };
        let kept = nms(
            vec![
                d([0., 0., 10., 10.], 0.8),
                d([1., 1., 11., 11.], 0.9),
                d([20., 20., 30., 30.], 0.7),
            ],
            0.3,
        );
        assert_eq!(
            kept,
            vec![d([1., 1., 11., 11.], 0.9), d([20., 20., 30., 30.], 0.7)]
        );
    }
}
