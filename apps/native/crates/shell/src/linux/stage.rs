//! The first-run stage on Linux: macOS's screening room (`stage/mod.rs`)
//! without AppKit or Metal. One clear, undecorated fullscreen window over the
//! desktop: the same cue sheet, veil, credit, mark and light (`light`'s pass
//! on the CPU) and wordmark, then the Welcome window comes up out of the
//! mark's light with a spring cross-fade in place of the distortion wave
//! (macOS's Reduce Motion reveal). Once the Welcome stands in its own real
//! window (`StageEvent::WindowLive`) the veil and the light go down
//! (`Curtain`) and the stage leaves. A compositor without transparency shows
//! the veil as solid black: the intro still plays, on the dark.
#[path = "../stage/cue.rs"]
pub mod cue;
#[path = "../stage/intro.rs"]
pub mod intro;
#[path = "../stage/light.rs"]
pub mod light;

use crate::kit::Recipes;
use crate::native_control::BuildSnapshot;
use crate::welcome_view::WelcomeView;
use cue::smooth;
pub use cue::{CueSheet, Phase};
use gpui::{prelude::*, *};
use pm_design::{Elevation, Tokens};
use pm_wave::bezier_ease;
use std::{rc::Rc, time::Instant};

/// A sound cue (`cue::Sound::id`) reached.
pub type OnSound = Rc<dyn Fn(&str, &mut App)>;

/// Seconds the window takes to fade in after a Skip.
const SKIP_FADE: f64 = 0.35;
/// The reveal's cross-fade without motion, seconds (macOS's Reduce Motion).
const REDUCED_REVEAL: f64 = 0.3;
/// The hand-off: the window eases out while the veil fades.
const WINDOW_OUT: f64 = 0.32;
/// The drawn window rises these points into place as it arrives.
const REVEAL_RISE: f32 = 10.;
const WINDOW_RADIUS: f32 = 16.;

/// The stage's lights after the reveal (`stage/mod.rs`'s `Curtain`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Curtain {
    down: Option<f64>,
    out: Option<f64>,
    gone: bool,
}
impl Curtain {
    pub fn native_shown(&mut self, t: f64) {
        self.down.get_or_insert(t);
    }
    pub fn hand_off(&mut self, t: f64) {
        self.out.get_or_insert(t);
    }
    pub fn out_since(&self, t: f64) -> Option<f64> {
        self.out.map(|at| t - at)
    }
    pub fn handing_off(&self) -> bool {
        self.out.is_some()
    }
    pub fn left(&self, sheet: &CueSheet, motion: bool, t: f64) -> f64 {
        if self.gone {
            return 0.;
        }
        let down = self.down.map_or(1., |at| sheet.lights_left(t - at, motion));
        let out = self.out.map_or(1., |at| sheet.veil_left(t - at));
        (down * out).clamp(0., 1.)
    }
    pub fn fading(&self) -> bool {
        !self.gone && (self.down.is_some() || self.out.is_some())
    }
    pub fn take_dark(&mut self, sheet: &CueSheet, motion: bool, t: f64, force: bool) -> bool {
        if !self.fading() || !(force || self.left(sheet, motion, t) <= 0.) {
            return false;
        }
        self.gone = true;
        true
    }
    pub fn gone(&self) -> bool {
        self.gone
    }
}

pub enum StageEvent {
    /// The drawn window stands complete: the owner opens the real one.
    WindowLive,
    /// The lights are out: the stage window goes.
    Dark,
}

pub struct Stage {
    pub sheet: CueSheet,
    pub tokens: Tokens,
    light: light::LightState,
    opened: Instant,
    /// Tests and recordings pin the clock (seconds).
    pub clock: Option<f64>,
    /// Captures wait for the light instead of skipping frames.
    pub wait: bool,
    offset: f64,
    skipped_at: Option<f64>,
    card: Option<Entity<WelcomeView>>,
    last_t: f64,
    on_sound: Option<OnSound>,
    focus: FocusHandle,
    curtain: Curtain,
    live_sent: bool,
    native: Option<AnyWindowHandle>,
}
impl EventEmitter<StageEvent> for Stage {}

impl Stage {
    /// `intro` false: the window at once.
    pub fn new(tokens: Tokens, sheet: CueSheet, intro: bool, cx: &mut Context<Self>) -> Self {
        let offset = if intro { 0. } else { sheet.length() };
        Self {
            sheet,
            tokens,
            light: light::LightState::default(),
            opened: Instant::now(),
            clock: None,
            wait: false,
            offset,
            skipped_at: None,
            card: None,
            last_t: -1.,
            on_sound: None,
            focus: cx.focus_handle(),
            curtain: Curtain::default(),
            live_sent: false,
            native: None,
        }
    }
    pub fn on_sound(&mut self, play: OnSound) {
        self.on_sound = Some(play);
    }
    pub fn set_card(&mut self, card: Entity<WelcomeView>, cx: &mut Context<Self>) {
        self.card = Some(card);
        cx.notify();
    }
    pub fn card(&self) -> Option<&Entity<WelcomeView>> {
        self.card.as_ref()
    }
    /// The real Welcome window is up: the lights go down around it.
    pub fn host_natively(&mut self, native: AnyWindowHandle, cx: &mut Context<Self>) {
        self.native = Some(native);
        let t = self.now();
        self.curtain.native_shown(t);
        cx.notify();
    }
    pub fn native_window(&self) -> Option<AnyWindowHandle> {
        self.native
    }
    fn raw(&self) -> f64 {
        self.clock
            .unwrap_or_else(|| self.opened.elapsed().as_secs_f64())
    }
    pub fn now(&self) -> f64 {
        self.raw() + self.offset
    }
    fn motion(&self) -> bool {
        !self.tokens.accessibility.reduce_motion
    }
    /// Esc, a click or Skip: straight to the window, with a short fade.
    pub fn skip(&mut self, cx: &mut Context<Self>) {
        let t = self.now();
        let window = self.sheet.length();
        if t >= window {
            return;
        }
        self.offset += window - t;
        self.skipped_at = Some(window);
        cx.notify();
    }
    /// The last step: what is left of the stage fades from the app's first
    /// window; dark, the stage tells its owner (`StageEvent::Dark`).
    pub fn hand_off(&mut self, cx: &mut Context<Self>) {
        let start = self.now().max(self.sheet.length());
        self.offset += start - self.now();
        self.curtain.hand_off(start);
        cx.notify();
    }
    /// The safety net: the lights out now, whatever the curtain's progress.
    pub fn lights_out(&mut self, force: bool, cx: &mut Context<Self>) {
        let (motion, t) = (self.motion(), self.now());
        if self.curtain.take_dark(&self.sheet, motion, t, force) {
            cx.emit(StageEvent::Dark);
        }
    }
    fn sounds(&mut self, t: f64, cx: &mut Context<Self>) {
        if t > self.last_t {
            let ids: Vec<&'static str> = self
                .sheet
                .sounds_between(self.last_t, t)
                .map(|s| s.id)
                .collect();
            if t - self.last_t < 0.5
                && let Some(play) = &self.on_sound
            {
                for id in ids {
                    let (play, id) = (play.clone(), id.to_owned());
                    cx.defer(move |cx| play(&id, cx));
                }
            }
        }
        self.last_t = t;
    }
    /// The mark and its light at `t` (clear elsewhere), filling the stage.
    fn room(&mut self, t: f64, area: Size<Pixels>, scale: f32) -> AnyElement {
        let size = (
            (f32::from(area.width) * scale).round(),
            (f32::from(area.height) * scale).round(),
        );
        let at = t.min(self.sheet.hold);
        let mut light = intro::light_at(at, &self.sheet, self.motion(), size, scale);
        if t >= self.sheet.window {
            // The window comes up where the mark was: only its light stays.
            let u = self.reveal(t);
            light.mark *= (1. - u) as f32;
        }
        let picture = self.light.picture(light, self.wait);
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                if let Some(picture) = picture {
                    light::paint(bounds, &picture, window);
                }
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }
    /// How far the window has come up at `t` (0 to 1).
    fn reveal(&self, t: f64) -> f64 {
        let run = if self.motion() {
            (self.sheet.length() - self.sheet.window).max(0.01)
        } else {
            REDUCED_REVEAL
        };
        smooth(((t - self.sheet.window) / run).clamp(0., 1.))
    }
    fn intro(&mut self, t: f64, area: Size<Pixels>, scale: f32) -> AnyElement {
        let motion = self.motion();
        let words_t = t.min(self.sheet.window);
        let words_fade = if motion && t >= self.sheet.window {
            // The wordmark clears early, as the dots wake.
            let u = self.generation_progress(t).1;
            1. - bezier_ease([0.40, 0.0, 0.20, 1.0], (u / 0.28).clamp(0., 1.)) as f32
        } else {
            1. - self.reveal(t) as f32
        };
        div()
            .id("stage-intro")
            .relative()
            .size_full()
            .overflow_hidden()
            .child(self.room(t, area, scale))
            .child(intro::credit(t, &self.sheet, area, scale))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(words_fade)
                    .child(intro::words(
                        words_t,
                        &self.sheet,
                        area,
                        &self.tokens,
                        scale,
                        motion,
                    )),
            )
            .into_any_element()
    }
    fn window_rect(&self, area: Size<Pixels>) -> Bounds<Pixels> {
        let m = &self.tokens.metrics;
        let size = size(px(m.welcome_width), px(m.welcome_height));
        Bounds::new(
            point(
                (area.width - size.width) / 2.,
                (area.height - size.height) / 2.,
            ),
            size,
        )
    }
    /// The drawn Welcome window, `presence` of the way up (0 to 1).
    fn window(&self, rect: Bounds<Pixels>, presence: f32) -> AnyElement {
        let t = &self.tokens;
        let mut ground = div()
            .id("stage-window")
            .debug_selector(|| "stage-window".into())
            .relative()
            .w(rect.size.width)
            .h(rect.size.height)
            .corner(t, WINDOW_RADIUS)
            .border_1()
            .border_color(rgba((t.colors.text << 8) | 0x16))
            .overflow_hidden()
            .child(crate::welcome_view::stage_ground());
        if presence > 0.5 {
            ground = ground.elevated(t, Elevation::Raised);
        }
        if let Some(card) = &self.card {
            ground = ground.child(div().absolute().inset_0().child(card.clone()));
        }
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .relative()
                    .top(px(REVEAL_RISE * (1. - presence)))
                    .opacity(presence)
                    .child(ground),
            )
            .into_any_element()
    }
    /// Seconds since the window began and its share of the run (0 to 1).
    fn generation_progress(&self, t: f64) -> (f32, f64) {
        let run = (self.sheet.length() - self.sheet.window).max(0.01);
        let elapsed = (t - self.sheet.window).max(0.);
        (elapsed as f32, (elapsed / run).clamp(0., 1.))
    }
    /// The Welcome window generating as a panel does: an aurora wakes on its
    /// ground while the card refines out of dots, then resolves crisp.
    fn generation(&self, t: f64, rect: Bounds<Pixels>) -> AnyElement {
        let (elapsed, u) = self.generation_progress(t);
        let enter = smooth((u / 0.16).clamp(0., 1.)) as f32;
        let shadow = smooth(((u - 0.10) / 0.45).clamp(0., 1.)) as f32;
        let opening = (u / 0.34).clamp(0., 1.) as f32;
        let detail = pm_design::dots::detail(
            ((u - 0.06).max(0.) / 0.58).clamp(0., 1.) as f32 * pm_design::dots::REFINE_SECONDS,
        );
        let resolve = pm_design::dots::resolve(
            ((u - 0.54).max(0.) / 0.42).clamp(0., 1.) as f32 * pm_design::dots::RESOLVE_SECONDS,
        );
        let aurora = (enter * (1. - resolve)).clamp(0., 1.);
        let content_alpha = smooth(((u - 0.06) / 0.14).clamp(0., 1.)) as f32;
        let (tokens, c) = (&self.tokens, &self.tokens.colors);
        let place = |d: Div| {
            d.absolute()
                .left(rect.origin.x)
                .top(rect.origin.y)
                .w(rect.size.width)
                .h(rect.size.height)
        };
        let mut stage = div().absolute().inset_0();
        if shadow > 0.005 {
            stage = stage.child(
                place(div())
                    .rounded(px(WINDOW_RADIUS))
                    .map(|d| faded_shadow(d.elevated(tokens, Elevation::Raised), shadow)),
            );
        }
        if enter <= 0.005 {
            return stage.into_any_element();
        }
        let mut win = place(div())
            .id("stage-window")
            .debug_selector(|| "stage-window".into())
            .corner(tokens, WINDOW_RADIUS)
            .border_1()
            .border_color(rgba((c.text << 8) | 0x16))
            .overflow_hidden()
            .opacity(enter)
            .bg(rgb(crate::scale().colors.welcome_ground));
        if resolve > 0.005 {
            win = win.child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(resolve)
                    .child(crate::welcome_view::stage_ground()),
            );
        }
        if aurora > 0.005 {
            win = win.child(div().absolute().inset_0().filter(vec![Filter::DotAurora {
                age: elapsed,
                opening,
                fade: aurora,
                palette: pm_design::dots::aurora_palette(c.accent, c.text, c.muted),
            }]));
        }
        if let Some(card) = &self.card
            && content_alpha > 0.005
        {
            let mut content = div()
                .absolute()
                .inset_0()
                .opacity(content_alpha)
                .child(card.clone());
            if resolve < 1. {
                content = content.filter(vec![Filter::DotMatrix {
                    detail,
                    resolve,
                    accent: c.accent,
                }]);
            }
            win = win.child(content);
        }
        stage.child(win).into_any_element()
    }
    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            self.skip(cx);
        }
    }
}

impl Render for Stage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.now();
        self.sounds(t, cx);
        self.light.warm(window);
        let area = window.bounds().size;
        let scale = window.scale_factor();
        let phase = self.sheet.phase(t);
        let live = self.sheet.length();
        let resting = t > live + 0.5 && !self.curtain.fading();
        if self.clock.is_none() && !resting {
            window.request_animation_frame();
        }
        let opened = self.raw();
        let mut veil = if self.tokens.accessibility.reduce_transparency {
            self.sheet.dim.at(opened).min(1.) as f32
        } else {
            self.sheet.veil(opened, t) as f32
        };
        let mut stage_alpha = smooth(opened / if self.motion() { 0.35 } else { 0.6 }) as f32;
        let lights = self.curtain.left(&self.sheet, self.motion(), t) as f32;
        stage_alpha *= lights;
        veil *= lights;
        if lights <= 0. {
            self.lights_out(false, cx);
        }
        let rect = self.window_rect(area);
        let picture: AnyElement = if let Some(since) = self.curtain.out_since(t) {
            let out = smooth(since / WINDOW_OUT) as f32;
            div()
                .size_full()
                .child(self.room(t, area, scale))
                .when(self.native.is_none(), |d| {
                    d.child(self.window(rect, 1. - out))
                })
                .into_any_element()
        } else if phase == Phase::Window || t >= live {
            if !self.live_sent && self.clock.is_none() {
                self.live_sent = true;
                cx.emit(StageEvent::WindowLive);
            }
            let mut fade = 1.;
            if let Some(at) = self.skipped_at
                && t - at < SKIP_FADE
            {
                fade = smooth((t - at) / SKIP_FADE) as f32;
            }
            div()
                .size_full()
                .child(self.room(t, area, scale))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .opacity(fade)
                        .child(self.window(rect, 1.)),
                )
                .into_any_element()
        } else if t >= self.sheet.window {
            let window = if self.motion() {
                self.generation(t, rect)
            } else {
                self.window(rect, self.reveal(t) as f32)
            };
            div()
                .size_full()
                .child(self.intro(t, area, scale))
                .child(window)
                .into_any_element()
        } else {
            self.intro(t, area, scale)
        };
        let title = self.sheet.title(phase);
        let skippable = t < live && !self.curtain.handing_off();
        let mut root = div()
            .id("stage")
            .debug_selector(|| "stage".into())
            .role(Role::Group)
            .accessibility_id("shell.stage")
            .aria_label("Welcome to Powermove")
            .relative()
            .size_full()
            .font_family(pm_design::TEXT_FONT)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(rgba((veil * 255.).round() as u32)),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(stage_alpha)
                    .child(picture),
            )
            .child(
                div()
                    .id("stage-scene-title")
                    .absolute()
                    .size_0()
                    .overflow_hidden()
                    .role(Role::Status)
                    .aria_live(gpui::accesskit::Live::Polite)
                    .aria_label(title),
            );
        if skippable {
            let m = &self.tokens.metrics;
            root = root.child(
                div()
                    .id("stage-skip")
                    .debug_selector(|| "stage-skip".into())
                    .absolute()
                    .right(px(m.sheet_inset * 1.5))
                    .bottom(px(m.sheet_inset * 1.5))
                    .opacity(stage_alpha)
                    .role(Role::Button)
                    .aria_label("Skip")
                    .cursor_pointer()
                    .text_size(px(self.tokens.typography.body))
                    .text_color(rgba((self.tokens.colors.secondary << 8) | 0x90))
                    .hover_style(|s| s.text_color(rgba((self.tokens.colors.text << 8) | 0xd0)))
                    .child("Skip")
                    .on_click(cx.listener(|stage, _, _, cx| stage.skip(cx))),
            );
        }
        root
    }
}

/// Opens the stage over the whole primary display: fullscreen, undecorated
/// and clear (the desktop shows through under the veil where the compositor
/// allows), focused so Esc skips.
pub fn open_stage(
    build: impl FnOnce(&mut Window, &mut Context<Stage>) -> Stage + 'static,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<Stage>> {
    let display = cx
        .primary_display()
        .ok_or_else(|| anyhow::anyhow!("no display for the stage"))?;
    let bounds = display.bounds();
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Fullscreen(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(display.id()),
            linux_window_background: LinuxWindowBackground::Transparent,
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some("powermove".into()),
            ..Default::default()
        },
        |window, cx| {
            let stage = cx.new(|cx| build(window, cx));
            stage.update(cx, |stage, cx| {
                window.focus(&stage.focus, cx);
                // A click on the room while the Welcome is in its own window
                // gives the keys back to that window.
                cx.observe_window_activation(window, |stage: &mut Stage, window, cx| {
                    if window.is_window_active()
                        && let Some(native) = stage.native
                    {
                        cx.defer(move |cx| {
                            let _ = native.update(cx, |_, window, _| window.activate());
                        });
                    }
                })
                .detach();
            });
            window.on_window_should_close(cx, |_, cx| {
                cx.quit();
                true
            });
            stage
        },
    )
}

/// The snapshot a card's buttons paint while the stage draws them.
pub fn snapshot_build(revision: u64) -> BuildSnapshot {
    BuildSnapshot {
        revision: Some(revision),
        ready: Some(0.),
        filter: None,
    }
}

/// `d`'s shadows at `k` of their strength.
fn faded_shadow<T: Styled>(mut d: T, k: f32) -> T {
    for s in d.style().box_shadow.iter_mut().flatten() {
        if let Some(c) = s.color.as_solid() {
            s.color = c.opacity(k).into();
        }
    }
    d
}
