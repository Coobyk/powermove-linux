//! Pure-GPUI Linux text field fallback: state-compatible editing surface without an OS text slot.
use gpui::{prelude::*, *};
use std::rc::Rc;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    Primary,
    Multiline,
    DenseText,
    DenseNumber,
    Form,
    FormNumber,
    Canvas,
    Composer,
}
#[derive(Clone, Debug, PartialEq)]
pub enum TextEvent {
    Changed(String),
    Committed(String),
    Cancelled,
    Selection { start: usize, end: usize },
    Key(&'static str),
    Blurred,
    Submitted(String),
}
pub struct TextField {
    build: Option<crate::native_control::BuildSnapshot>,
    kind: TextKind,
    value: String,
    placeholder: SharedString,
    unit: Option<SharedString>,
    tokens: pm_design::Tokens,
    submitted: Option<String>,
    composer_epoch: Option<u64>,
    host_value: u64,
    fill: bool,
    bare: bool,
    inline_name: bool,
    code: Option<String>,
    ink: Option<u32>,
    editing: bool,
    focus: FocusHandle,
    paste: Option<Rc<dyn Fn() -> bool>>,
    escape_cancels: bool,
    stepper: bool,
}
impl EventEmitter<TextEvent> for TextField {}
pub fn available(_window: &Window) -> bool {
    true
}
impl TextField {
    pub fn new(
        kind: TextKind,
        label: &str,
        value: &str,
        tokens: pm_design::Tokens,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            build: None,
            kind,
            value: value.into(),
            placeholder: label.into(),
            unit: None,
            tokens,
            submitted: None,
            composer_epoch: None,
            host_value: 0,
            fill: false,
            bare: false,
            inline_name: false,
            code: None,
            ink: None,
            editing: false,
            focus: cx.focus_handle(),
            paste: None,
            escape_cancels: false,
            stepper: false,
        }
    }
    pub fn code_editor(&mut self, family: &str) {
        self.code = Some(family.into())
    }
    pub fn set_code(&mut self, family: &str) {
        self.code_editor(family)
    }
    pub fn set_ink(&mut self, ink: Option<u32>) {
        self.ink = ink
    }
    pub fn set_fill(&mut self, fill: bool) {
        self.fill = fill
    }
    pub fn set_escape_cancels(&mut self, cancels: bool) {
        self.escape_cancels = cancels
    }
    pub fn set_bare(&mut self, bare: bool) {
        self.bare = bare
    }
    pub fn set_inline_name(&mut self, inline: bool) {
        self.inline_name = inline
    }
    pub fn set_unit(&mut self, unit: Option<SharedString>) {
        self.unit = unit
    }
    pub fn set_stepper(&mut self, on: bool) {
        self.stepper = on
    }
    pub fn snapshot_pending(&self) -> bool {
        false
    }
    pub fn set_build_snapshot(
        &mut self,
        build: Option<crate::native_control::BuildSnapshot>,
    ) -> bool {
        if self.build == build {
            return false;
        }
        self.build = build;
        true
    }
    pub fn set_paste_handler(&mut self, handler: Rc<dyn Fn() -> bool>) {
        self.paste = Some(handler)
    }
    pub fn set_placeholder(&mut self, text: &str) {
        self.placeholder = text.into()
    }
    pub fn keep(&self, _window: &Window) {}
    pub fn accessibility_item(&self) -> Option<()> {
        None
    }
    pub fn set_label(&self, _label: &str) {}
    pub fn set_host_navigation(&self, _enabled: bool) {}
    pub fn value(&self) -> &str {
        &self.value
    }
    pub fn is_editing(&self) -> bool {
        self.editing
    }
    pub fn editing_text(&self) -> String {
        self.value.clone()
    }
    pub fn replace_text(&mut self, value: &str, cx: &mut Context<Self>) {
        self.value = value.into();
        cx.emit(TextEvent::Changed(value.into()));
        cx.notify()
    }
    pub fn has_keyboard(&self) -> bool {
        self.editing
    }
    pub fn begin_editing(&mut self, cx: &mut Context<Self>) {
        self.editing = true;
        cx.notify()
    }
    pub fn blur(&mut self, cx: &mut Context<Self>) {
        if self.editing {
            self.editing = false;
            cx.emit(TextEvent::Committed(self.value.clone()));
            cx.notify()
        }
    }
    pub fn begin_editing_selecting_all(&mut self, cx: &mut Context<Self>) {
        self.begin_editing(cx)
    }
    pub fn begin_editing_selecting_to(&mut self, _end: usize, cx: &mut Context<Self>) {
        self.begin_editing(cx)
    }
    pub fn set_tokens(&mut self, tokens: pm_design::Tokens) {
        self.tokens = tokens
    }
    pub fn set_value_from_host(&mut self, value: &str, revision: u64, cx: &mut Context<Self>) {
        if revision >= self.host_value {
            self.host_value = revision;
            self.set_value(value, cx)
        }
    }
    pub fn composer_height_capped(&self, _window: &mut Window, max_lines: f32) -> f32 {
        self.composer_lines().min(max_lines as usize) as f32 * self.tokens.typography.body * 1.3
            + 14.
    }
    pub fn composer_height(&self, window: &mut Window) -> f32 {
        self.composer_height_capped(window, 6.)
    }
    fn composer_lines(&self) -> usize {
        self.value.lines().count().max(1)
    }
    pub fn composer_submission(&mut self) -> Option<String> {
        self.submitted.take()
    }
    pub fn composer_epoch(&self) -> Option<u64> {
        self.composer_epoch
    }
    pub fn set_composer_value(
        &mut self,
        value: &str,
        epoch: u64,
        sending: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.composer_epoch = Some(epoch);
        if let Some(text) = sending {
            self.submitted = Some(text.to_owned());
        }
        self.set_value(value, cx)
    }
    pub fn set_value(&mut self, value: &str, cx: &mut Context<Self>) {
        if value.is_empty() && self.submitted.take().is_some() {
            self.value.clear()
        } else {
            self.value = value.into()
        }
        cx.notify()
    }
}
impl Render for TextField {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.tokens;
        let text = if self.value.is_empty() {
            self.placeholder.clone()
        } else {
            self.value.clone().into()
        };
        let mut d = div()
            .id("linux-text")
            .track_focus(&self.focus)
            .w_full()
            .flex()
            .items_center()
            .px(px(if self.bare { 0. } else { t.metrics.gap }))
            .text_color(rgb(if self.value.is_empty() {
                t.colors.muted
            } else {
                self.ink.unwrap_or(t.colors.text)
            }))
            .text_size(px(t.typography.body))
            .font_family(pm_design::TEXT_FONT)
            .child(text);
        if self.fill {
            d = d.h_full()
        } else {
            d = d.h(px(if self.kind == TextKind::Composer {
                self.composer_lines() as f32 * t.typography.body * 1.3 + 14.
            } else {
                t.metrics.field
            }))
        }
        if !self.bare {
            d = d
                .rounded(px(t.metrics.control_radius))
                .bg(crate::kit::ink(t.colors.text, t.translucency.hover))
        }
        if let Some(unit) = self.unit.clone() {
            d = d.child(div().text_color(rgb(t.colors.muted)).child(unit))
        }
        d.on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.begin_editing(cx)),
        )
    }
}
