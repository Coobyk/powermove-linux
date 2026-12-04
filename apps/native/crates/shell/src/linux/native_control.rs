//! Pure-GPUI Linux controls with the same component surface as the macOS native controls.
use gpui::{prelude::*, *};
use serde_json::{Value, json};
use std::rc::Rc;

#[derive(Clone, Copy)]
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
        }
    }
    pub fn focus(&self) {}
    pub fn set_tab_index(&mut self, _index: isize) {}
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
    pub fn focus_on_paint(&self) {}
    pub fn set_height(&mut self, height: f32) {
        self.height = height
    }
    pub fn borderless(&mut self) {}
    pub fn describe(&self, _label: &str) {}
    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy
    }
    pub fn placeholder(&self, text: &str) {
        let _ = text;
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
        false
    }
    pub fn keep(&self, _window: &Window) {}
    pub fn key(&self, key: &str) -> bool {
        matches!(key, "left" | "right" | "space" | "enter")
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
        } else {
            self.title.clone()
        }
    }
}
impl Render for NativeControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = !self.disabled;
        let base = if self.stretch || self.fill {
            div().w_full()
        } else {
            div().w(px(self.width))
        };
        base.id("linux-control")
            .track_focus(&self.focus)
            .h(px(self.height))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .bg(crate::kit::ink(
                crate::scale().colors.text,
                if enabled { 0.10 } else { 0.05 },
            ))
            .opacity(if enabled { 1. } else { 0.45 })
            .text_color(rgb(crate::scale().colors.text))
            .text_size(px(crate::scale().typography.body))
            .child(self.text())
            .on_click(cx.listener(|this, _, _, cx| {
                if matches!(this.kind, Kind::Checkbox | Kind::Radio | Kind::Switch) {
                    let on = !this.value.as_bool().unwrap_or(false);
                    this.value = json!(on);
                    cx.emit(json!(on));
                    cx.notify()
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
