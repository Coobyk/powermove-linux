//! Linux sheet presenter. `OpenSheet::present` has no `App`, so requests go
//! through a main-thread channel that `install` drains into GPUI dialog
//! windows. Each window edits the sheet's shared values in place and sends
//! the same control ids an AppKit sheet's target sends.
use crate::surfaces::sheet_layout::{
    SheetLayout,
    native::{Row, Sheet},
};
use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, Pixels,
    Point, Role, SharedString, Subscription, TitlebarOptions, Toggled, Window, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, canvas, div, hsla, linear_color_stop,
    linear_gradient, point, px, rgb, size,
};
use pm_design::Tokens;
use pm_shell::text::{TextEvent, TextField, TextKind};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

enum Msg {
    Present {
        key: u64,
        sheet: Sheet,
        first: Option<String>,
        tx: async_channel::Sender<String>,
    },
    Refresh,
    Close(u64),
}

/// The presentation channel is process-wide: sheets can be answered or
/// closed from worker threads (alerts wait there), while `install` drains it
/// on the UI thread.
static CHANNEL: OnceLock<(async_channel::Sender<Msg>, async_channel::Receiver<Msg>)> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);
/// The editor window each sheet still asking belongs to, from the moment it
/// is asked for until it is closed: what holds a quit (`lifecycle`).
static OWNERS: std::sync::Mutex<BTreeMap<u64, String>> = std::sync::Mutex::new(BTreeMap::new());

thread_local! {
    /// Open sheets with the window each is a sheet of.
    static WINDOWS: RefCell<BTreeMap<u64, Open>> = RefCell::default();
    static REFRESH_QUEUED: Cell<bool> = const { Cell::new(false) };
}

fn channel() -> &'static (async_channel::Sender<Msg>, async_channel::Receiver<Msg>) {
    CHANNEL.get_or_init(async_channel::unbounded)
}

/// An open sheet: its window, the window it is a sheet of, and the hold on
/// that owner's keyboard.
struct Open {
    sheet: WindowHandle<SheetView>,
    owner: Option<AnyWindowHandle>,
    tx: async_channel::Sender<String>,
    _keys: Option<Subscription>,
}

fn send(msg: Msg) {
    let _ = channel().0.try_send(msg);
}

pub(super) fn present(sheet: Sheet, first: Option<&str>, tx: async_channel::Sender<String>, owner: &str) -> u64 {
    let key = NEXT.fetch_add(1, Ordering::Relaxed);
    OWNERS.lock().unwrap().insert(key, owner.to_owned());
    send(Msg::Present {
        key,
        sheet,
        first: first.map(str::to_owned),
        tx,
    });
    key
}

pub(super) fn close(key: u64) {
    OWNERS.lock().unwrap().remove(&key);
    send(Msg::Close(key));
}

/// The sheet a quit waits on, the one asked for last, and the id of the
/// editor window it belongs to.
pub fn open_sheet() -> Option<(u64, String)> {
    OWNERS.lock().unwrap().last_key_value().map(|(key, owner)| (*key, owner.clone()))
}

/// Brings sheet `key`'s window forward, over its editor.
pub fn raise(key: u64, cx: &mut App) {
    if let Some(handle) = WINDOWS.with(|w| w.borrow().get(&key).map(|open| open.sheet)) {
        let _ = handle.update(cx, |_, window, _| window.activate());
    }
}

/// Re-reads every open sheet's shared values (a controller wrote one).
pub fn refresh() {
    if !REFRESH_QUEUED.with(|queued| queued.replace(true)) {
        send(Msg::Refresh);
    }
}

/// Starts presenting sheets; requests made earlier are presented now.
pub fn install(cx: &mut App) {
    let rx = channel().1.clone();
    cx.spawn(async move |cx| {
        while let Ok(msg) = rx.recv().await {
            cx.update(|cx| handle(msg, cx));
        }
    })
    .detach();
    // A sheet goes with its owner: closing the owner cancels its sheets, and
    // a sheet closed from its title bar is forgotten.
    cx.on_window_closed(|cx, _| {
        let live = cx.windows();
        let orphans: Vec<_> = WINDOWS.with(|w| {
            let mut windows = w.borrow_mut();
            windows.retain(|_, open| {
                let keep = live.contains(&open.sheet.into());
                if !keep {
                    // Closing a sheet's own window dismisses it, exactly as
                    // closing an AppKit sheet answers cancellation.
                    let _ = open.tx.try_send("cancel".into());
                }
                keep
            });
            windows
                .iter()
                .filter(|(_, open)| open.owner.is_some_and(|o| !live.contains(&o)))
                .map(|(key, open)| (*key, open.sheet))
                .collect()
        });
        for (key, sheet) in orphans {
            OWNERS.lock().unwrap().remove(&key);
            WINDOWS.with(|w| w.borrow_mut().remove(&key));
            let _ = sheet.update(cx, |view, window, _| {
                view.send("cancel");
                window.remove_window();
            });
        }
    })
    .detach();
}

fn handle(msg: Msg, cx: &mut App) {
    match msg {
        Msg::Present {
            key,
            sheet,
            first,
            tx,
        } => open(key, sheet, first, tx, cx),
        Msg::Refresh => {
            REFRESH_QUEUED.with(|queued| queued.set(false));
            let handles: Vec<_> = WINDOWS.with(|w| w.borrow().values().map(|open| open.sheet).collect());
            for handle in handles {
                let _ = handle.update(cx, |view, _, cx| view.sync(cx));
            }
        }
        Msg::Close(key) => {
            if let Some(open) = WINDOWS.with(|w| w.borrow_mut().remove(&key)) {
                let _ = open.sheet.update(cx, |_, window, _| window.remove_window());
            }
        }
    }
}

/// One place the keyboard can be in a sheet, in Tab order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    Field(String),
    Swatch(String),
    Toggle(String),
    Radio(String),
    Popup(String),
    Button(String),
}
impl Stop {
    fn id(&self) -> &str {
        match self {
            Stop::Field(id) | Stop::Swatch(id) | Stop::Toggle(id) | Stop::Radio(id) | Stop::Popup(id) | Stop::Button(id) => id,
        }
    }
    /// The focus-handle key: a swatch and its hex field share an id.
    fn key(&self) -> String {
        let kind = match self {
            Stop::Field(_) => "field",
            Stop::Swatch(_) => "swatch",
            Stop::Toggle(_) => "toggle",
            Stop::Radio(_) => "radio",
            Stop::Popup(_) => "popup",
            Stop::Button(_) => "button",
        };
        format!("{kind}:{}", self.id())
    }
}

/// Every control of `sheet`, shown or not, in reading order: rows top to
/// bottom, then the footer buttons as drawn.
fn controls(sheet: &Sheet) -> Vec<(Stop, bool)> {
    let mut all = Vec::new();
    for row in &sheet.rows {
        let shown = !row.id().is_some_and(|id| sheet.hidden(id));
        match row {
            Row::Text { id, .. } => all.push((Stop::Field(id.clone()), shown)),
            Row::Pair { ids, .. } => all.extend(ids.iter().map(|(id, _)| (Stop::Field(id.clone()), shown))),
            Row::Swatch { id, .. } => {
                all.push((Stop::Swatch(id.clone()), shown));
                all.push((Stop::Field(id.clone()), shown));
            }
            Row::Toggle { id, .. } => all.push((Stop::Toggle(id.clone()), shown)),
            Row::Radio { id, .. } => all.push((Stop::Radio(id.clone()), shown)),
            Row::Popup { id, .. } => all.push((Stop::Popup(id.clone()), shown)),
            Row::Line { .. } | Row::Heading(_) => {}
        }
    }
    all.extend(sheet.footer_buttons().into_iter().map(|b| (Stop::Button(b.id.clone()), true)));
    all
}

/// The Tab order: shown, enabled controls only (a disabled control is
/// skipped, as AppKit's key view loop skips it).
pub(crate) fn stops(sheet: &Sheet) -> Vec<Stop> {
    controls(sheet)
        .into_iter()
        .filter(|(stop, shown)| *shown && sheet.enabled(stop.id()))
        .map(|(stop, _)| stop)
        .collect()
}

/// The stop Tab (or Shift-Tab) reaches from `current`, wrapping round.
pub(crate) fn step(stops: &[Stop], current: Option<&Stop>, forward: bool) -> Option<Stop> {
    let len = stops.len();
    let at = current.and_then(|c| stops.iter().position(|s| s == c));
    let next = match (at, forward) {
        (Some(at), true) => (at + 1) % len.max(1),
        (Some(at), false) => (at + len - 1) % len.max(1),
        (None, true) => 0,
        (None, false) => len.saturating_sub(1),
    };
    stops.get(next).cloned()
}

/// The item Up/Down reaches in a pop-up from `at`, skipping separators
/// (empty titles) and stopping at the ends.
pub(crate) fn popup_step(items: &[String], at: usize, forward: bool) -> usize {
    let mut range: Box<dyn Iterator<Item = usize>> = if forward {
        Box::new(at + 1..items.len())
    } else {
        Box::new((0..at.min(items.len())).rev())
    };
    range.find(|i| !items[*i].is_empty()).unwrap_or(at)
}

/// Controls ringed as invalid: those the model marks, and the control above
/// a line of danger copy (a validation note under its field).
pub(crate) fn invalid_marks(sheet: &Sheet, danger: u32) -> BTreeMap<String, u32> {
    let mut marks = BTreeMap::new();
    let mut above: Vec<&str> = Vec::new();
    for row in &sheet.rows {
        match row {
            Row::Line { text, rgb, .. } => {
                if text.ink().unwrap_or(*rgb) == danger && !text.stringValue().trim().is_empty() {
                    marks.extend(above.iter().map(|id| ((*id).to_owned(), danger)));
                }
            }
            Row::Heading(_) => above.clear(),
            Row::Pair { ids, .. } => above = ids.iter().map(|(id, _)| id.as_str()).collect(),
            row => above = row.id().into_iter().collect(),
        }
    }
    for (stop, _) in controls(sheet) {
        if let Some(rgb) = sheet.invalid(stop.id()) {
            marks.insert(stop.id().to_owned(), rgb);
        }
    }
    marks
}

/// Hue (degrees), saturation and value of `0xRRGGBB`.
pub(crate) fn rgb_to_hsv(rgb: u32) -> [f32; 3] {
    let [r, g, b] = [16, 8, 0].map(|shift| ((rgb >> shift) & 0xff) as f32 / 255.);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let delta = max - min;
    let hue = if delta == 0. {
        0.
    } else if max == r {
        60. * ((g - b) / delta).rem_euclid(6.)
    } else if max == g {
        60. * ((b - r) / delta + 2.)
    } else {
        60. * ((r - g) / delta + 4.)
    };
    [hue, if max == 0. { 0. } else { delta / max }, max]
}

pub(crate) fn hsv_to_rgb([h, s, v]: [f32; 3]) -> u32 {
    let f = |n: f32| {
        let k = (n + h.rem_euclid(360.) / 60.) % 6.;
        let c = v - v * s * k.min(4. - k).clamp(0., 1.);
        (c.clamp(0., 1.) * 255.).round() as u32
    };
    f(5.) << 16 | f(3.) << 8 | f(1.)
}

/// The authored form of a picked colour, as the AppKit well reports it.
/// The action Return sends, if any. In a text field of a sheet that asked
/// for sheet keys it is `apply`; otherwise the enabled default button, which
/// may want Ctrl/⌘ held (`command`).
pub(crate) fn apply_action(sheet: &Sheet, command: bool, from_field: bool) -> Option<String> {
    if from_field && sheet.sheet_keys.load(Ordering::Relaxed) {
        return Some("apply".into());
    }
    sheet
        .button_specs
        .iter()
        .find(|b| b.default && sheet.enabled(&b.id) && (!b.command || command))
        .map(|b| b.id.clone())
}

/// The action Escape sends, if any: `cancel` from a field of a sheet with
/// sheet keys, otherwise the enabled Cancel button.
pub(crate) fn cancel_action(sheet: &Sheet, from_field: bool) -> Option<String> {
    if from_field && sheet.sheet_keys.load(Ordering::Relaxed) {
        return Some("cancel".into());
    }
    sheet
        .button_specs
        .iter()
        .find(|b| b.cancel && sheet.enabled(&b.id))
        .map(|b| b.id.clone())
}

pub(crate) fn hex(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0xff_ffff)
}

/// What an arrow or page key does to a colour being picked: Left/Right
/// saturation, Up/Down brightness, Page Up/Down hue. Shift takes larger steps.
pub(crate) fn nudge(hsv: [f32; 3], key: &str, large: bool) -> Option<[f32; 3]> {
    let [h, s, v] = hsv;
    let unit = if large { 0.1 } else { 0.02 };
    let turn = if large { 30. } else { 5. };
    Some(match key {
        "left" => [h, (s - unit).max(0.), v],
        "right" => [h, (s + unit).min(1.), v],
        "up" => [h, s, (v + unit).min(1.)],
        "down" => [h, s, (v - unit).max(0.)],
        "pageup" => [(h + turn).rem_euclid(360.), s, v],
        "pagedown" => [(h - turn).rem_euclid(360.), s, v],
        _ => return None,
    })
}

const PICKER_PLANE: f32 = 120.;
const PICKER_HUE: f32 = 14.;
const PRESETS: [u32; 10] = [
    0x000000, 0xFFFFFF, 0x808080, 0xFF3B30, 0xFF9500, 0xFFCC00, 0x34C759, 0x00C7BE, 0x007AFF, 0xAF52DE,
];

fn line_count(text: &str, reserve: &str) -> usize {
    text.split('\n').count().max(reserve.split('\n').count())
}

/// The window height that shows every row of `sheet` without scrolling: the
/// first guess a sheet opens at (it then fits itself to what it laid out).
pub(crate) fn sheet_height(sheet: &Sheet, t: &Tokens, layout: &SheetLayout) -> f32 {
    let body = f64::from(t.typography.body);
    let gap = f64::from(t.metrics.gap);
    let rows: f64 = sheet
        .rows
        .iter()
        .filter(|row| !row.id().is_some_and(|id| sheet.hidden(id)))
        .map(|row| match row {
            Row::Line { text, reserve, size, .. } => {
                line_count(&text.stringValue(), reserve) as f64 * size * 1.4 + gap
            }
            Row::Text { lines, .. } if *lines > 1 => (*lines as f64 + 1.) * body * 1.3 + 2. * gap,
            _ => layout.row.max(layout.field) + gap,
        })
        .sum();
    let title = f64::from(t.typography.title) * 1.6;
    let message = if sheet.footer_message().0.is_empty() { 0. } else { body * 1.4 + gap };
    let footer = layout.field + 2. * layout.gap;
    (2. * layout.inset + title + rows + message + footer + layout.gap) as f32
}

/// Where a sheet opens: centred on its owner, hanging under the toolbar.
pub(crate) fn sheet_origin(owner: Option<Bounds<Pixels>>, width: f32, toolbar: f32) -> Point<Pixels> {
    owner.map_or(point(px(120.), px(120.)), |b| {
        point(b.origin.x + (b.size.width - px(width)) / 2., b.origin.y + px(toolbar))
    })
}

fn open(key: u64, sheet: Sheet, first: Option<String>, tx: async_channel::Sender<String>, cx: &mut App) {
    let tokens = sheet.tokens.clone().unwrap_or_else(pm_shell::tokens);
    let layout = SheetLayout::resolve(&tokens, sheet.wide);
    let (width, height) = (layout.width as f32, sheet_height(&sheet, &tokens, &layout));
    // The owner is the window the request came from: the active one, which
    // is a sheet itself when this is an alert over a sheet.
    let parent = cx.active_window().or_else(|| cx.windows().first().copied());
    let owner = parent.and_then(|h| h.update(cx, |_, window, _| window.bounds()).ok());
    let origin = sheet_origin(owner, width, tokens.metrics.toolbar);
    let mut options = WindowOptions::new()
        .kind(WindowKind::Dialog)
        .window_bounds(Some(WindowBounds::Windowed(Bounds::new(
            origin,
            size(px(width), px(height)),
        ))));
    options.parent = parent;
    options.is_minimizable = false;
    options.window_min_size = Some(size(px(width.min(320.)), px(layout.field as f32 * 4.)));
    options.titlebar = Some(TitlebarOptions {
        title: Some(sheet.title.clone().into()),
        ..Default::default()
    });
    let cancel = tx.clone();
    let opened = cx.open_window(options, move |window, cx| {
        // A sheet takes the keyboard as it appears, as it does on macOS.
        window.activate();
        cx.new(|cx| SheetView::new(sheet, first, tx, tokens, layout, window, cx))
    });
    match opened {
        Ok(handle) => {
            // While a sheet is up its owner takes no keys: they are the
            // sheet's, as under AppKit. That also carries what is typed
            // before the window manager has mapped and focused the sheet.
            let keys = parent.map(|owner| {
                cx.intercept_keystrokes(move |event, window, cx| {
                    if window.window_handle() != owner {
                        return;
                    }
                    cx.stop_propagation();
                    let keystroke = event.keystroke.clone();
                    cx.defer(move |cx| {
                        let _ = AnyWindowHandle::from(handle).update(cx, |_, window, cx| {
                            window.dispatch_keystroke(keystroke, cx);
                        });
                    });
                })
            });
            WINDOWS.with(|w| {
                w.borrow_mut().insert(key, Open { sheet: handle, owner: parent, tx: cancel.clone(), _keys: keys });
            });
            // A sheet is key the moment it is up: its first click presses.
            let _ = handle.update(cx, |_, window, _| window.activate());
        }
        Err(error) => {
            eprintln!("sheet: could not open a window: {error:#}");
            let _ = cancel.try_send("cancel".into());
        }
    }
}

struct Picking {
    id: String,
    hsv: [f32; 3],
}

struct SheetView {
    sheet: Sheet,
    tx: async_channel::Sender<String>,
    tokens: Tokens,
    layout: SheetLayout,
    fields: BTreeMap<String, Entity<TextField>>,
    /// Focus handles of the controls that are not text fields, by `Stop::key`.
    handles: BTreeMap<String, FocusHandle>,
    /// The open pop-up and its highlighted item.
    open_popup: Option<(String, usize)>,
    picking: Option<Picking>,
    plane: Rc<Cell<Bounds<Pixels>>>,
    hue: Rc<Cell<Bounds<Pixels>>>,
    /// The content height the window was last fitted to.
    fitted: Rc<Cell<f32>>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl SheetView {
    fn new(
        sheet: Sheet,
        first: Option<String>,
        tx: async_channel::Sender<String>,
        tokens: Tokens,
        layout: SheetLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut fields = BTreeMap::new();
        let mut subscriptions = Vec::new();
        let values = sheet.values.lock().unwrap().clone();
        let mut add = |id: &str, name: &str, placeholder: &str, kind: TextKind, unit: &str, secure: bool, lines: usize, cx: &mut Context<Self>| {
            let value = values.get(id).cloned().unwrap_or_default();
            let t = tokens.clone();
            let field = cx.new(|cx| {
                let mut field = TextField::new(kind, placeholder, &value, t, window, cx);
                field.set_secure(secure);
                field.set_label(name);
                field.set_min_lines(lines);
                if lines > 0 {
                    field.set_code(pm_design::MONO_FONT);
                }
                if !unit.is_empty() {
                    field.set_unit(Some(unit.to_owned().into()));
                }
                field
            });
            let id = id.to_owned();
            subscriptions.push(cx.subscribe_in(&field, window, {
                let id = id.clone();
                move |this: &mut Self, _, event: &TextEvent, window, cx| this.field_event(&id, event, window, cx)
            }));
            fields.insert(id, field);
        };
        let placeholder = |id: &str| sheet.placeholders.get(id).cloned().unwrap_or_default();
        for row in &sheet.rows {
            match row {
                Row::Text { id, label, secure, lines, unit, .. } => {
                    let (kind, lines) = if *lines > 1 {
                        (TextKind::Multiline, *lines)
                    } else if unit.is_empty() {
                        (TextKind::Form, 0)
                    } else {
                        (TextKind::FormNumber, 0)
                    };
                    add(id, label, &placeholder(id), kind, unit, *secure, lines, cx)
                }
                Row::Pair { label, ids, unit, .. } => {
                    for (id, sub) in ids {
                        add(id, &format!("{label} {sub}"), sub, TextKind::FormNumber, unit, false, 0, cx)
                    }
                }
                Row::Swatch { id, label, .. } => add(id, label, "#RRGGBB", TextKind::Form, "", false, 0, cx),
                _ => {}
            }
        }
        let handles = controls(&sheet)
            .into_iter()
            .filter(|(stop, _)| !matches!(stop, Stop::Field(_)))
            .map(|(stop, _)| (stop.key(), cx.focus_handle()))
            .collect();
        // The title bar's close button is Escape: it presses Cancel, and
        // does nothing while Cancel is disabled (a request is in flight).
        let (tx_close, closing) = (tx.clone(), sheet.clone());
        window.on_window_should_close(cx, move |_, _| {
            match cancel_action(&closing, false) {
                Some(action) => {
                    let _ = tx_close.try_send(action);
                    true
                }
                None if closing.button_specs.iter().any(|b| b.cancel) => false,
                None => {
                    let _ = tx_close.try_send("cancel".into());
                    true
                }
            }
        });
        let focus = cx.focus_handle();
        let mut view = Self {
            sheet,
            tx,
            tokens,
            layout,
            fields,
            handles,
            open_popup: None,
            picking: None,
            plane: Default::default(),
            hue: Default::default(),
            fitted: Default::default(),
            focus,
            _subscriptions: subscriptions,
        };
        view.sync(cx);
        // AppKit starts a sheet on the field it was asked to select, else on
        // its first key view.
        let start = first
            .map(Stop::Field)
            .filter(|stop| view.fields.contains_key(stop.id()) && view.sheet.enabled(stop.id()))
            .or_else(|| stops(&view.sheet).into_iter().find(|s| matches!(s, Stop::Field(_))));
        match start {
            Some(stop) => view.focus_stop(&stop, window, cx),
            None => window.focus(&view.focus, cx),
        }
        view
    }

    fn send(&self, id: &str) {
        let _ = self.tx.try_send(id.to_owned());
    }

    fn set_value(&self, id: &str, value: &str) {
        self.sheet
            .values
            .lock()
            .unwrap()
            .insert(id.to_owned(), value.to_owned());
    }

    fn value(&self, id: &str) -> String {
        self.sheet.values.lock().unwrap().get(id).cloned().unwrap_or_default()
    }

    /// Where the keyboard is: the field being edited, else the focused control.
    fn current(&self, window: &Window, cx: &App) -> Option<Stop> {
        controls(&self.sheet).into_iter().map(|(stop, _)| stop).find(|stop| match stop {
            Stop::Field(id) => self.fields.get(id).is_some_and(|f| f.read(cx).is_editing()),
            stop => self.handles.get(&stop.key()).is_some_and(|h| h.is_focused(window)),
        })
    }

    fn focus_stop(&mut self, stop: &Stop, window: &mut Window, cx: &mut Context<Self>) {
        for (id, field) in &self.fields {
            if *stop != Stop::Field(id.clone()) {
                field.update(cx, |f, cx| f.blur(cx));
            }
        }
        if self.open_popup.as_ref().is_some_and(|(id, _)| *stop != Stop::Popup(id.clone())) {
            self.open_popup = None;
        }
        match stop {
            Stop::Field(id) => {
                if let Some(field) = self.fields.get(id) {
                    field.update(cx, |f, cx| f.begin_editing_selecting_all(cx));
                }
            }
            stop => {
                if let Some(handle) = self.handles.get(&stop.key()) {
                    window.focus(handle, cx);
                }
            }
        }
        cx.notify();
    }

    fn tab(&mut self, from: Option<Stop>, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = step(&stops(&self.sheet), from.as_ref(), forward) {
            self.focus_stop(&next, window, cx);
        }
    }

    /// Return: presses the default button. `command` is whether Ctrl/⌘ is held.
    fn apply(&self, command: bool) {
        if let Some(action) = apply_action(&self.sheet, command, false) {
            self.send(&action);
        }
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.sheet.enabled(id) {
            return;
        }
        let on = self.value(id) == "true";
        self.set_value(id, if on { "false" } else { "true" });
        self.send(id);
        cx.notify();
    }

    fn choose_radio(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.sheet.enabled(id) || self.value(id) == "true" {
            return;
        }
        // Radio buttons in one AppKit sheet are mutually exclusive. Surface
        // models do not name smaller radio groups, so the sheet is the group.
        let ids: Vec<String> = self.sheet.rows.iter().filter_map(|row| match row {
            Row::Radio { id, .. } => Some(id.clone()),
            _ => None,
        }).collect();
        for row in ids {
            self.set_value(&row, if row == id { "true" } else { "false" });
        }
        self.send(id);
        cx.notify();
    }

    fn toggle_popup(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(control) = self.sheet.controls.get(id).filter(|c| c.enabled()) else {
            return;
        };
        self.picking = None;
        self.open_popup = match &self.open_popup {
            Some((open, _)) if open == id => None,
            _ => Some((id.to_owned(), control.selected())),
        };
        cx.notify();
    }

    fn choose(&mut self, id: &str, index: usize, cx: &mut Context<Self>) {
        self.open_popup = None;
        if let Some(control) = self.sheet.controls.get(id).filter(|c| c.enabled()) {
            if control.items().get(index).is_some_and(|item| !item.is_empty()) {
                control.select(index);
                self.send(id);
            }
        }
        cx.notify();
    }

    fn toggle_picker(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.sheet.enabled(id) {
            return;
        }
        self.open_popup = None;
        self.picking = match &self.picking {
            Some(picking) if picking.id == id => None,
            _ => Some(Picking {
                id: id.to_owned(),
                hsv: rgb_to_hsv(crate::sheets::hex_colour(&self.value(id)).unwrap_or(0)),
            }),
        };
        cx.notify();
    }

    /// Writes a picked colour through: the value, its hex field, the action.
    fn pick(&mut self, hsv: [f32; 3], cx: &mut Context<Self>) {
        let Some(picking) = &mut self.picking else {
            return;
        };
        picking.hsv = hsv;
        let (id, text) = (picking.id.clone(), hex(hsv_to_rgb(hsv)));
        if self.value(&id) != text {
            self.set_value(&id, &text);
            if let Some(field) = self.fields.get(&id) {
                field.update(cx, |f, cx| f.set_value(&text, cx));
            }
            self.send(&id);
        }
        cx.notify();
    }

    fn drag(&mut self, hue: bool, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(picking) = &self.picking else {
            return;
        };
        let bounds = if hue { self.hue.get() } else { self.plane.get() };
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return;
        }
        let x = ((at.x - bounds.origin.x) / bounds.size.width).clamp(0., 1.);
        let y = ((at.y - bounds.origin.y) / bounds.size.height).clamp(0., 1.);
        let [h, s, v] = picking.hsv;
        self.pick(if hue { [x * 360., s, v] } else { [h, x, 1. - y] }, cx);
    }

    fn activate(&mut self, stop: &Stop, cx: &mut Context<Self>) {
        match stop {
            Stop::Toggle(id) => self.toggle(id, cx),
            Stop::Radio(id) => self.choose_radio(id, cx),
            Stop::Popup(id) => self.toggle_popup(id, cx),
            Stop::Swatch(id) => self.toggle_picker(id, cx),
            Stop::Button(id) => {
                if self.sheet.enabled(id) {
                    self.send(id);
                }
            }
            Stop::Field(_) => {}
        }
    }

    fn field_event(&mut self, id: &str, event: &TextEvent, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.sheet.editors.contains_key(id);
        match event {
            TextEvent::Changed(value) => {
                self.set_value(id, value);
                if let Some(picking) = self.picking.as_mut().filter(|p| p.id == id)
                    && let Some(rgb) = crate::sheets::hex_colour(value)
                {
                    picking.hsv = rgb_to_hsv(rgb);
                }
                // AppKit's `controlTextDidChange:` / `textDidChange:`.
                self.send(&format!("changed:{id}"));
            }
            TextEvent::Committed(value) => {
                self.set_value(id, value);
                self.send(id);
            }
            // An editor submits on Ctrl/⌘-Return only; a field on Return.
            // Return leaves the field first responder, its text selected.
            TextEvent::Submitted(_) => {
                if let Some(action) = apply_action(&self.sheet, editor, true) {
                    self.send(&action);
                }
                if let Some(field) = self.fields.get(id) {
                    field.update(cx, |f, cx| f.begin_editing_selecting_all(cx));
                }
            }
            TextEvent::Cancelled | TextEvent::Key("escape") => {
                if self.open_popup.take().is_none() && self.picking.take().is_none() {
                    if let Some(action) = cancel_action(&self.sheet, true) {
                        self.send(&action);
                    }
                }
            }
            TextEvent::Key(key @ ("tab" | "backtab")) => {
                self.tab(Some(Stop::Field(id.to_owned())), *key == "tab", window, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Shows what a controller wrote (values, enabled states, validation and
    /// parse marks) in fields the person is not typing in.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let values = self.sheet.values.lock().unwrap().clone();
        let invalid = invalid_marks(&self.sheet, self.tokens.colors.danger);
        for (id, field) in &self.fields {
            let enabled = self.sheet.enabled(id);
            let mark = self.sheet.editors.get(id).and_then(|e| e.mark());
            let ring = invalid.get(id).copied();
            field.update(cx, |f, cx| {
                f.set_enabled(enabled, cx);
                f.set_invalid(ring, cx);
                f.set_mark(mark, cx);
                if let Some(value) = values.get(id)
                    && !f.is_editing()
                    && f.value() != value
                {
                    f.set_value(value, cx)
                }
            });
        }
        if let Some((id, _)) = &self.open_popup
            && !self.sheet.enabled(id)
        {
            self.open_popup = None;
        }
        if let Some(picking) = &mut self.picking {
            if !self.sheet.enabled(&picking.id) {
                self.picking = None;
            } else if let Some(rgb) = values.get(&picking.id).and_then(|v| crate::sheets::hex_colour(v))
                && hsv_to_rgb(picking.hsv) != rgb
            {
                picking.hsv = rgb_to_hsv(rgb);
            }
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let current = self.current(window, cx);
        match key {
            "tab" => self.tab(current, !m.shift, window, cx),
            "escape" => {
                if self.open_popup.take().is_some() || self.picking.take().is_some() {
                    cx.notify();
                } else if let Some(action) = cancel_action(&self.sheet, false) {
                    self.send(&action);
                }
            }
            "enter" | "space" if self.open_popup.is_some() => {
                if let Some((id, at)) = self.open_popup.clone() {
                    self.choose(&id, at, cx);
                }
            }
            "enter" if self.picking.is_some() => {
                self.picking = None;
                cx.notify();
            }
            // Space presses the focused control; Return presses a focused
            // button, else the default one.
            "space" => {
                if let Some(stop) = current {
                    self.activate(&stop, cx);
                }
            }
            "enter" => match current {
                Some(stop @ Stop::Button(_)) => self.activate(&stop, cx),
                _ => self.apply(m.control || m.platform),
            },
            "up" | "down" | "home" | "end" if self.open_popup.is_some() => {
                if let Some((id, at)) = &mut self.open_popup
                    && let Some(control) = self.sheet.controls.get(id.as_str())
                {
                    let items = control.items();
                    *at = match key {
                        "up" => popup_step(&items, *at, false),
                        "down" => popup_step(&items, *at, true),
                        "home" => popup_step(&items, usize::MAX, true).min(popup_step(&items, 1, false)),
                        _ => popup_step(&items, items.len(), false),
                    };
                    cx.notify();
                }
            }
            "up" | "down" if matches!(current, Some(Stop::Popup(_))) => {
                if let Some(stop) = current {
                    self.activate(&stop, cx);
                }
            }
            key => {
                if let Some(hsv) = self.picking.as_ref().and_then(|p| nudge(p.hsv, key, m.shift)) {
                    self.pick(hsv, cx);
                } else if let Some(Stop::Field(id)) = &current
                    && let Some(field) = self.fields.get(id).cloned()
                    && !field.read(cx).focus_handle().is_focused(window)
                {
                    // Typed before the field took the window's focus (the
                    // sheet's first frame): the key is still the field's.
                    field.update(cx, |f, cx| f.type_key(event, window, cx));
                } else {
                    return;
                }
            }
        }
        cx.stop_propagation();
    }

    /// The focus ring every control that is not a field shares.
    fn ring(&self, stop: &Stop, window: &Window) -> (FocusHandle, gpui::Rgba) {
        let handle = self.handles.get(&stop.key()).cloned().unwrap_or_else(|| self.focus.clone());
        let alpha = if handle.is_focused(window) { 1. } else { 0. };
        (handle, pm_shell::kit::ink(self.tokens.colors.focus, alpha))
    }

    fn labelled(&self, label: &str, control: impl IntoElement) -> gpui::Div {
        let t = &self.tokens;
        div()
            .flex()
            .items_center()
            .gap(px(self.layout.gap as f32))
            .min_h(px(self.layout.row as f32))
            .child(
                div()
                    .flex_1()
                    .text_color(rgb(t.colors.text))
                    .child(SharedString::from(label.to_owned())),
            )
            .child(div().w(px(self.layout.value_column as f32)).child(control))
    }

    fn popup(&self, id: &str, label: &str, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let t = &self.tokens;
        let Some(control) = self.sheet.controls.get(id).cloned() else {
            return div();
        };
        let items = control.items();
        let selected = control.selected();
        let enabled = control.enabled();
        let title = items.get(selected).cloned().unwrap_or_default();
        let open = self.open_popup.as_ref().filter(|(open, _)| open == id).map(|(_, at)| *at);
        let field = px(self.layout.field as f32);
        let stop = Stop::Popup(id.to_owned());
        let (handle, ring) = self.ring(&stop, window);
        let mut column = div().flex().flex_col().gap(px(t.metrics.gap / 2.)).child(
            div()
                .id(SharedString::from(format!("popup-{id}")))
                .track_focus(&handle)
                .role(Role::ComboBox)
                .aria_label(SharedString::from(label.to_owned()))
                .aria_value(SharedString::from(title.clone()))
                .aria_expanded(open.is_some())
                .aria_disabled(!enabled)
                .h(field)
                .px(px(t.metrics.gap))
                .flex()
                .items_center()
                .justify_between()
                .rounded(px(t.metrics.control_radius))
                .border_1()
                .border_color(ring)
                .bg(pm_shell::kit::ink(t.colors.text, t.translucency.hover))
                .text_color(rgb(if enabled { t.colors.text } else { t.colors.muted }))
                .when(!enabled, |d| d.opacity(0.6))
                .child(SharedString::from(title))
                .child(div().text_color(rgb(t.colors.muted)).child("▾"))
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        this.focus_stop(&stop, window, cx);
                        this.activate(&stop, cx);
                    }))
                }),
        );
        if let Some(highlighted) = open {
            let mut list = div()
                .id(SharedString::from(format!("popup-{id}-items")))
                .role(Role::ListBox)
                .aria_label(SharedString::from(label.to_owned()))
                .flex()
                .flex_col()
                .p(px(t.metrics.gap / 2.))
                .rounded(px(t.metrics.control_radius + t.metrics.gap / 2.))
                .bg(rgb(t.colors.floating))
                .border_1()
                .border_color(rgb(t.colors.separator));
            for (index, item) in items.into_iter().enumerate() {
                if item.is_empty() {
                    list = list.child(div().my(px(t.metrics.gap / 2.)).h(px(1.)).bg(rgb(t.colors.separator)));
                    continue;
                }
                let id = id.to_owned();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("popup-{id}-{index}")))
                        .role(Role::ListBoxOption)
                        .aria_label(SharedString::from(item.clone()))
                        .aria_selected(index == selected)
                        .h(field)
                        .px(px(t.metrics.gap))
                        .flex()
                        .items_center()
                        .justify_between()
                        .rounded(px(t.metrics.control_radius))
                        .when(index == highlighted, |d| {
                            d.bg(rgb(t.colors.accent)).text_color(rgb(t.colors.selected_text))
                        })
                        .when(index != highlighted, |d| {
                            d.hover_style(|d| d.bg(pm_shell::kit::ink(t.colors.text, t.translucency.hover)))
                        })
                        .child(SharedString::from(item))
                        .when(index == selected, |d| d.child("✓"))
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(&id, index, cx))),
                );
            }
            column = column.child(list);
        }
        column
    }

    /// The colour being picked: a saturation-brightness plane, a hue strip
    /// and a row of presets, under the swatch that opened it.
    fn picker(&self, picking: &Picking, cx: &mut Context<Self>) -> gpui::Div {
        let t = &self.tokens;
        let [h, s, v] = picking.hsv;
        let pure = hsv_to_rgb([h, 1., 1.]);
        let thumb = |x: f32, y: f32, ink: u32| {
            div()
                .absolute()
                .left(px(x - 6.))
                .top(px(y - 6.))
                .size(px(12.))
                .rounded_full()
                .border_2()
                .border_color(rgb(0xFFFFFF))
                .bg(rgb(ink))
        };
        let track = |cell: &Rc<Cell<Bounds<Pixels>>>| {
            let cell = cell.clone();
            canvas(move |bounds, _, _| cell.set(bounds), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full()
        };
        let (plane, hue) = (self.plane.get().size, self.hue.get().size);
        let radius = px(t.metrics.control_radius);
        let stops = [0., 60., 120., 180., 240., 300., 360.].map(|h| rgb(hsv_to_rgb([h, 1., 1.])));
        div()
            .flex()
            .flex_col()
            .gap(px(t.metrics.gap))
            .p(px(t.metrics.gap))
            .rounded(px(t.metrics.control_radius + t.metrics.gap))
            .bg(rgb(t.colors.floating))
            .border_1()
            .border_color(rgb(t.colors.separator))
            .child(
                div()
                    .id("picker-plane")
                    .role(Role::Slider)
                    .aria_label("Saturation and brightness")
                    .aria_value(SharedString::from(format!(
                        "saturation {:.0}%, brightness {:.0}%",
                        s * 100.,
                        v * 100.
                    )))
                    .relative()
                    .h(px(PICKER_PLANE))
                    .rounded(radius)
                    .overflow_hidden()
                    .bg(rgb(pure))
                    .child(div().absolute().inset_0().bg(linear_gradient(
                        90.,
                        linear_color_stop(hsla(0., 0., 1., 1.), 0.),
                        linear_color_stop(hsla(0., 0., 1., 0.), 1.),
                    )))
                    .child(div().absolute().inset_0().bg(linear_gradient(
                        180.,
                        linear_color_stop(hsla(0., 0., 0., 0.), 0.),
                        linear_color_stop(hsla(0., 0., 0., 1.), 1.),
                    )))
                    .child(track(&self.plane))
                    .child(thumb(
                        s * f32::from(plane.width),
                        (1. - v) * f32::from(plane.height),
                        hsv_to_rgb(picking.hsv),
                    ))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                        this.drag(false, e.position, cx)
                    }))
                    .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                        if e.pressed_button == Some(MouseButton::Left) {
                            this.drag(false, e.position, cx)
                        }
                    })),
            )
            .child(
                div()
                    .id("picker-hue")
                    .role(Role::Slider)
                    .aria_label("Hue")
                    .aria_numeric_value(f64::from(h.round()))
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(360.)
                    .relative()
                    .h(px(PICKER_HUE))
                    .flex()
                    .rounded(radius)
                    .overflow_hidden()
                    .children(stops.windows(2).map(|pair| {
                        div().flex_1().h_full().bg(linear_gradient(
                            90.,
                            linear_color_stop(pair[0], 0.),
                            linear_color_stop(pair[1], 1.),
                        ))
                    }))
                    .child(track(&self.hue))
                    .child(thumb(h / 360. * f32::from(hue.width), PICKER_HUE / 2., pure))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                        this.drag(true, e.position, cx)
                    }))
                    .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                        if e.pressed_button == Some(MouseButton::Left) {
                            this.drag(true, e.position, cx)
                        }
                    })),
            )
            .child(div().flex().gap(px(t.metrics.gap / 2.)).children(PRESETS.iter().map(|preset| {
                let preset = *preset;
                div()
                    .id(SharedString::from(format!("picker-preset-{preset:06X}")))
                    .role(Role::Button)
                    .aria_label(SharedString::from(hex(preset)))
                    .flex_1()
                    .h(px(self.layout.field as f32 * 0.7))
                    .rounded(radius)
                    .border_1()
                    .border_color(rgb(t.colors.separator))
                    .bg(rgb(preset))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(rgb_to_hsv(preset), cx)))
            })))
    }

    fn row(&self, row: &Row, window: &Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if row.id().is_some_and(|id| self.sheet.hidden(id)) {
            return None;
        }
        let t = &self.tokens;
        let field = |id: &str| self.fields.get(id).cloned();
        Some(match row {
            Row::Line { text, reserve, size, rgb: ink } => {
                let copy = text.stringValue();
                div()
                    .min_h(px(line_count(&copy, reserve) as f32 * *size as f32 * 1.4))
                    .text_size(px(*size as f32))
                    .text_color(rgb(text.ink().unwrap_or(*ink)))
                    .child(SharedString::from(copy))
                    .into_any_element()
            }
            Row::Heading(text) => div()
                .id(SharedString::from(format!("heading-{text}")))
                .role(Role::Heading)
                .aria_label(SharedString::from(text.clone()))
                .pt(px(t.metrics.gap))
                .text_size(px(t.typography.label))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(t.colors.secondary))
                .child(SharedString::from(text.clone()))
                .into_any_element(),
            Row::Text { id, label, lines, .. } if *lines > 1 => div()
                .flex()
                .flex_col()
                .gap(px(t.metrics.gap / 2.))
                .when(!label.is_empty(), |d| d.child(SharedString::from(label.clone())))
                .children(field(id))
                .into_any_element(),
            Row::Text { id, label, .. } => self.labelled(label, div().children(field(id))).into_any_element(),
            Row::Pair { label, ids, .. } => self
                .labelled(
                    label,
                    div()
                        .flex()
                        .gap(px(t.metrics.gap))
                        .child(div().flex_1().children(field(&ids[0].0)))
                        .child(div().flex_1().children(field(&ids[1].0))),
                )
                .into_any_element(),
            Row::Swatch { id, label, .. } => {
                let value = self.value(id);
                let colour = crate::sheets::hex_colour(&value);
                let enabled = self.sheet.enabled(id);
                let stop = Stop::Swatch(id.clone());
                let (handle, ring) = self.ring(&stop, window);
                let picking = self.picking.as_ref().filter(|p| p.id == *id);
                let well = div()
                    .id(SharedString::from(format!("swatch-{id}")))
                    .track_focus(&handle)
                    .role(Role::ColorWell)
                    .aria_label(SharedString::from(label.clone()))
                    .aria_value(SharedString::from(value))
                    .aria_expanded(picking.is_some())
                    .aria_disabled(!enabled)
                    .w(px(self.layout.field as f32 * 1.6))
                    .h(px(self.layout.field as f32))
                    .p(px(2.))
                    .rounded(px(t.metrics.control_radius))
                    .border_1()
                    .border_color(ring)
                    .bg(pm_shell::kit::ink(t.colors.text, t.translucency.hover))
                    .when(!enabled, |d| d.opacity(0.45))
                    .child(
                        div()
                            .size_full()
                            .rounded(px((t.metrics.control_radius - 2.).max(1.)))
                            .border_1()
                            .border_color(rgb(t.colors.separator))
                            .when_some(colour, |d, c| d.bg(rgb(c))),
                    )
                    .when(enabled, |d| {
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            this.focus_stop(&stop, window, cx);
                            this.activate(&stop, cx);
                        }))
                    });
                let line = self.labelled(
                    label,
                    div()
                        .flex()
                        .items_center()
                        .gap(px(t.metrics.gap))
                        .child(well)
                        .child(div().flex_1().children(field(id))),
                );
                match picking {
                    Some(picking) => div()
                        .flex()
                        .flex_col()
                        .gap(px(t.metrics.gap / 2.))
                        .child(line)
                        .child(self.picker(picking, cx))
                        .into_any_element(),
                    None => line.into_any_element(),
                }
            }
            Row::Toggle { id, label, .. } => {
                let on = self.value(id) == "true";
                let enabled = self.sheet.enabled(id);
                let stop = Stop::Toggle(id.clone());
                let (handle, ring) = self.ring(&stop, window);
                let height = self.layout.field as f32 * 0.8;
                self.labelled(
                    label,
                    div().flex().justify_end().child(
                        div()
                            .id(SharedString::from(format!("toggle-{id}")))
                            .track_focus(&handle)
                            .role(Role::Switch)
                            .aria_label(SharedString::from(label.clone()))
                            .aria_toggled(if on { Toggled::True } else { Toggled::False })
                            .aria_disabled(!enabled)
                            .w(px(height * 1.8))
                            .h(px(height))
                            .p(px(2.))
                            .flex()
                            .items_center()
                            .when(on, |d| d.justify_end())
                            .rounded_full()
                            .border_1()
                            .border_color(ring)
                            .bg(if on { rgb(t.colors.accent).into() } else { pm_shell::kit::ink(t.colors.text, t.translucency.hover * 2.) })
                            .when(!enabled, |d| d.opacity(0.45))
                            .child(div().size(px(height - 6.)).rounded_full().bg(rgb(0xFFFFFF)))
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    this.focus_stop(&stop, window, cx);
                                    this.activate(&stop, cx);
                                }))
                            }),
                    ),
                )
                .into_any_element()
            }
            Row::Radio { id, label, .. } => {
                let on = self.value(id) == "true";
                let enabled = self.sheet.enabled(id);
                let stop = Stop::Radio(id.clone());
                let (handle, ring) = self.ring(&stop, window);
                let diameter = self.layout.field as f32 * 0.62;
                let label_stop = stop.clone();
                let control = div()
                    .id(SharedString::from(format!("radio-{id}")))
                    .track_focus(&handle)
                    .role(Role::RadioButton)
                    .aria_label(SharedString::from(label.clone()))
                    .aria_toggled(if on { Toggled::True } else { Toggled::False })
                    .aria_disabled(!enabled)
                    .size(px(diameter))
                    .p(px(2.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(ring)
                    .bg(if on { rgb(t.colors.accent).into() } else { pm_shell::kit::ink(t.colors.text, t.translucency.hover * 2.) })
                    .when(!enabled, |d| d.opacity(0.45))
                    .when(on, |d| d.child(div().size(px((diameter - 8.).max(2.))).rounded_full().bg(rgb(0xFFFFFF))))
                    .when(enabled, |d| {
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            this.focus_stop(&stop, window, cx);
                            this.activate(&stop, cx);
                        }))
                    });
                div()
                    .flex()
                    .items_center()
                    .gap(px(self.layout.gap as f32))
                    .min_h(px(self.layout.row as f32))
                    .child(control)
                    .child(
                        div()
                            .id(SharedString::from(format!("radio-label-{id}")))
                            .flex_1()
                            .text_color(rgb(t.colors.text))
                            .when(!enabled, |d| d.opacity(0.45))
                            .child(SharedString::from(label.clone()))
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    this.focus_stop(&label_stop, window, cx);
                                    this.activate(&label_stop, cx);
                                }))
                            }),
                    )
                    .into_any_element()
            }
            Row::Popup { id, label } => {
                let popup = self.popup(id, label, window, cx);
                if label.is_empty() {
                    popup.into_any_element()
                } else {
                    self.labelled(label, popup).items_start().into_any_element()
                }
            }
        })
    }

    fn buttons(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let t = &self.tokens;
        let leading = self.sheet.leading.lock().unwrap().clone();
        let mut footer = div().flex().items_center().gap(px(t.metrics.gap));
        if leading.is_none() {
            footer = footer.child(div().flex_1());
        }
        for spec in self.sheet.footer_buttons() {
            let enabled = self.sheet.enabled(&spec.id);
            let (fill, ink) = if spec.default {
                (rgb(t.colors.accent).into(), t.colors.selected_text)
            } else {
                (pm_shell::kit::ink(t.colors.text, t.translucency.hover), if spec.destructive { t.colors.danger } else { t.colors.text })
            };
            let stop = Stop::Button(spec.id.clone());
            let (handle, ring) = self.ring(&stop, window);
            let id = spec.id.clone();
            footer = footer.child(
                div()
                    .id(SharedString::from(format!("button-{id}")))
                    .track_focus(&handle)
                    .role(if spec.default { Role::DefaultButton } else { Role::Button })
                    .aria_label(SharedString::from(spec.label.clone()))
                    .aria_disabled(!enabled)
                    .when(spec.default, |d| {
                        d.aria_keyshortcuts(if spec.command { "Control+Enter" } else { "Enter" })
                    })
                    .when(spec.cancel, |d| d.aria_keyshortcuts("Escape"))
                    .h(px(self.layout.field as f32))
                    .px(px(t.metrics.gap * 2.))
                    .flex()
                    .items_center()
                    .rounded(px(t.metrics.control_radius))
                    .border_1()
                    .border_color(ring)
                    .bg(fill)
                    .text_color(rgb(ink))
                    .when(!enabled, |d| d.opacity(0.45))
                    .child(SharedString::from(spec.label.clone()))
                    .when(enabled, |d| {
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            this.focus_stop(&stop, window, cx);
                            this.activate(&stop, cx);
                        }))
                    }),
            );
            if leading.as_deref() == Some(id.as_str()) {
                footer = footer.child(div().flex_1());
            }
        }
        footer
    }
}

impl Render for SheetView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.tokens.clone();
        // Keys always have somewhere to go: the sheet itself when no control
        // holds the keyboard (a field gave it up, a click landed on nothing).
        if window.focused(cx).is_none() {
            window.focus(&self.focus, cx);
        }
        let rows: Vec<_> = self.sheet.rows.clone().iter().filter_map(|row| self.row(row, window, cx)).collect();
        let (message, message_ink) = self.sheet.footer_message();
        // The sheet is as tall as what it holds: once laid out, the window
        // follows a row shown or hidden, an opened pop-up, a longer message.
        let fitted = self.fitted.clone();
        let fit = canvas(
            move |bounds, window, _| {
                let height = f32::from(bounds.size.height).ceil();
                if (height - fitted.get()).abs() >= 1. {
                    fitted.set(height);
                    window.on_next_frame(move |window, _| {
                        let width = window.viewport_size().width;
                        window.resize(size(width, px(height)));
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();
        div()
            .id("sheet")
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .aria_label(SharedString::from(self.sheet.title.clone()))
            .aria_modal(true)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(t.colors.window))
            .text_color(rgb(t.colors.text))
            .text_size(px(t.typography.body))
            .font_family(pm_design::TEXT_FONT)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(t.metrics.gap))
                    .p(px(self.layout.inset as f32))
                    .child(fit)
                    .child(
                        div()
                            .text_size(px(t.typography.title))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(SharedString::from(self.sheet.title.clone())),
                    )
                    .children(rows)
                    .when(!message.is_empty(), |d| {
                        d.child(
                            div()
                                .id("sheet-message")
                                .role(Role::Status)
                                .aria_label(SharedString::from(message.clone()))
                                .aria_live(gpui::accesskit::Live::Polite)
                                .text_color(rgb(message_ink))
                                .child(SharedString::from(message)),
                        )
                    })
                    .child(div().pt(px(t.metrics.gap)).child(self.buttons(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surfaces::sheet_layout::native::NSControl;
    use std::sync::Arc;

    fn project() -> (Tokens, Sheet) {
        let tokens = pm_shell::tokens();
        let mut sheet = Sheet::new("New Project", &tokens, false, ());
        sheet.text("name", "Name", "Untitled", false, true);
        sheet.control(
            "resolution",
            "Resolution",
            Arc::new(NSControl::popup_with(["HD".to_owned(), "4K".into(), String::new(), "Custom".into()], 0, true)),
        );
        sheet.pair("Size", [("width", "Width", "1920"), ("height", "Height", "1080")], "", true);
        sheet.number("fps", "Frame Rate", "30", "fps", true);
        sheet.swatch("background", "Background", Arc::new(NSControl::default()));
        sheet.toggle("loop", "Loop", false, true);
        sheet.button("cancel", "Cancel", true, false, true);
        sheet.button("create", "Create", false, true, false);
        sheet.footer(&["cancel", "create"], None);
        (tokens, sheet)
    }

    type Opened<'a> = (Entity<SheetView>, &'a mut gpui::VisualTestContext, async_channel::Receiver<String>);

    fn open_view(sheet: Sheet, cx: &mut gpui::TestAppContext) -> Opened<'_> {
        let (tx, actions) = async_channel::unbounded();
        let tokens = pm_shell::tokens();
        let layout = SheetLayout::resolve(&tokens, sheet.wide);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            SheetView::new(sheet, Some("name".into()), tx, tokens, layout, window, cx)
        });
        vcx.run_until_parked();
        (view, vcx, actions)
    }

    fn sent(actions: &async_channel::Receiver<String>) -> Vec<String> {
        std::iter::from_fn(|| actions.try_recv().ok()).collect()
    }

    #[gpui::test]
    fn the_keyboard_drives_a_presented_sheet(cx: &mut gpui::TestAppContext) {
        let (_, sheet) = project();
        sheet.buttons["create"].setEnabled(true);
        let (view, vcx, actions) = open_view(sheet.clone(), cx);
        let current = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|window, cx| view.read(cx).current(window, cx))
        };
        // The sheet opens typing in the field it was asked to select.
        assert_eq!(current(vcx), Some(Stop::Field("name".into())));
        vcx.simulate_keystrokes("tab");
        assert_eq!(current(vcx), Some(Stop::Popup("resolution".into())));
        assert_eq!(sent(&actions), ["name"], "leaving a field commits it");
        // Space opens the pop-up, Down skips to the next item, Return picks.
        vcx.simulate_keystrokes("space down enter");
        assert_eq!(sheet.controls["resolution"].selected(), 1);
        assert_eq!(sent(&actions), ["resolution"]);
        // Escape closes an open pop-up before it cancels the sheet.
        vcx.simulate_keystrokes("space escape");
        assert!(sent(&actions).is_empty());
        vcx.simulate_keystrokes("shift-tab");
        assert_eq!(current(vcx), Some(Stop::Field("name".into())));
        // Tab reaches the switch and the buttons; Space presses each.
        vcx.simulate_keystrokes("tab tab tab tab tab tab tab");
        assert_eq!(current(vcx), Some(Stop::Toggle("loop".into())));
        vcx.simulate_keystrokes("space");
        assert_eq!(sheet.values.lock().unwrap()["loop"], "true");
        vcx.simulate_keystrokes("tab");
        assert_eq!(current(vcx), Some(Stop::Button("cancel".into())));
        sent(&actions);
        // Return presses the focused button, not the default one.
        vcx.simulate_keystrokes("enter");
        assert_eq!(sent(&actions), ["cancel"]);
        vcx.simulate_keystrokes("tab");
        assert_eq!(current(vcx), Some(Stop::Button("create".into())));
        vcx.simulate_keystrokes("space");
        assert_eq!(sent(&actions), ["create"]);
        // From a field, Return presses the default button and Escape Cancel.
        vcx.simulate_keystrokes("tab");
        assert_eq!(current(vcx), Some(Stop::Field("name".into())));
        vcx.simulate_keystrokes("enter");
        assert_eq!(sent(&actions), ["name", "create"]);
        vcx.simulate_keystrokes("escape");
        assert_eq!(sent(&actions), ["cancel"]);
    }

    struct Owner;
    impl Render for Owner {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    fn keys_typed_at_the_owner_reach_its_sheet(cx: &mut gpui::TestAppContext) {
        let (_, sheet) = project();
        sheet.buttons["create"].setEnabled(true);
        let owner = cx.add_window(|_, _| Owner);
        let owner: AnyWindowHandle = owner.into();
        owner.update(cx, |_, window, _| window.activate()).unwrap();
        cx.run_until_parked();
        let (tx, actions) = async_channel::unbounded();
        cx.update(|cx| {
            open(7, sheet.clone(), Some("name".into()), tx, cx);
            // Typed at once, before the sheet has drawn or taken focus.
            for key in ["o", "n", "e"] {
                let _ = owner.update(cx, |_, window, cx| {
                    window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx)
                });
            }
        });
        cx.run_until_parked();
        assert_eq!(sheet.values.lock().unwrap()["name"], "one");
        assert_eq!(sent(&actions), ["changed:name", "changed:name", "changed:name"]);
        // Return at the owner is the sheet's Return.
        cx.update(|cx| {
            let _ = owner.update(cx, |_, window, cx| {
                window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx)
            });
        });
        cx.run_until_parked();
        assert!(sent(&actions).ends_with(&["create".to_owned()]));
        // Closing the sheet gives the owner its keyboard back.
        cx.update(|cx| handle(Msg::Close(7), cx));
        cx.run_until_parked();
        assert!(WINDOWS.with(|w| w.borrow().is_empty()));
    }

    #[gpui::test]
    fn disabled_controls_take_no_input(cx: &mut gpui::TestAppContext) {
        let (_, sheet) = project();
        let (view, vcx, actions) = open_view(sheet.clone(), cx);
        for id in ["name", "width", "background", "loop"] {
            sheet.set_enabled(id, false);
        }
        sheet.controls["resolution"].set_enabled(false);
        vcx.update(|_, cx| view.update(cx, |view, cx| view.sync(cx)));
        vcx.run_until_parked();
        sent(&actions);
        vcx.update(|window, cx| {
            view.update(cx, |view, cx| {
                // Disabling ended the edit the sheet opened with.
                assert_eq!(view.current(window, cx), None);
                let name = view.fields["name"].clone();
                name.update(cx, |f, cx| f.begin_editing_selecting_all(cx));
                assert!(!name.read(cx).is_editing() && !name.read(cx).is_enabled());
                view.toggle("loop", cx);
                view.toggle_popup("resolution", cx);
                view.choose("resolution", 1, cx);
                view.toggle_picker("background", cx);
                assert!(view.open_popup.is_none() && view.picking.is_none());
            })
        });
        assert_eq!(sheet.values.lock().unwrap()["loop"], "false");
        assert_eq!(sheet.controls["resolution"].selected(), 0);
        assert!(sent(&actions).is_empty());
        // Return does nothing while the default button is disabled.
        vcx.simulate_keystrokes("enter");
        assert!(sent(&actions).is_empty());
    }

    #[gpui::test]
    fn the_picker_writes_the_colour_its_field_and_the_action(cx: &mut gpui::TestAppContext) {
        let (_, sheet) = project();
        sheet.values.lock().unwrap().insert("background".into(), "#09090A".into());
        let (view, vcx, actions) = open_view(sheet.clone(), cx);
        vcx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.sync(cx);
                view.focus_stop(&Stop::Swatch("background".into()), window, cx)
            })
        });
        sent(&actions);
        vcx.simulate_keystrokes("space");
        vcx.update(|_, cx| {
            assert_eq!(view.read(cx).picking.as_ref().map(|p| hsv_to_rgb(p.hsv)), Some(0x09090A))
        });
        vcx.simulate_keystrokes("up");
        let picked = sheet.values.lock().unwrap()["background"].clone();
        assert_ne!(picked, "#09090A");
        assert!(crate::sheets::hex_colour(&picked).is_some());
        assert_eq!(sent(&actions), ["background"]);
        vcx.update(|_, cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.fields["background"].read(cx).value(), picked);
                view.pick(rgb_to_hsv(0xFF3B30), cx);
            })
        });
        assert_eq!(sheet.values.lock().unwrap()["background"], "#FF3B30");
        // Escape closes the picker first, then cancels.
        vcx.simulate_keystrokes("escape");
        vcx.update(|_, cx| assert!(view.read(cx).picking.is_none()));
        assert_eq!(sent(&actions), ["background"]);
        vcx.simulate_keystrokes("escape");
        assert_eq!(sent(&actions), ["cancel"]);
    }

    fn ids(stops: &[Stop]) -> Vec<String> {
        stops.iter().map(Stop::key).collect()
    }

    #[test]
    fn sheet_rows_are_recorded_and_hidden_rows_take_no_height() {
        let (tokens, sheet) = project();
        let layout = SheetLayout::resolve(&tokens, false);
        assert_eq!(sheet.rows.len(), 6);
        assert_eq!(sheet.values.lock().unwrap()["fps"], "30");
        assert!(!sheet.buttons["create"].isEnabled());
        let full = sheet_height(&sheet, &tokens, &layout);
        sheet.show_row("fps", false);
        assert!(sheet_height(&sheet, &tokens, &layout) < full);
        sheet.set_footer_message("Could not create the project", tokens.colors.danger);
        sheet.show_row("fps", true);
        assert!(sheet_height(&sheet, &tokens, &layout) > full);
    }

    #[test]
    fn buttons_take_the_appkit_argument_order() {
        let (_, sheet) = project();
        let specs: Vec<_> = sheet.footer_buttons().iter().map(|b| (b.id.as_str(), b.default, b.cancel)).collect();
        assert_eq!(specs, [("cancel", false, true), ("create", true, false)]);
        assert!(sheet.enabled("cancel") && !sheet.enabled("create"));
    }

    #[test]
    fn tab_visits_every_enabled_shown_control_and_wraps() {
        let (_, sheet) = project();
        let all = stops(&sheet);
        assert_eq!(
            ids(&all),
            [
                "field:name", "popup:resolution", "field:width", "field:height", "field:fps",
                "swatch:background", "field:background", "toggle:loop", "button:cancel",
            ]
        );
        assert_eq!(step(&all, None, true), Some(Stop::Field("name".into())));
        assert_eq!(step(&all, None, false), Some(Stop::Button("cancel".into())));
        assert_eq!(step(&all, Some(&Stop::Button("cancel".into())), true), Some(Stop::Field("name".into())));
        assert_eq!(step(&all, Some(&Stop::Field("name".into())), false), Some(Stop::Button("cancel".into())));
        assert_eq!(step(&all, Some(&Stop::Field("fps".into())), true), Some(Stop::Swatch("background".into())));
        assert_eq!(step(&[], None, true), None);
    }

    #[test]
    fn disabled_and_hidden_controls_leave_the_tab_order() {
        let (_, sheet) = project();
        sheet.set_enabled("width", false);
        sheet.set_enabled("background", false);
        sheet.controls["resolution"].set_enabled(false);
        sheet.show_row("loop", false);
        sheet.buttons["create"].setEnabled(true);
        assert_eq!(
            ids(&stops(&sheet)),
            ["field:name", "field:height", "field:fps", "button:cancel", "button:create"]
        );
        assert!(!sheet.enabled("width") && sheet.enabled("height"));
        // A row built disabled disables both fields of a pair.
        let tokens = pm_shell::tokens();
        let mut busy = Sheet::new("Busy", &tokens, false, ());
        busy.pair("Size", [("w", "Width", "1"), ("h", "Height", "1")], "", false);
        busy.text("name", "Name", "", false, false);
        busy.toggle("on", "On", true, false);
        assert!(stops(&busy).is_empty());
    }

    #[test]
    fn the_leading_footer_button_is_first() {
        let tokens = pm_shell::tokens();
        let mut sheet = Sheet::new("Import", &tokens, false, ());
        sheet.button("reimport", "Reimport…", true, false, false);
        sheet.button("cancel", "Cancel", true, false, true);
        sheet.button("import", "Import", true, true, false);
        sheet.button("link", "", true, false, false);
        sheet.footer(&["cancel", "import"], Some("reimport"));
        let order: Vec<_> = sheet.footer_buttons().iter().map(|b| b.id.clone()).collect();
        assert_eq!(order, ["reimport", "cancel", "import"]);
    }

    #[test]
    fn return_and_escape_press_the_default_and_cancel_buttons() {
        let (_, mut sheet) = project();
        assert_eq!(apply_action(&sheet, false, false), None, "a disabled default button does not apply");
        assert_eq!(cancel_action(&sheet, false).as_deref(), Some("cancel"));
        sheet.buttons["create"].setEnabled(true);
        assert_eq!(apply_action(&sheet, false, true).as_deref(), Some("create"));
        sheet.buttons["cancel"].setEnabled(false);
        assert_eq!(cancel_action(&sheet, true), None, "Escape does nothing while Cancel is disabled");
        // An editor sheet applies on Ctrl/⌘-Return only.
        sheet.command_default("create");
        assert_eq!(apply_action(&sheet, false, false), None);
        assert_eq!(apply_action(&sheet, true, false).as_deref(), Some("create"));
        // Sheet keys: a field sends the actions itself, whatever the buttons say.
        sheet.sheet_keys.store(true, Ordering::Relaxed);
        assert_eq!(apply_action(&sheet, false, true).as_deref(), Some("apply"));
        assert_eq!(cancel_action(&sheet, true).as_deref(), Some("cancel"));
        assert_eq!(cancel_action(&sheet, false), None);
    }

    #[test]
    fn popup_keys_skip_separators_and_stop_at_the_ends() {
        let items = ["HD".to_owned(), "4K".into(), String::new(), "Custom".into()];
        assert_eq!(popup_step(&items, 0, true), 1);
        assert_eq!(popup_step(&items, 1, true), 3);
        assert_eq!(popup_step(&items, 3, true), 3);
        assert_eq!(popup_step(&items, 3, false), 1);
        assert_eq!(popup_step(&items, 0, false), 0);
        assert_eq!(popup_step(&items, items.len(), false), 3);
    }

    #[test]
    fn a_danger_note_rings_the_control_above_it() {
        let tokens = pm_shell::tokens();
        let danger = tokens.colors.danger;
        let mut sheet = Sheet::new("New Project", &tokens, false, ());
        sheet.text("name", "Name", "", false, true);
        sheet.note("Enter a name", "Enter a name", danger);
        sheet.pair("Size", [("width", "Width", "0"), ("height", "Height", "1080")], "", true);
        sheet.note("Sizes start at 1", "Sizes start at 1", danger);
        sheet.number("fps", "Frame Rate", "30", "fps", true);
        let status = sheet.note("Frames per second", "Frames per second", tokens.colors.muted);
        let marks = invalid_marks(&sheet, danger);
        assert_eq!(marks.keys().collect::<Vec<_>>(), ["height", "name", "width"]);
        // A description turned into an error (`OpenSheet::describe`) rings too,
        // and clears when it reads normally again.
        status.set_ink(danger);
        assert!(invalid_marks(&sheet, danger).contains_key("fps"));
        status.set_ink(tokens.colors.muted);
        assert!(!invalid_marks(&sheet, danger).contains_key("fps"));
        sheet.set_invalid("fps", Some(tokens.colors.warning));
        assert_eq!(invalid_marks(&sheet, danger)["fps"], tokens.colors.warning);
        sheet.set_invalid("fps", None);
        assert!(!invalid_marks(&sheet, danger).contains_key("fps"));
    }

    #[test]
    fn colours_round_trip_through_the_picker() {
        for rgb in [0x000000, 0xFFFFFF, 0x09090A, 0xFF3B30, 0x34C759, 0x007AFF, 0x123456, 0xFEDCBA] {
            assert_eq!(hsv_to_rgb(rgb_to_hsv(rgb)), rgb, "{rgb:06X}");
        }
        assert_eq!(rgb_to_hsv(0xFF0000), [0., 1., 1.]);
        assert_eq!(rgb_to_hsv(0x00FF00), [120., 1., 1.]);
        assert_eq!(rgb_to_hsv(0x0000FF), [240., 1., 1.]);
        assert_eq!(hsv_to_rgb([360., 1., 1.]), 0xFF0000);
        assert_eq!(hex(0x09090a), "#09090A");
        assert_eq!(crate::sheets::hex_colour(&hex(0xABCDEF)), Some(0xABCDEF));
    }

    #[test]
    fn picker_keys_nudge_within_range() {
        assert_eq!(nudge([10., 0.5, 0.5], "right", false), Some([10., 0.52, 0.5]));
        assert_eq!(nudge([10., 0.99, 0.5], "right", true), Some([10., 1., 0.5]));
        assert_eq!(nudge([10., 0.5, 0.01], "down", false), Some([10., 0.5, 0.]));
        assert_eq!(nudge([355., 0.5, 0.5], "pageup", true), Some([25., 0.5, 0.5]));
        assert_eq!(nudge([2., 0.5, 0.5], "pagedown", false), Some([357., 0.5, 0.5]));
        assert_eq!(nudge([2., 0.5, 0.5], "a", false), None);
    }

    #[test]
    fn a_sheet_hangs_centred_under_its_owner_toolbar() {
        let owner = Bounds::new(point(px(100.), px(50.)), size(px(1000.), px(700.)));
        assert_eq!(sheet_origin(Some(owner), 400., 40.), point(px(400.), px(90.)));
        assert_eq!(sheet_origin(None, 400., 40.), point(px(120.), px(120.)));
    }

    #[test]
    fn a_reserved_line_keeps_its_height() {
        let tokens = pm_shell::tokens();
        let layout = SheetLayout::resolve(&tokens, true);
        let mut sheet = Sheet::new("Expression", &tokens, true, ());
        sheet.editor("expression", "", "1 +", 7);
        let status = sheet.line_reserving("", "\n", tokens.typography.label.into(), tokens.colors.muted);
        let before = sheet_height(&sheet, &tokens, &layout);
        status.setStringValue("Unexpected end\nof input");
        assert_eq!(sheet_height(&sheet, &tokens, &layout), before);
    }
}
