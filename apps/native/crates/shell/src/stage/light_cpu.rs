//! The stage light without Metal: `light.metal`'s pass evaluated on the CPU
//! over worker threads into GPUI images. The light added to the dim is soft,
//! so it is drawn once over the whole stage at a reduced resolution; the
//! mark's body is drawn at full resolution over its own rectangle on top of
//! it. The field is made once, on a worker, from the stage's first frame.
use super::{DOMAIN, FIELD, Light, mark_field};
use gpui::{Bounds, Pixels, RenderImage, Window, point, px, size};
use std::sync::{Arc, mpsc};

/// Device pixels the stage-wide light may take: it is a blur, so a few
/// hundred thousand texels upscaled read the same.
const GLOW_BUDGET: f32 = if cfg!(debug_assertions) { 60_000. } else { 180_000. };
/// Device pixels the mark's body may take before it is drawn smaller.
const BODY_BUDGET: f32 = if cfg!(debug_assertions) { 250_000. } else { 1_200_000. };

/// The mark's distance field (`light.metal`'s texture), sampled bilinearly
/// with clamped edges.
struct Field {
    values: Vec<f32>,
}
impl Field {
    fn sample(&self, u: f32, v: f32) -> f32 {
        let (w, h) = FIELD;
        let x = (u * w as f32 - 0.5).clamp(0., (w - 1) as f32);
        let y = (v * h as f32 - 0.5).clamp(0., (h - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |c: usize, r: usize| self.values[r * w + c];
        let top = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * fx;
        let bottom = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * fx;
        top + (bottom - top) * fy
    }
}

fn encode(v: f32) -> f32 {
    let v = v.clamp(0., 1.);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1. / 2.4) - 0.055
    }
}
fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// `light_fragment` at device pixel `px`: (the light added, the body's lit
/// colour, the body's coverage), all linear.
fn shade(u: &Light, field: &Field, px: [f32; 2]) -> ([f32; 3], [f32; 3], f32) {
    let h = u.size[1];
    let rel = [(px[0] - u.centre[0]) / u.scale, (px[1] - u.centre[1]) / u.scale];
    let (ca, sa) = (u.angle.cos(), u.angle.sin());
    let p = [ca * rel[0] + sa * rel[1], -sa * rel[0] + ca * rel[1]];
    let [lx, ly, hx, hy] = DOMAIN;
    let inside = [p[0].clamp(lx, hx), p[1].clamp(ly, hy)];
    let away = ((p[0] - inside[0]).powi(2) + (p[1] - inside[1]).powi(2)).sqrt();
    let d = field.sample((inside[0] - lx) / (hx - lx), (inside[1] - ly) / (hy - ly)) + away;
    let dpx = d * u.scale - 0.8 * u.soft;

    let mut add = [0f32; 3];
    let breathe = 1. + 0.07 * (u.time * std::f32::consts::TAU / 3.4).sin();
    let mark_h = u.reach;
    if u.pool > 0. {
        let pq = [
            (px[0] - u.centre[0]) / (1.9 * mark_h),
            (px[1] - (u.centre[1] + 0.78 * mark_h)) / (0.42 * mark_h),
        ];
        let k = u.pool * breathe * 0.075 * (-(pq[0] * pq[0] + pq[1] * pq[1])).exp();
        let hq = [(px[0] - u.centre[0]) / (2. * mark_h), (px[1] - u.centre[1]) / (2. * mark_h)];
        let j = u.pool * breathe * 0.010 * (-(hq[0] * hq[0] + hq[1] * hq[1])).exp();
        for (i, (a, b)) in [(1.0, 1.0), (0.52, 0.58), (0.24, 0.32)].into_iter().enumerate() {
            add[i] += k * a + j * b;
        }
    }
    if u.bloom > 0. {
        let outside = dpx.max(0.);
        let near = (-outside / (0.010 * h)).exp();
        let hot = ((u.exposure - 1.6) / 6.).clamp(0., 1.);
        let far = (-outside / ((0.060 + 0.035 * hot) * h)).exp();
        let glow = mix([1.0, 0.46, 0.17], [1.0, 0.68, 0.42], hot);
        let k = u.bloom * breathe * (0.55 * near + 0.20 * far);
        for i in 0..3 {
            add[i] += k * glow[i];
        }
    }

    let mut lit = [0f32; 3];
    let mut cover = 0.;
    if u.mark > 0. && dpx < u.soft.max(2.) {
        let depth = (-d).max(0.);
        let v = ((p[1] + 55.) / 112.).clamp(0., 1.);
        let (top, mid, base) = ([1.00, 0.56, 0.20], [0.96, 0.36, 0.06], [0.76, 0.20, 0.04]);
        let mut body = if v < 0.45 {
            mix(top, mid, v / 0.45)
        } else {
            mix(mid, base, (v - 0.45) / 0.55)
        };
        let shade = 1. + (0.78 - 1.) * smoothstep(0., 16., depth);
        let rim = (-depth / 2.2).exp();
        let sp = [(p[0] + 4.) / 18., (p[1] + 24.) / 24.];
        let spot = 0.26 * (-(sp[0] * sp[0] + sp[1] * sp[1])).exp();
        let drift = u.time * 0.45 + p[0] * 0.016 - p[1] * 0.011;
        let tint = mix(
            mix([1.0, 0.56, 0.32], [1.0, 0.74, 0.34], 0.5 + 0.5 * drift.sin()),
            [1.0, 0.58, 0.26],
            0.5 + 0.5 * (drift * 0.73 + 2.1).sin(),
        );
        let iris = 0.35 * u.iris * (1. - rim);
        let gain = 1.45 * (0.96 + 0.04 * breathe);
        for i in 0..3 {
            let mut b = body[i] * shade;
            b += rim * [1.0, 0.48, 0.14][i] * 0.32;
            b += spot * [1.0, 0.68, 0.36][i];
            b += (b * tint[i] * 1.18 - b) * iris;
            body[i] = b * gain;
            lit[i] = 1. - (-body[i] * u.exposure).exp() + add[i];
        }
        let edge = u.density.max(1.).max(u.soft);
        cover = (0.5 - dpx / edge).clamp(0., 1.) * u.mark;
    }
    (add, lit, cover)
}

/// Rows `rows` of a `w`-wide image, BGRA, filled by `pixel(x, y)` on every
/// core.
fn fill(w: u32, h: u32, pixel: &(dyn Fn(u32, u32) -> [u8; 4] + Sync)) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    let rows_per = (h as usize).div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (chunk, rows) in out.chunks_mut(rows_per * w as usize * 4).enumerate() {
            scope.spawn(move || {
                for (i, px) in rows.chunks_exact_mut(4).enumerate() {
                    let y = (chunk * rows_per + i / w as usize) as u32;
                    let x = (i % w as usize) as u32;
                    px.copy_from_slice(&pixel(x, y));
                }
            });
        }
    });
    out
}

fn image(w: u32, h: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// Straight-alpha BGRA for light added over the clear stage: the light's
/// brightest channel is its alpha, so over the black veil it reads as added.
fn light_px(add: [f32; 3]) -> [u8; 4] {
    let c = add.map(encode);
    let a = c[0].max(c[1]).max(c[2]);
    if a <= 0. {
        return [0; 4];
    }
    let q = |v: f32| ((v / a).clamp(0., 1.) * 255.).round() as u8;
    [q(c[2]), q(c[1]), q(c[0]), (a * 255.).round() as u8]
}

/// One frame of the light: the stage-wide light and the mark's body, each a
/// rectangle in device pixels.
pub struct Picture {
    glow: Option<Arc<RenderImage>>,
    body: Option<(Arc<RenderImage>, [f32; 4])>,
}

fn render(field: &Field, light: &Light) -> Picture {
    let (w, h) = (light.size[0].max(1.), light.size[1].max(1.));
    let mut glow = None;
    if light.bloom > 0. || light.pool > 0. {
        let k = (GLOW_BUDGET / (w * h)).sqrt().min(1.);
        let (gw, gh) = (((w * k).round() as u32).max(1), ((h * k).round() as u32).max(1));
        let (sx, sy) = (w / gw as f32, h / gh as f32);
        let bgra = fill(gw, gh, &|x, y| {
            let at = [(x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy];
            light_px(shade(light, field, at).0)
        });
        glow = image(gw, gh, bgra);
    }
    let mut body = None;
    if light.mark > 0. {
        // The field's rectangle, turned with the mark, padded by its softness.
        let [lx, ly, hx, hy] = DOMAIN;
        let (ca, sa) = (light.angle.cos(), light.angle.sin());
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for (px_, py_) in [(lx, ly), (hx, ly), (lx, hy), (hx, hy)] {
            // Inverse of the fragment's rotation: mark units to the stage.
            let rx = ca * px_ - sa * py_;
            let ry = sa * px_ + ca * py_;
            let (sx, sy) = (light.centre[0] + rx * light.scale, light.centre[1] + ry * light.scale);
            x0 = x0.min(sx);
            y0 = y0.min(sy);
            x1 = x1.max(sx);
            y1 = y1.max(sy);
        }
        let pad = light.soft.max(2.) + 2.;
        let (x0, y0) = ((x0 - pad).max(0.).floor(), (y0 - pad).max(0.).floor());
        let (x1, y1) = ((x1 + pad).min(w).ceil(), (y1 + pad).min(h).ceil());
        if x1 > x0 && y1 > y0 {
            let (bw, bh) = (x1 - x0, y1 - y0);
            let k = (BODY_BUDGET / (bw * bh)).sqrt().min(1.);
            let (iw, ih) = (((bw * k).round() as u32).max(1), ((bh * k).round() as u32).max(1));
            let (sx, sy) = (bw / iw as f32, bh / ih as f32);
            let bgra = fill(iw, ih, &|x, y| {
                let at = [x0 + (x as f32 + 0.5) * sx, y0 + (y as f32 + 0.5) * sy];
                let (_, lit, cover) = shade(light, field, at);
                if cover <= 0. {
                    return [0; 4];
                }
                let c = lit.map(encode);
                let q = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
                [q(c[2]), q(c[1]), q(c[0]), q(cover)]
            });
            body = image(iw, ih, bgra).map(|i| (i, [x0, y0, bw, bh]));
        }
    }
    Picture { glow, body }
}

/// The field, made on a worker from the stage's first frame; the frames it
/// lit, kept until GPUI has drawn them.
#[derive(Default)]
pub struct LightState {
    field: Option<Arc<Field>>,
    warming: Option<mpsc::Receiver<Field>>,
    failed: bool,
    last: Vec<(Light, Arc<Picture>)>,
    /// Pictures no longer drawn, their atlas tiles freed on the next frame.
    retired: Vec<Arc<Picture>>,
}
impl LightState {
    pub fn warm(&mut self, window: &mut Window) {
        for picture in self.retired.drain(..) {
            for image in picture.glow.iter().chain(picture.body.iter().map(|(i, _)| i)) {
                let _ = window.drop_image(image.clone());
            }
        }
        if self.field.is_some() || self.warming.is_some() || self.failed {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("stage-light".into())
            .spawn(move || {
                let _ = tx.send(Field {
                    values: mark_field(FIELD.0, FIELD.1),
                });
            });
        match spawned {
            Ok(_) => self.warming = Some(rx),
            Err(_) => self.failed = true,
        }
    }
    /// The mark at `light`; `wait` blocks for a field still being made.
    pub fn picture(&mut self, light: Light, wait: bool) -> Option<Arc<Picture>> {
        if self.field.is_none() {
            let rx = self.warming.as_ref()?;
            let made = if wait { rx.recv().ok() } else { rx.try_recv().ok() };
            match made {
                Some(field) => self.field = Some(Arc::new(field)),
                None => {
                    if wait {
                        self.failed = true;
                    }
                    return None;
                }
            }
            self.warming = None;
        }
        if let Some((_, picture)) = self.last.iter().find(|(at, _)| *at == light) {
            return Some(picture.clone());
        }
        let picture = Arc::new(render(self.field.as_ref()?, &light));
        if self.last.len() >= 2 {
            let (_, old) = self.last.remove(0);
            self.retired.push(old);
        }
        self.last.push((light, picture.clone()));
        Some(picture)
    }
}

/// Paints `picture` over `bounds`, the stage (the light under the body).
pub fn paint(bounds: Bounds<Pixels>, picture: &Picture, window: &mut Window) {
    let scale = window.scale_factor();
    if let Some(glow) = &picture.glow {
        let _ = window.paint_image(bounds, bounds, Default::default(), 0., glow.clone(), 0, false);
    }
    if let Some((body, [x, y, w, h])) = &picture.body {
        let rect = Bounds::new(
            point(bounds.origin.x + px(x / scale), bounds.origin.y + px(y / scale)),
            size(px(w / scale), px(h / scale)),
        );
        let _ = window.paint_image(rect, rect, Default::default(), 0., body.clone(), 0, false);
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{cue::CueSheet, intro::light_at};

    /// The CPU pass agrees with the Metal one's read-back expectations: a
    /// lit, opaque orange mark with nothing around it but its light.
    #[test]
    fn the_cpu_pass_draws_a_lit_mark_on_a_clear_ground() {
        let field = super::Field {
            values: super::mark_field(super::FIELD.0, super::FIELD.1),
        };
        let s = CueSheet::default();
        for motion in [true, false] {
            let mut l = light_at(3.6, &s, motion, (302., 196.), 0.2);
            if !motion {
                l.mark = 1.;
            }
            let (add, lit, cover) = super::shade(&l, &field, l.centre);
            assert!(cover > 0.99, "{motion}: the mark covers: {cover}");
            let c = lit.map(super::encode);
            assert!(c[0] > 0.78 && c[1] > 0.43 && c[2] > 0.15, "{motion}: lit: {c:?}");
            let (top, _, top_cover) = super::shade(&l, &field, [151., 5.]);
            assert_eq!(top_cover, 0., "{motion}: clear around the mark");
            assert!(top.iter().all(|v| super::encode(*v) < 90. / 255.), "{motion}: {top:?}");
            let _ = add;
        }
    }
}
