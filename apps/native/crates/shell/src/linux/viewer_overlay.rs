//! What Linux paints over (and around) the viewer's picture where macOS uses
//! Core Animation layers: the gizmo's outline and handles (the app's
//! `gizmo_layer` drawing, in the viewer's top-left points) and the agent's
//! corner glow under the picture. The app hands drawings in from any thread
//! (the gizmo lock still holds each back until its picture finished); the
//! editor view paints the newest in its viewer pass.
use gpui::{
    Background, Bounds, BoxShadow, ContentMask, Corners, PaintQuad, PathBuilder, Pixels, Point,
    RenderImage, Window, point, px, rgba, size,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// One shape of a drawing, in the viewer's top-left points.
#[derive(Clone, Debug, PartialEq)]
pub enum Figure {
    /// x, y, width, height.
    Rect([f64; 4]),
    Ellipse([f64; 4]),
    Line([f64; 4]),
    /// A closed polygon.
    Polygon(Vec<[f64; 2]>),
    /// A closed polygon with its corners rounded by the second value.
    Rounded(Vec<[f64; 2]>, f64),
}
/// A soft black halo: opacity, blur radius and drop, points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Halo {
    pub opacity: f32,
    pub radius: f32,
    pub offset: f32,
}
/// One shape layer's paint and the figures it draws.
#[derive(Clone, Debug, PartialEq)]
pub struct Paint {
    pub fill: Option<[f32; 4]>,
    pub stroke: Option<[f32; 4]>,
    /// Stroke width in points; 0 is one device pixel.
    pub width: f32,
    pub halo: Option<Halo>,
    pub figures: Vec<Figure>,
}
/// The outline and handles, bottom to top, for a viewer `view` points big.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub view: [f64; 2],
    pub paints: Vec<Paint>,
}

/// A fade of the glow's opacity on a spring (mass 1), or a plain
/// ease-in-out of `reduced` seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fade {
    pub from: f32,
    pub to: f32,
    pub start: Instant,
    pub stiffness: f64,
    pub damping: f64,
    pub reduced: Option<f64>,
}
impl Fade {
    pub fn settled(to: f32) -> Self {
        Self {
            from: to,
            to,
            start: Instant::now(),
            stiffness: 0.,
            damping: 0.,
            reduced: Some(0.),
        }
    }
    /// How long it runs: the spring's settling time (Core Animation's
    /// `settlingDuration`), or the reduced length.
    pub fn length(&self) -> Duration {
        if let Some(r) = self.reduced {
            return Duration::from_secs_f64(r.max(0.));
        }
        Duration::from_secs_f64(settling(self.stiffness, self.damping))
    }
    /// The opacity `at`.
    pub fn at(&self, at: Instant) -> f32 {
        let t = at.saturating_duration_since(self.start).as_secs_f64();
        let progress = match self.reduced {
            Some(r) if r <= 0. => 1.,
            Some(r) => ease_in_out((t / r).min(1.)),
            None if t >= self.length().as_secs_f64() => 1.,
            None => spring(self.stiffness, self.damping, t),
        };
        (self.from + (self.to - self.from) * progress as f32).clamp(0., 1.)
    }
    pub fn running(&self, at: Instant) -> bool {
        at.saturating_duration_since(self.start) < self.length()
    }
}
/// A unit step through a damped spring of mass 1 from rest: 0 at `t` = 0,
/// settling at 1.
pub fn spring(stiffness: f64, damping: f64, t: f64) -> f64 {
    if !(stiffness > 0.) {
        return 1.;
    }
    let w0 = stiffness.sqrt();
    let zeta = damping / (2. * w0);
    let x = if zeta < 1. {
        let wd = w0 * (1. - zeta * zeta).sqrt();
        (-zeta * w0 * t).exp() * ((wd * t).cos() + zeta * w0 / wd * (wd * t).sin())
    } else if (zeta - 1.).abs() < 1e-9 {
        (-w0 * t).exp() * (1. + w0 * t)
    } else {
        let s = (zeta * zeta - 1.).sqrt();
        let (r1, r2) = (-w0 * (zeta - s), -w0 * (zeta + s));
        (r2 * (r1 * t).exp() - r1 * (r2 * t).exp()) / (r2 - r1)
    };
    1. - x
}
/// When a spring's step stays within a thousandth of its target.
pub fn settling(stiffness: f64, damping: f64) -> f64 {
    if !(stiffness > 0.) {
        return 0.;
    }
    let step = 1. / 240.;
    let mut last_out = 0.;
    let mut t = 0.;
    while t < 10. {
        if (1. - spring(stiffness, damping, t)).abs() > 1e-3 {
            last_out = t + step;
        }
        t += step;
    }
    last_out
}
/// Core Animation's ease-in-ease-out: the cubic Bézier (0.42, 0, 0.58, 1).
pub fn ease_in_out(x: f64) -> f64 {
    if !(x > 0.) {
        return 0.;
    }
    if x >= 1. {
        return 1.;
    }
    let bez = |t: f64, a: f64, b: f64| {
        3. * (1. - t) * (1. - t) * t * a + 3. * (1. - t) * t * t * b + t * t * t
    };
    let (mut lo, mut hi) = (0., 1.);
    for _ in 0..32 {
        let mid = (lo + hi) / 2.;
        if bez(mid, 0.42, 0.58) < x {
            lo = mid
        } else {
            hi = mid
        }
    }
    bez((lo + hi) / 2., 0., 1.)
}

/// The agent's glow: four corner textures under the picture.
#[derive(Clone)]
pub struct Glow {
    pub image: Arc<RenderImage>,
    /// Each corner's side, points.
    pub side: f64,
    pub fade: Fade,
    /// The slow drift (each corner on its own path): its start, the drift
    /// period and how far a corner sways (points).
    pub drift: Option<(Instant, f64, f64)>,
}
/// Each corner's sign from the centre on screen (x right, y down):
/// bottom-left, bottom-right, top-left, top-right, as macOS orders them.
pub const CORNERS: [[f64; 2]; 4] = [[-1., 1.], [1., 1.], [-1., -1.], [1., -1.]];
const PERIODS: [f64; 4] = [1.0, 1.23, 0.87, 1.41];
/// An autoreversing ease-in-out from `from` to `to` over `length`, its
/// clock offset by `length * phase` (a repeating CABasicAnimation).
fn swing(t: f64, from: f64, to: f64, length: f64, phase: f64) -> f64 {
    if !(length > 0.) {
        return from;
    }
    let p = ((t + length * phase) / length).rem_euclid(2.);
    let u = if p < 1. { p } else { 2. - p };
    from + (to - from) * ease_in_out(u)
}
impl Glow {
    /// Corner `i`'s offset (points, screen y down) and opacity `t` seconds
    /// into the drift.
    pub fn corner(&self, i: usize, at: Instant) -> ([f64; 2], f32) {
        let Some((start, drift, reach)) = self.drift else {
            return ([0., 0.], 1.);
        };
        let t = at.saturating_duration_since(start).as_secs_f64();
        let [sx, sy] = CORNERS[i];
        let period = drift * PERIODS[i];
        let fi = i as f64;
        (
            [
                swing(t, 0., -sx * reach, period * 0.5, 0.17 * fi),
                swing(t, 0., -sy * reach, period * 0.37, 0.41 * fi),
            ],
            swing(t, 1., 0.72, period * 0.29, 0.29 * fi) as f32,
        )
    }
}

#[derive(Default)]
struct State {
    scene: Option<Scene>,
    glow: Option<Glow>,
    scale: Option<f32>,
    size: Option<[f64; 2]>,
}
/// The shared overlay: the app writes it (any thread), the editor view
/// paints it and repaints when it changes ([`ViewerOverlay::changes`]).
#[derive(Clone)]
pub struct ViewerOverlay {
    state: Arc<Mutex<State>>,
    changed: (async_channel::Sender<()>, async_channel::Receiver<()>),
}
impl Default for ViewerOverlay {
    fn default() -> Self {
        Self {
            state: Default::default(),
            changed: async_channel::bounded(1),
        }
    }
}
impl ViewerOverlay {
    fn changed(&self) {
        let _ = self.changed.0.try_send(());
    }
    /// One message per change (at most one queued): repaint on each.
    pub fn changes(&self) -> async_channel::Receiver<()> {
        self.changed.1.clone()
    }
    /// The outline and handles (`None`: cleared), on screen at the next paint.
    pub fn show(&self, scene: Option<Scene>) {
        self.state.lock().unwrap().scene = scene;
        self.changed();
    }
    pub fn scene(&self) -> Option<Scene> {
        self.state.lock().unwrap().scene.clone()
    }
    pub fn set_glow(&self, glow: Option<Glow>) {
        self.state.lock().unwrap().glow = glow;
        self.changed();
    }
    pub fn update_glow(&self, f: impl FnOnce(&mut Glow)) {
        if let Some(g) = self.state.lock().unwrap().glow.as_mut() {
            f(g);
        }
        self.changed();
    }
    pub fn glow(&self) -> Option<Glow> {
        self.state.lock().unwrap().glow.clone()
    }
    /// The viewer window's device pixels per point, as last painted.
    pub fn scale(&self) -> Option<f32> {
        self.state.lock().unwrap().scale
    }
    /// The viewer's size (points), as last painted.
    pub fn size(&self) -> Option<[f64; 2]> {
        self.state.lock().unwrap().size
    }
    /// What the view last painted the viewer at: its device pixels per
    /// point and its size (points).
    pub fn set_view(&self, scale: f32, size: [f64; 2]) {
        let mut s = self.state.lock().unwrap();
        if scale.is_finite() && scale > 0. {
            s.scale = Some(scale);
        }
        if size.iter().all(|v| v.is_finite() && *v > 0.) {
            s.size = Some(size);
        }
    }
}

/// A glow corner texture for [`Glow::image`]: premultiplied RGBA `side`
/// pixels square, as the app's `blob` makes it (GPUI images are straight
/// BGRA).
pub fn glow_image(pixels: &[u8], side: usize) -> Option<Arc<RenderImage>> {
    if side == 0 || pixels.len() != side * side * 4 {
        return None;
    }
    let mut bgra = Vec::with_capacity(pixels.len());
    for p in pixels.chunks_exact(4) {
        let a = p[3];
        let straight = |c: u8| {
            if a == 0 {
                0
            } else {
                ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8
            }
        };
        bgra.extend_from_slice(&[straight(p[2]), straight(p[1]), straight(p[0]), a]);
    }
    let buffer = image::RgbaImage::from_raw(side as u32, side as u32, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

/// Paints the glow's corners in the viewer `slot` (under the picture: call
/// before it). True while it animates (another frame is due).
pub fn paint_glow(window: &mut Window, slot: Bounds<Pixels>, glow: &Glow, now: Instant) -> bool {
    let opacity = glow.fade.at(now);
    let animating = glow.fade.running(now) || glow.drift.is_some() && opacity > 0.;
    if opacity <= 0.001 {
        return animating;
    }
    let (x0, y0) = (
        f64::from(f32::from(slot.origin.x)),
        f64::from(f32::from(slot.origin.y)),
    );
    let (w, h) = (
        f64::from(f32::from(slot.size.width)),
        f64::from(f32::from(slot.size.height)),
    );
    window.with_content_mask(
        Some(ContentMask {
            bounds: slot,
            ..Default::default()
        }),
        |window| {
            for i in 0..4 {
                let ([dx, dy], corner_opacity) = glow.corner(i, now);
                let [sx, sy] = CORNERS[i];
                let cx = x0 + if sx < 0. { 0. } else { w } + dx;
                let cy = y0 + if sy < 0. { 0. } else { h } + dy;
                let half = glow.side / 2.;
                let b = Bounds::new(
                    point(px((cx - half) as f32), px((cy - half) as f32)),
                    size(px(glow.side as f32), px(glow.side as f32)),
                );
                window.with_opacity(Some(opacity * corner_opacity), |window| {
                    let _ = window.paint_image(
                        b,
                        b,
                        Corners::default(),
                        0.,
                        glow.image.clone(),
                        0,
                        false,
                    );
                });
            }
        },
    );
    animating
}

fn colour(c: [f32; 4]) -> Background {
    let [r, g, b, a] =
        c.map(|v| (if v.is_finite() { v.clamp(0., 1.) } else { 0. } * 255.).round() as u32);
    rgba(r << 24 | g << 16 | b << 8 | a).into()
}
fn pt(origin: Point<Pixels>, [x, y]: [f64; 2]) -> Point<Pixels> {
    point(origin.x + px(x as f32), origin.y + px(y as f32))
}
fn bounds(origin: Point<Pixels>, [x, y, w, h]: [f64; 4], grow: f64) -> Bounds<Pixels> {
    Bounds::new(
        pt(origin, [x - grow, y - grow]),
        size(
            px((w + 2. * grow).max(0.) as f32),
            px((h + 2. * grow).max(0.) as f32),
        ),
    )
}
/// `points`, their corners cut by `round` and joined by curves through
/// the corner (a tangent arc's close match).
fn outline(points: &[[f64; 2]], round: f64, builder: &mut PathBuilder, origin: Point<Pixels>) {
    let n = points.len();
    if n < 3 {
        return;
    }
    if round <= 0. {
        builder.move_to(pt(origin, points[0]));
        for p in &points[1..] {
            builder.line_to(pt(origin, *p));
        }
        builder.close();
        return;
    }
    let toward = |a: [f64; 2], b: [f64; 2], d: f64| {
        let l = (b[0] - a[0]).hypot(b[1] - a[1]).max(1e-9);
        let d = d.min(l / 2.);
        [a[0] + (b[0] - a[0]) / l * d, a[1] + (b[1] - a[1]) / l * d]
    };
    for i in 0..n {
        let (prev, c, next) = (points[(i + n - 1) % n], points[i], points[(i + 1) % n]);
        let (a, b) = (toward(c, prev, round), toward(c, next, round));
        if i == 0 {
            builder.move_to(pt(origin, a));
        } else {
            builder.line_to(pt(origin, a));
        }
        builder.curve_to(pt(origin, b), pt(origin, c));
    }
    builder.close();
}
fn path(figure: &Figure, stroke: Option<f64>, origin: Point<Pixels>) -> Option<gpui::Path<Pixels>> {
    let mut b = match stroke {
        Some(w) => PathBuilder::stroke(px(w as f32)),
        None => PathBuilder::fill(),
    };
    match figure {
        Figure::Line([x0, y0, x1, y1]) => {
            b.move_to(pt(origin, [*x0, *y0]));
            b.line_to(pt(origin, [*x1, *y1]));
        }
        Figure::Polygon(p) => outline(p, 0., &mut b, origin),
        Figure::Rounded(p, r) => outline(p, *r, &mut b, origin),
        Figure::Rect([x, y, w, h]) => outline(
            &[[*x, *y], [x + w, *y], [x + w, y + h], [*x, y + h]],
            0.,
            &mut b,
            origin,
        ),
        Figure::Ellipse(_) => return None,
    }
    b.build().ok()
}
/// A stroke `width` wide over `figure` (centred on its edge, as a shape
/// layer strokes), in `ink`.
fn stroke(
    window: &mut Window,
    figure: &Figure,
    width: f64,
    ink: Background,
    origin: Point<Pixels>,
) {
    match figure {
        Figure::Rect(r) | Figure::Ellipse(r) => {
            let radius = match figure {
                Figure::Ellipse(_) => (r[2].min(r[3]) / 2. + width / 2.) as f32,
                _ => 0.,
            };
            window.paint_quad(
                PaintQuad::new(bounds(origin, *r, width / 2.))
                    .corner_radii(Corners::all(px(radius)))
                    .border_widths(px(width as f32))
                    .border_color(ink),
            );
        }
        Figure::Line([x0, y0, x1, y1]) if (y0 - y1).abs() < 1e-6 || (x0 - x1).abs() < 1e-6 => {
            let (l, t) = (x0.min(*x1), y0.min(*y1));
            let r = [
                l - width / 2.,
                t - width / 2.,
                (x1 - x0).abs() + width,
                (y1 - y0).abs() + width,
            ];
            let r = if (y0 - y1).abs() < 1e-6 {
                [l, r[1], (x1 - x0).abs(), width]
            } else {
                [r[0], t, width, (y1 - y0).abs()]
            };
            window.paint_quad(PaintQuad::new(bounds(origin, r, 0.)).background(ink));
        }
        _ => {
            if let Some(p) = path(figure, Some(width), origin) {
                window.paint_path(p, ink);
            }
        }
    }
}
fn fill(window: &mut Window, figure: &Figure, ink: Background, origin: Point<Pixels>) {
    match figure {
        Figure::Rect(r) => {
            window.paint_quad(PaintQuad::new(bounds(origin, *r, 0.)).background(ink))
        }
        Figure::Ellipse(r) => window.paint_quad(
            PaintQuad::new(bounds(origin, *r, 0.))
                .corner_radii(Corners::all(px((r[2].min(r[3]) / 2.) as f32)))
                .background(ink),
        ),
        Figure::Line(_) => {}
        _ => {
            if let Some(p) = path(figure, None, origin) {
                window.paint_path(p, ink);
            }
        }
    }
}
fn halo(window: &mut Window, p: &Paint, figure: &Figure, width: f64, origin: Point<Pixels>) {
    let Some(h) = p.halo else { return };
    let drop = point(origin.x, origin.y + px(h.offset));
    let black = |a: f32| colour([0., 0., 0., h.opacity * a]);
    match (figure, p.fill.is_some()) {
        (Figure::Rect(r) | Figure::Ellipse(r), true) => {
            let radius = match figure {
                Figure::Ellipse(_) => (r[2].min(r[3]) / 2.) as f32,
                _ => 0.,
            };
            window.paint_drop_shadows(
                bounds(drop, *r, 0.),
                Corners::all(px(radius)),
                0.,
                &[BoxShadow {
                    color: black(1.),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(h.radius),
                    spread_radius: px(0.),
                    inset: false,
                }],
            );
        }
        // A stroke's halo follows the stroke, never its inside: soft rings
        // widening and fading out to the blur radius.
        _ => {
            for (grow, a) in [(1., 0.45), (2., 0.25), (3., 0.12)] {
                let w = width + f64::from(h.radius) * grow / 1.5;
                if p.fill.is_some() {
                    fill(window, figure, black(a), drop);
                }
                stroke(window, figure, w, black(a), drop);
            }
        }
    }
}
/// Paints `scene` with the viewer view's top-left at `origin`, inside `clip`.
pub fn paint_scene(
    window: &mut Window,
    scene: &Scene,
    origin: Point<Pixels>,
    clip: Bounds<Pixels>,
) {
    let hairline = 1. / f64::from(window.scale_factor()).max(1.);
    window.with_content_mask(
        Some(ContentMask {
            bounds: clip,
            ..Default::default()
        }),
        |window| {
            for p in &scene.paints {
                let width = if p.width > 0. {
                    f64::from(p.width)
                } else {
                    hairline
                };
                for figure in &p.figures {
                    halo(window, p, figure, width, origin);
                }
                for figure in &p.figures {
                    if let Some(f) = p.fill {
                        fill(window, figure, colour(f), origin);
                    }
                    if let Some(s) = p.stroke {
                        stroke(window, figure, width, colour(s), origin);
                    }
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_change_asks_for_a_repaint() {
        let o = ViewerOverlay::default();
        let changes = o.changes();
        assert!(changes.try_recv().is_err());
        let scene = Scene {
            view: [10., 10.],
            paints: vec![],
        };
        o.show(Some(scene.clone()));
        o.show(Some(scene.clone()));
        assert_eq!(o.scene(), Some(scene));
        assert!(changes.try_recv().is_ok());
        assert!(changes.try_recv().is_err());
        o.show(None);
        assert_eq!(o.scene(), None);
        assert!(changes.try_recv().is_ok());
        o.set_view(0., [0., 10.]);
        assert_eq!((o.scale(), o.size()), (None, None));
        o.set_view(1.5, [640., 360.]);
        assert_eq!((o.scale(), o.size()), (Some(1.5), Some([640., 360.])));
    }
    #[test]
    fn glow_images_are_straight_bgra() {
        assert!(glow_image(&[0; 12], 2).is_none());
        let premultiplied = [100, 50, 0, 128, 0, 0, 0, 0, 10, 20, 30, 255, 0, 0, 0, 255];
        let image = glow_image(&premultiplied, 2).unwrap();
        let bytes = image.as_bytes(0).unwrap();
        assert_eq!(&bytes[..4], &[0, 100, 199, 128]);
        assert_eq!(&bytes[4..8], &[0, 0, 0, 0]);
        assert_eq!(&bytes[8..12], &[30, 20, 10, 255]);
    }
    #[test]
    fn springs_settle_on_their_target() {
        for (k, d) in [(200., 25.), (120., 10.), (400., 60.)] {
            assert_eq!(spring(k, d, 0.), 0.);
            let s = settling(k, d);
            assert!(s > 0. && s < 10., "{k} {d}: {s}");
            assert!((spring(k, d, s) - 1.).abs() <= 1.1e-3);
        }
    }
    #[test]
    fn fades_run_from_where_they_start_to_their_end() {
        let start = Instant::now();
        let f = Fade {
            from: 0.25,
            to: 1.,
            start,
            stiffness: 200.,
            damping: 25.,
            reduced: None,
        };
        assert!((f.at(start) - 0.25).abs() < 1e-6);
        assert_eq!(f.at(start + f.length()), 1.);
        let r = Fade {
            reduced: Some(0.2),
            ..f
        };
        assert!((r.at(start + Duration::from_millis(100)) - 0.625).abs() < 0.01);
        assert!(!r.running(start + Duration::from_millis(250)));
        assert_eq!(Fade::settled(0.).at(start), 0.);
    }
    #[test]
    fn ease_in_out_is_core_animations_curve() {
        assert_eq!(ease_in_out(0.), 0.);
        assert!((ease_in_out(1.) - 1.).abs() < 1e-6);
        assert!((ease_in_out(0.5) - 0.5).abs() < 1e-6);
        assert!(ease_in_out(0.25) < 0.25 && ease_in_out(0.75) > 0.75);
    }
    #[test]
    fn corners_drift_toward_the_centre_and_breathe() {
        let image = Arc::new(RenderImage::new([image::Frame::new(
            image::RgbaImage::new(1, 1),
        )]));
        let start = Instant::now();
        let glow = Glow {
            image,
            side: 100.,
            fade: Fade::settled(1.),
            drift: Some((start, 10., 8.)),
        };
        for i in 0..4 {
            let ([dx, dy], a) = glow.corner(i, start + Duration::from_secs_f64(1.3));
            let [sx, sy] = CORNERS[i];
            // Inward from each corner: against its sign, never past the sway.
            assert!(dx * sx <= 1e-9 && dx.abs() <= 8. + 1e-9, "{i}: {dx}");
            assert!(dy * sy <= 1e-9 && dy.abs() <= 8. + 1e-9, "{i}: {dy}");
            assert!((0.72..=1.).contains(&a));
        }
        let still = Glow {
            drift: None,
            ..glow
        };
        assert_eq!(still.corner(2, start), ([0., 0.], 1.));
    }
}
