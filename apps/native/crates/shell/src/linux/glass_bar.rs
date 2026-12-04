//! A floating pill of quiet actions over a panel (the timeline's change bar
//! and the card under an opened cut). Linux has no system glass: GPUI draws
//! the capsule on the floating surface with the menu elevation (nearly solid
//! when transparency is available, opaque under Reduce Transparency), a label
//! (and a quieter second line), and the toolbar's quiet buttons, the capsule's
//! rim a hairline as the glass edge. Text longer than its room fades out over
//! its last [`FADE`] points, as AppKit's masked label does.
use crate::{kit::Recipes as _, symbol::Weight};
use gpui::{prelude::*, *};
use pm_design::{Elevation, Text, Tokens};
use std::sync::Arc;

/// Room round the capsule inside the element, for its edge and shadow.
pub const MARGIN: f64 = 10.;
/// The toolbar pill's height.
const PILL: f64 = 36.;
/// The buttons' inset from the capsule's trailing end, and the label's lead.
const INSET: f64 = 4.;
const LEAD: f64 = 14.;
/// A symbol button's width: the toolbar's tool segment.
const SYMBOL_SEGMENT: f64 = 34.;
/// A cut line's fade out at its end; the narrowest a cut line stands is
/// three of these.
const FADE: f64 = 20.;
/// The floating fill's alpha over the panel when translucent: nearly solid,
/// since nothing blurs what shows through.
const GLASS_ALPHA: u32 = 0xf0;
/// A two-line card's text block inset, top and bottom.
const BLOCK_INSET: f64 = 7.;

/// One button: a symbol with its name, or a title.
pub enum Item<'a> {
    Symbol(&'a str, &'a str),
    Text(&'a str),
}

enum Button {
    Symbol(String, SharedString),
    Text(SharedString),
}

pub struct GlassBar {
    tokens: Tokens,
    text_system: Arc<WindowTextSystem>,
    font: Font,
    identifier: SharedString,
    /// Each button and its width.
    buttons: Vec<(Button, f64)>,
    text: (String, String, Option<u32>),
    /// The widest the text may stand before it is cut.
    room: f64,
    /// The text block's width as laid out.
    shown: f64,
    /// Whether the label and the second line are cut (and fade out).
    cut: (bool, bool),
    size: (f64, f64),
}
/// A button was pressed: its index.
impl EventEmitter<usize> for GlassBar {}

impl GlassBar {
    pub fn new(
        label: &str,
        items: &[Item<'_>],
        identifier: &str,
        t: &Tokens,
        window: &Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        let mut bar = Self {
            tokens: t.clone(),
            text_system: window.text_system().clone(),
            font: window.text_style().font(),
            identifier: identifier.to_owned().into(),
            buttons: vec![],
            text: Default::default(),
            room: f64::MAX,
            shown: 0.,
            cut: (false, false),
            size: (0., 0.),
        };
        let label_role = t.text(Text::Label);
        bar.buttons = items
            .iter()
            .map(|item| match *item {
                Item::Symbol(symbol, name) => (
                    Button::Symbol(symbol.to_owned(), name.to_owned().into()),
                    SYMBOL_SEGMENT,
                ),
                Item::Text(title) => (
                    Button::Text(title.to_owned().into()),
                    bar.measure(title, label_role.size, label_role.weight) + 2. * t.space.md as f64,
                ),
            })
            .collect();
        bar.set_label(label);
        bar
    }
    fn measure(&self, text: &str, size: f32, weight: f32) -> f64 {
        if text.is_empty() {
            return 0.;
        }
        let run = TextRun {
            len: text.len(),
            font: Font {
                family: pm_design::TEXT_FONT.into(),
                weight: FontWeight(weight),
                ..self.font.clone()
            },
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
            letter_spacing: None,
        };
        let line = self
            .text_system
            .shape_line(text.to_owned().into(), px(size), &[run]);
        f64::from(f32::from(line.width).ceil())
    }
    /// The label's text; the capsule fits it.
    pub fn set_label(&mut self, label: &str) {
        self.set_lines(label, "", None);
    }
    /// A label and a quieter line under it (in `color`, 0xRRGGBB, or the
    /// secondary label colour); the capsule fits them.
    pub fn set_lines(&mut self, label: &str, detail: &str, color: Option<u32>) {
        let text = (label.to_owned(), detail.to_owned(), color);
        if self.text == text && self.size.0 > 0. {
            return;
        }
        self.text = text;
        self.layout();
    }
    /// The widest the text may stand; longer text is cut at its end.
    pub fn set_text_room(&mut self, room: f64) {
        if (self.room - room).abs() > 0.5 {
            self.room = room;
            self.layout();
        }
    }
    fn line_heights(&self) -> (f64, f64) {
        let t = &self.tokens;
        let label = t.text(Text::Label);
        (
            f64::from((label.size * label.leading).round()),
            f64::from((t.typography.minimum * label.leading).round()),
        )
    }
    fn layout(&mut self) {
        let t = &self.tokens;
        let label = t.text(Text::Label);
        let (label_h, detail_h) = self.line_heights();
        let first = self.measure(&self.text.0, label.size, label.weight);
        let mut fitted = first;
        let mut second = 0.;
        let mut block = label_h;
        if !self.text.1.is_empty() {
            second = self.measure(&self.text.1, t.typography.minimum, label.weight);
            fitted = fitted.max(second);
            block += detail_h;
        }
        let room = fitted.min(self.room.max(FADE * 3.));
        self.cut = (cut(first, room), cut(second, room));
        let controls: f64 = self.buttons.iter().map(|(_, w)| w).sum();
        let control_h = f64::from(t.metrics.control);
        let height = PILL
            .max(control_h + 2. * INSET)
            .max(block + 2. * BLOCK_INSET);
        self.shown = room;
        self.size = (LEAD + room + LEAD / 2. + controls + INSET, height);
    }
    /// The element's size: the capsule and its margin all round.
    pub fn size(&self) -> (f32, f32) {
        (
            (self.size.0 + 2. * MARGIN) as f32,
            (self.size.1 + 2. * MARGIN) as f32,
        )
    }
    /// GPUI paints the bar with its host: nothing to re-stage.
    pub fn keep(&self) {}
    /// The capsule's height.
    pub fn height(&self) -> f32 {
        self.size.1 as f32
    }
}

impl Render for GlassBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.tokens.clone();
        let (c, m) = (&t.colors, &t.metrics);
        let (w, h) = self.size();
        let (label_h, detail_h) = self.line_heights();
        let (label, detail, color) = self.text.clone();
        // Floating glass without a blur: the floating fill a little
        // see-through (solid under Reduce Transparency).
        let alpha = if t.translucent() { GLASS_ALPHA } else { 0xff };
        let fill = rgba((c.floating << 8) | alpha);
        let line = |text: String, height: f64, cut: bool| {
            div()
                .relative()
                .h(px(height as f32))
                .w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(SharedString::from(text))
                .when(cut, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .h_full()
                            .w(px(FADE as f32))
                            .bg(fade_out(fill)),
                    )
                })
        };
        let (label_cut, detail_cut) = self.cut;
        let text = div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .justify_center()
            .w(px(self.shown as f32))
            .text_role(&t, Text::Label)
            .text_color(rgb(c.text))
            .child(line(label, label_h, label_cut))
            .when(!detail.is_empty(), |d| {
                d.child(
                    line(detail, detail_h, detail_cut)
                        .text_size(px(t.typography.minimum))
                        .text_color(rgb(color.unwrap_or(c.secondary))),
                )
            });
        let (ink, pressed) = (c.text, t.translucency.pressed);
        let buttons = self.buttons.iter().enumerate().map(|(index, (button, width))| {
            let name: SharedString = match button {
                Button::Symbol(_, name) | Button::Text(name) => name.clone(),
            };
            div()
                .id(SharedString::from(format!("{}.{index}", self.identifier)))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(*width as f32))
                .h(px(m.control))
                .rounded(px(m.control / 2.))
                .text_role(&t, Text::Label)
                .text_color(rgb(c.text))
                .role(Role::Button)
                .aria_label(name.clone())
                .hover(move |s| s.bg(crate::kit::ink(ink, pressed / 2.)))
                .active(move |s| s.bg(crate::kit::ink(ink, pressed)))
                .child(match button {
                    Button::Symbol(symbol, _) => crate::symbol::symbol(
                        symbol,
                        m.symbol_toolbar,
                        Weight::Medium,
                        c.text,
                        window,
                    ),
                    Button::Text(title) => title.clone().into_any_element(),
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(index);
                    cx.stop_propagation();
                }))
        });
        div()
            .id(self.identifier.clone())
            .w(px(w))
            .h(px(h))
            .p(px(MARGIN as f32))
            .child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .pl(px(LEAD as f32))
                    .pr(px(INSET as f32))
                    .gap(px((LEAD / 2.) as f32))
                    .bg(fill)
                    .rounded(px(self.size.1 as f32 / 2.))
                    .border_1()
                    .border_color(rgb(c.hairline))
                    .elevated(&t, Elevation::Menu)
                    .child(text)
                    .child(div().flex().flex_none().items_center().children(buttons)),
            )
    }
}

/// A line `width` points wide is cut in `room`.
fn cut(width: f64, room: f64) -> bool {
    width > room + 0.5
}
/// The fade over a cut line's end: clear to the capsule's fill, left to right.
fn fade_out(fill: Rgba) -> Background {
    let mut clear = fill;
    clear.alpha = 0.;
    linear_gradient(
        90.,
        linear_color_stop(clear, 0.),
        linear_color_stop(fill, 1.),
    )
}

#[cfg(test)]
mod tests {
    use super::{cut, fade_out};
    use gpui::{Background, linear_color_stop, linear_gradient, rgb, rgba};
    #[test]
    fn only_a_line_wider_than_its_room_is_cut() {
        assert!(!cut(0., 60.));
        assert!(!cut(60., 60.));
        assert!(!cut(60.4, 60.));
        assert!(cut(61., 60.));
    }
    #[test]
    fn a_cut_line_fades_into_the_capsule_fill() {
        let fill = rgba(0x202020ff);
        let fade = fade_out(fill);
        let expected = linear_gradient(
            90.,
            linear_color_stop(rgba(0x20202000), 0.),
            linear_color_stop(fill, 1.),
        );
        assert!(fade == expected);
        assert!(fade != Background::from(rgb(0x202020)));
    }
}
