//! Pure-GPUI Linux controls with the same component surface as the macOS native controls.
use gpui::accesskit::{Action, Orientation, Role, Toggled};
use gpui::{prelude::*, *};
use serde_json::{Value, json};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Popup,
    PopupTrigger,
    Checkbox,
    Radio,
    Switch,
    Push,
    Segmented,
    Slider,
    Search,
    Text,
    Well,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub log: bool,
}
impl Range {
    pub fn of(options: &[Value]) -> Self {
        let o = options.first().cloned().unwrap_or(Value::Null);
        let n = |k: &str, d: f64| o[k].as_f64().filter(|v| v.is_finite()).unwrap_or(d);
        let (min, max) = (n("min", 0.), n("max", 1.));
        Self {
            min,
            max: max.max(min),
            step: n("step", 0.).max(0.),
            log: o["log"] == true && min > 0. && max > min,
        }
    }
    fn position(self, value: f64) -> f64 {
        let v = value.clamp(self.min, self.max);
        if self.log { v.ln() } else { v }
    }
    fn value(self, position: f64) -> f64 {
        let v = if self.log { position.exp() } else { position };
        let v = if self.step > 0. {
            (v / self.step).round() * self.step
        } else {
            let digits = 2 - v.abs().max(1e-9).log10().floor() as i32;
            let scale = 10f64.powi(digits.max(0));
            (v * scale).round() / scale
        };
        v.clamp(self.min, self.max)
    }
    /// One arrow-key step: the declared step, else 1/20 of the track (as
    /// the macOS slider).
    pub(crate) fn nudge(self, value: f64, up: bool) -> f64 {
        let sign = if up { 1. } else { -1. };
        if self.log {
            let span = (self.max.ln() - self.min.ln()) / 20.;
            return self
                .value((self.position(value) + sign * span).clamp(self.min.ln(), self.max.ln()));
        }
        let step = if self.step > 0. {
            self.step
        } else {
            (self.max - self.min) / 20.
        };
        self.value((value + sign * step).clamp(self.min, self.max))
    }
}

/// The role assistive technology hears for a control (macOS: the AppKit
/// control's own role).
pub(crate) fn role(kind: Kind) -> Role {
    match kind {
        Kind::Popup => Role::ComboBox,
        Kind::PopupTrigger => Role::Button,
        Kind::Checkbox => Role::CheckBox,
        Kind::Radio => Role::RadioButton,
        Kind::Switch => Role::Switch,
        Kind::Push => Role::Button,
        Kind::Segmented => Role::RadioGroup,
        Kind::Slider => Role::Slider,
        Kind::Search => Role::SearchInput,
        Kind::Text => Role::TextInput,
        Kind::Well => Role::ColorWell,
    }
}

fn row_value(option: &Value) -> &Value {
    option.get("v").unwrap_or(option)
}
fn row_title(option: &Value) -> &str {
    option
        .get("label")
        .and_then(Value::as_str)
        .or_else(|| option.as_str())
        .unwrap_or("")
}
fn row_enabled(option: &Value) -> bool {
    option.get("disabled") != Some(&Value::Bool(true))
}

/// What one key press does to a control: the value it now sends, if any.
/// `None` when the key is not the control's.
pub(crate) fn key_value(kind: Kind, value: &Value, options: &[Value], key: &str) -> Option<Value> {
    let forward = matches!(key, "right" | "down");
    match (kind, key) {
        (Kind::Checkbox | Kind::Radio | Kind::Switch, "space") => {
            Some(json!(!value.as_bool().unwrap_or(false)))
        }
        (Kind::Push | Kind::PopupTrigger, "space" | "enter") => Some(Value::Null),
        (Kind::Segmented, "left" | "right") => {
            let current = value.as_i64().unwrap_or(-1);
            let enabled = |i: &i64| options.get(*i as usize).is_some_and(row_enabled);
            let count = options.len() as i64;
            let next = if forward {
                (current + 1..count).find(enabled)
            } else {
                (0..current.clamp(0, count)).rev().find(enabled)
            };
            Some(next.map_or(Value::Null, |i| json!(i)))
        }
        (Kind::Slider, "left" | "right" | "up" | "down") => {
            let range = Range::of(options);
            let now = value.as_f64().unwrap_or(range.min);
            Some(json!(range.nudge(now, matches!(key, "right" | "up"))))
        }
        (Kind::Popup, "up" | "down") => {
            let current = options.iter().position(|o| row_value(o) == value);
            let rows = options.iter().enumerate().filter(|(_, o)| row_enabled(o));
            let next = if forward {
                rows.clone().find(|(i, _)| current.is_none_or(|c| *i > c))
            } else {
                rows.clone().filter(|(i, _)| current.is_none_or(|c| *i < c)).last()
            };
            Some(next.map_or(Value::Null, |(_, o)| row_value(o).clone()))
        }
        _ => None,
    }
}
#[derive(Clone, Copy, PartialEq)]
pub struct BuildSnapshot {
    pub revision: Option<u64>,
    pub ready: Option<f32>,
    pub filter: Option<Filter>,
}
pub(crate) fn reveal_paint(build: Option<BuildSnapshot>) -> (Vec<Filter>, f32) {
    (
        build
            .and_then(|b| b.filter)
            .filter(|f| !f.is_identity())
            .into_iter()
            .collect(),
        if build.is_some_and(|b| b.revision.is_none() && b.ready.is_none()) {
            0.
        } else {
            1.
        },
    )
}
#[derive(Default)]
pub(crate) struct BuildPixels;
pub struct ControlSpec<'a> {
    pub kind: Kind,
    pub label: &'a str,
    pub identifier: &'a str,
    pub value: &'a Value,
    pub options: Vec<Value>,
    pub disabled: bool,
    pub default: bool,
    pub destructive: bool,
    pub inline: bool,
    pub quiet: bool,
    pub pull: bool,
    pub tint: Option<u32>,
    pub symbol: Option<&'a str>,
    pub glass: bool,
    pub well: bool,
}
pub struct FormControl;
impl FormControl {
    pub fn new(
        _spec: &ControlSpec<'_>,
        _tokens: &pm_design::Tokens,
        _sender: async_channel::Sender<Value>,
    ) -> Self {
        Self
    }
    pub fn view(&self) -> Option<()> {
        None
    }
    pub fn update(&self, _value: &Value, _options: &[Value], _disabled: bool) {}
    pub fn set_title(&self, _title: &str) {}
    pub fn set_placeholder(&self, _text: &str) {}
}
pub struct NativeControl {
    kind: Kind,
    title: String,
    placeholder: String,
    value: Value,
    options: Vec<Value>,
    disabled: bool,
    width: f32,
    height: f32,
    pub fill: bool,
    stretch: bool,
    build: Option<BuildSnapshot>,
    focus: FocusHandle,
    busy: bool,
    menu_open: bool,
    pub alpha: f32,
    /// The name assistive technology speaks, when it is not the title.
    description: Option<String>,
    identifier: String,
    tab_index: Option<isize>,
    focus_pending: Cell<bool>,
    focused: Cell<bool>,
    /// The look the control was made with (scheme, Increase Contrast).
    tokens: pm_design::Tokens,
}
impl EventEmitter<Value> for NativeControl {}
impl NativeControl {
    pub fn new(
        spec: ControlSpec<'_>,
        t: &pm_design::Tokens,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let width = if matches!(spec.kind, Kind::Search | Kind::Text | Kind::Slider) {
            t.metrics.value_column
        } else {
            t.metrics.control.max(44.)
        };
        let height = if spec.well {
            t.metrics.field
        } else {
            t.metrics.control
        };
        Self {
            kind: spec.kind,
            title: spec.label.into(),
            placeholder: spec.label.into(),
            value: spec.value.clone(),
            options: spec.options,
            disabled: spec.disabled,
            width,
            height,
            fill: matches!(spec.kind, Kind::Search | Kind::Text),
            stretch: spec.well && matches!(spec.kind, Kind::Popup | Kind::PopupTrigger),
            build: None,
            focus: cx.focus_handle(),
            busy: false,
            menu_open: false,
            alpha: 1.,
            description: None,
            identifier: spec.identifier.into(),
            tab_index: None,
            focus_pending: Cell::new(false),
            focused: Cell::new(false),
            tokens: t.clone(),
        }
    }
    /// Takes keyboard focus on the next paint (no window is at hand here).
    pub fn focus(&self) {
        self.focus_pending.set(true)
    }
    /// The control's place in Tab order; a negative index takes it out.
    pub fn set_tab_index(&mut self, index: isize) {
        self.tab_index = Some(index)
    }
    pub fn header_search(
        label: &str,
        id: &str,
        value: &str,
        t: &pm_design::Tokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(
            ControlSpec {
                kind: Kind::Search,
                label,
                identifier: id,
                value: &Value::String(value.into()),
                options: vec![],
                disabled: false,
                default: false,
                destructive: false,
                inline: false,
                quiet: false,
                pull: false,
                tint: None,
                symbol: None,
                glass: false,
                well: false,
            },
            t,
            window,
            cx,
        )
    }
    pub fn header_search_with_shortcut(
        label: &str,
        id: &str,
        value: &str,
        _shortcut: &str,
        t: &pm_design::Tokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::header_search(label, id, value, t, window, cx)
    }
    pub fn use_header_well(&mut self) {}
    pub fn host_text(&mut self, text: &str, _revision: u64) {
        self.value = Value::String(text.into())
    }
    pub fn clear_search(&self) {}
    pub fn focus_on_paint(&self) {
        self.focus()
    }
    pub fn set_height(&mut self, height: f32) {
        self.height = height
    }
    pub fn borderless(&mut self) {}
    pub fn describe(&mut self, label: &str) {
        self.description = Some(label.into())
    }
    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy
    }
    pub fn placeholder(&mut self, text: &str) {
        self.placeholder = text.into()
    }
    pub fn is_popup(&self) -> bool {
        matches!(self.kind, Kind::Popup | Kind::PopupTrigger)
    }
    pub fn is_search(&self) -> bool {
        matches!(self.kind, Kind::Search)
    }
    pub fn prominent(&mut self, width: f32) {
        self.width = width
    }
    pub fn small(&mut self) {
        self.height = self.height.min(24.)
    }
    pub fn wide(&mut self, width: f32) {
        self.width = width
    }
    pub fn extra_large(&mut self) {
        self.height = self.height.max(36.)
    }
    pub fn stretches(&self) -> bool {
        self.stretch
    }
    pub fn stretch(&mut self) {
        self.stretch = true
    }
    pub fn focused(&self) -> bool {
        self.focused.get()
    }
    pub fn keep(&self, _window: &Window) {}
    pub fn key(&self, key: &str) -> bool {
        !self.disabled && key_value(self.kind, &self.value, &self.options, key).is_some()
    }
    /// Applies a key press as the control's own action would.
    fn press(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.disabled {
            return false;
        }
        let Some(next) = key_value(self.kind, &self.value, &self.options, key) else {
            return false;
        };
        let sends = match self.kind {
            Kind::Push | Kind::PopupTrigger => true,
            _ => !next.is_null() && next != self.value,
        };
        if sends {
            if !matches!(self.kind, Kind::Push | Kind::PopupTrigger) {
                self.value = next.clone();
            }
            cx.emit(next);
            cx.notify()
        }
        true
    }
    /// The accessible name: a description, else the title, else the placeholder.
    pub fn accessible_label(&self) -> String {
        [self.description.as_deref(), Some(self.title.as_str()), Some(self.placeholder.as_str())]
            .into_iter()
            .flatten()
            .find(|label| !label.is_empty())
            .unwrap_or_default()
            .to_owned()
    }
    fn selected_title(&self) -> Option<&str> {
        self.options
            .iter()
            .find(|o| row_value(o) == &self.value)
            .map(row_title)
    }
    pub fn retitle(&mut self, title: &str, cx: &mut Context<Self>) {
        self.title = title.into();
        cx.notify()
    }
    pub fn popup_width(&mut self, width: Option<f32>, minimum: Option<f32>) {
        if let Some(w) = width.or(minimum) {
            self.width = w
        }
    }
    pub fn menu_open(&mut self, open: bool) {
        self.menu_open = open
    }
    pub fn display(&mut self, title: Option<&str>) {
        if let Some(t) = title {
            self.title = t.into()
        }
    }
    pub fn set_leading_image<T>(&mut self, _image: &T) {}
    pub fn fill_rows(&mut self, _source: Option<RowSource>) {}
    pub fn update(
        &mut self,
        value: &Value,
        options: &[Value],
        disabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.value = value.clone();
        self.options = options.into();
        self.disabled = disabled;
        cx.notify()
    }
    pub fn set_build_snapshot(&mut self, build: Option<BuildSnapshot>) -> bool {
        if self.build == build {
            return false;
        }
        self.build = build;
        true
    }
    pub fn snapshot_pending(&self) -> bool {
        false
    }
    pub fn width(&self) -> f32 {
        self.width
    }
    pub fn height(&self) -> f32 {
        self.height
    }
    fn text(&self) -> String {
        if let Some(s) = self
            .value
            .as_str()
            .filter(|_| matches!(self.kind, Kind::Search | Kind::Text))
        {
            s.into()
        } else if let Some(title) = self
            .selected_title()
            .filter(|t| matches!(self.kind, Kind::Popup) && !t.is_empty())
        {
            title.into()
        } else {
            self.title.clone()
        }
    }
}
impl Render for NativeControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = !self.disabled;
        if self.focus_pending.take() {
            window.focus(&self.focus, cx);
        }
        self.focused.set(self.focus.is_focused(window));
        let base = if self.stretch || self.fill {
            div().w_full()
        } else {
            div().w(px(self.width))
        };
        let mut base = base
            .id("linux-control")
            .role(role(self.kind))
            .aria_label(self.accessible_label())
            .aria_disabled(self.disabled);
        if !self.identifier.is_empty() {
            let selector = self.identifier.clone();
            base = base
                .accessibility_id(self.identifier.clone())
                .debug_selector(move || selector);
        }
        match self.kind {
            Kind::Checkbox | Kind::Radio | Kind::Switch => {
                base = base.aria_toggled(if self.value.as_bool() == Some(true) {
                    Toggled::True
                } else {
                    Toggled::False
                })
            }
            Kind::Slider => {
                let range = Range::of(&self.options);
                base = base
                    .aria_orientation(Orientation::Horizontal)
                    .aria_min_numeric_value(range.min)
                    .aria_max_numeric_value(range.max)
                    .aria_numeric_value(self.value.as_f64().unwrap_or(range.min));
                if range.step > 0. {
                    base = base.aria_numeric_value_step(range.step)
                }
            }
            Kind::Popup => {
                base = base.aria_expanded(self.menu_open);
                if let Some(title) = self.selected_title() {
                    base = base.aria_value(title.to_owned())
                }
            }
            Kind::Segmented => {
                if let Some(title) = self
                    .value
                    .as_u64()
                    .and_then(|i| self.options.get(i as usize))
                    .map(row_title)
                {
                    base = base.aria_value(title.to_owned())
                }
            }
            Kind::Search | Kind::Text => {
                let text = self.value.as_str().unwrap_or_default().to_owned();
                let end = text.chars().count();
                base = base
                    .aria_placeholder(self.placeholder.clone())
                    .aria_value(text.clone())
                    .a11y_synthetic_children(move |builder| {
                        crate::text::publish_text_runs(builder, &text, (end, end));
                    })
            }
            Kind::Push | Kind::PopupTrigger | Kind::Well => {}
        }
        let focus = match self.tab_index {
            Some(index) => self.focus.clone().tab_stop(index >= 0).tab_index(index.max(0)),
            None => self.focus.clone().tab_stop(enabled),
        };
        let c = &self.tokens.colors;
        let (accent, edge) = (c.accent, c.separator);
        // Increase Contrast outlines every control (3:1 separators), as the
        // AppKit controls do; focus is always outlined in the accent.
        let outline = self.tokens.accessibility.increase_contrast;
        base.track_focus(&focus)
            .when(outline, |d| d.border_1().border_color(rgb(edge)))
            .when(self.focused.get(), |d| d.border_1().border_color(rgb(accent)))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                let m = e.keystroke.modifiers;
                if !(m.control || m.alt || m.platform)
                    && this.press(e.keystroke.key.as_str(), cx)
                {
                    cx.stop_propagation()
                }
            }))
            .on_a11y_action(Action::Increment, {
                let entity = cx.entity();
                move |_, _, cx| entity.update(cx, |this, cx| { this.press("up", cx); })
            })
            .on_a11y_action(Action::Decrement, {
                let entity = cx.entity();
                move |_, _, cx| entity.update(cx, |this, cx| { this.press("down", cx); })
            })
            .h(px(self.height))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .bg(crate::kit::ink(
                self.tokens.colors.text,
                if enabled { 0.10 } else { 0.05 },
            ))
            .opacity(if enabled { 1. } else { 0.45 })
            .text_color(rgb(self.tokens.colors.text))
            .text_size(px(self.tokens.typography.body))
            .child(self.text())
            .on_click(cx.listener(|this, _, _, cx| {
                if this.disabled {
                    return;
                }
                // The click is the control's, as a native control's is: the
                // card or row it sits on does not also take it.
                cx.stop_propagation();
                match this.kind {
                    Kind::Checkbox | Kind::Radio | Kind::Switch => {
                        this.press("space", cx);
                    }
                    Kind::Push | Kind::PopupTrigger => cx.emit(Value::Null),
                    _ => {}
                }
            }))
    }
}
pub fn occlude_native_overlay(_bounds: Bounds<Pixels>, _window: &Window) {}
pub fn native_occlusion_backdrop() -> AnyElement {
    div().into_any_element()
}
pub type RowSource = Rc<dyn Fn() -> Vec<Value>>;
pub struct PopupRows {
    options: Vec<Value>,
    value: Value,
}
impl PopupRows {
    pub fn new(options: &[Value]) -> Self {
        Self {
            options: options.into(),
            value: Value::Null,
        }
    }
    pub fn update(&self, _options: &[Value], _value: &Value) {}
    pub fn fill_rows(&self, _source: Option<RowSource>) {}
    pub fn menu_will_show(&self) {}
    pub fn act(&self) {}
}

/// Linux panels render into GPUI directly; AppKit bitmap composition is unavailable.
pub fn snapshot_image_on_ground<I>(
    _image: &I,
    _ground: u32,
) -> Option<std::sync::Arc<RenderImage>> {
    None
}

#[cfg(test)]
mod tests {
    use super::{Kind, Range, Role, key_value, role};
    use serde_json::{Value, json};

    #[test]
    fn roles_follow_the_kind_of_control() {
        assert_eq!(role(Kind::Checkbox), Role::CheckBox);
        assert_eq!(role(Kind::Switch), Role::Switch);
        assert_eq!(role(Kind::Slider), Role::Slider);
        assert_eq!(role(Kind::Popup), Role::ComboBox);
        assert_eq!(role(Kind::Search), Role::SearchInput);
        assert_eq!(role(Kind::Segmented), Role::RadioGroup);
    }

    #[test]
    fn space_toggles_and_buttons_press() {
        assert_eq!(key_value(Kind::Switch, &json!(false), &[], "space"), Some(json!(true)));
        assert_eq!(key_value(Kind::Checkbox, &json!(true), &[], "space"), Some(json!(false)));
        assert_eq!(key_value(Kind::Push, &Value::Null, &[], "enter"), Some(Value::Null));
        assert_eq!(key_value(Kind::Checkbox, &json!(true), &[], "enter"), None);
        assert_eq!(key_value(Kind::Text, &json!("a"), &[], "space"), None);
    }

    #[test]
    fn arrows_step_sliders_like_macos() {
        let options = [json!({"min": 0, "max": 10, "step": 0.5})];
        assert_eq!(key_value(Kind::Slider, &json!(2.0), &options, "right"), Some(json!(2.5)));
        assert_eq!(key_value(Kind::Slider, &json!(0.0), &options, "left"), Some(json!(0.0)));
        let unstepped = [json!({"min": 0, "max": 100})];
        assert_eq!(key_value(Kind::Slider, &json!(50.0), &unstepped, "up"), Some(json!(55.0)));
        let log = Range::of(&[json!({"min": 1, "max": 1000, "log": true})]);
        assert!(log.nudge(10., true) > 10. && log.nudge(1., false) == 1.);
    }

    #[test]
    fn arrows_skip_disabled_segments_and_rows() {
        let segments = [json!({"label": "A"}), json!({"label": "B", "disabled": true}), json!({"label": "C"})];
        assert_eq!(key_value(Kind::Segmented, &json!(0), &segments, "right"), Some(json!(2)));
        assert_eq!(key_value(Kind::Segmented, &json!(2), &segments, "left"), Some(json!(0)));
        assert_eq!(key_value(Kind::Segmented, &json!(2), &segments, "right"), Some(Value::Null));
        let rows = [json!({"v": "a", "label": "A"}), json!({"v": "b", "disabled": true}), json!({"v": "c"})];
        assert_eq!(key_value(Kind::Popup, &json!("a"), &rows, "down"), Some(json!("c")));
        assert_eq!(key_value(Kind::Popup, &json!("c"), &rows, "up"), Some(json!("a")));
        assert_eq!(key_value(Kind::Popup, &Value::Null, &rows, "down"), Some(json!("a")));
    }
}
