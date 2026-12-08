//! Linux shell host seam.
//!
//! The macOS host is AppKit-backed. On Linux the same contract is kept, but
//! chrome actions are deterministic no-ops or state updates; GPUI owns the
//! window and portable controls provide the visible UI.

use crate::{keyboard::Resolver, transient::Choice, transient::ComposerPicker};
use gpui::{App, Window};
use pm_design::{Accessibility, Scheme, Tokens};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::Path,
    rc::Rc,
};

#[derive(Clone, Debug)]
pub struct Command {
    pub name: String,
    pub args: Vec<Value>,
    pub token: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuEntry {
    pub label: String,
    pub command: String,
    pub checked: bool,
    pub enabled: bool,
    pub children: Vec<MenuEntry>,
    pub header: bool,
    pub shortcut: Option<String>,
}
impl MenuEntry {
    pub fn item(label: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            command: command.into(),
            checked: false,
            enabled: true,
            children: vec![],
            header: false,
            shortcut: None,
        }
    }
    pub fn header(label: impl Into<String>) -> Self {
        Self {
            header: true,
            enabled: false,
            ..Self::item(label, "")
        }
    }
    pub fn submenu(label: impl Into<String>, children: Vec<MenuEntry>) -> Self {
        Self {
            enabled: !children.is_empty(),
            children,
            ..Self::item(label, "")
        }
    }
    pub fn separator() -> Self {
        Self::default()
    }
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }
}

/// Hears the index of the row picked in a menu (`None`: it closed).
pub type MenuPick = Box<dyn FnOnce(Option<usize>, &mut gpui::App)>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuState {
    pub panels: Vec<(String, String)>,
    pub palette_layers: crate::integration::Names,
    pub palette_effects: crate::integration::Names,
    pub open: Vec<String>,
    pub workspaces: Vec<(String, String, bool)>,
    pub workspace: String,
    pub sidebar: bool,
    pub inspector: bool,
    pub tool: String,
    pub disabled: std::collections::BTreeSet<String>,
    pub workspace_history: [bool; 2],
    pub transition_refusal: Option<String>,
    pub checked: std::collections::BTreeSet<String>,
    pub recent: Vec<(String, String)>,
}

/// Composition-flowchart rows shared with the app.
#[derive(Clone, Debug, PartialEq)]
pub enum FlowchartRow {
    Heading(String),
    Empty(String),
    Composition {
        id: String,
        name: String,
        current: bool,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentStatus {
    pub working: bool,
    pub attention: bool,
    pub unread: bool,
    pub failed: bool,
    pub stopped: bool,
    pub elapsed: Option<String>,
    pub background: usize,
    pub progress: Option<String>,
    pub additional_runs: usize,
    pub paused: bool,
    pub held: bool,
    pub undo_document: Option<u64>,
    pub undo_available: bool,
    pub undo_feedback: Option<&'static str>,
}
impl AgentStatus {
    pub const UNDOING: &'static str = "Undoing…";
    pub const UNDONE: &'static str = "Undone";
    pub fn tooltip(&self) -> String {
        if self.attention {
            "Agent needs your answer".into()
        } else if self.failed {
            "Agent run failed".into()
        } else if self.stopped && !self.working {
            "Agent run stopped".into()
        } else if self.unread {
            "Agent finished · unread reply".into()
        } else if self.working {
            self.elapsed
                .as_ref()
                .map_or("Agent is working".into(), |e| {
                    format!("Agent is working · {e}")
                })
        } else {
            "Ask the Agent".into()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskStatus {
    pub title: String,
    pub detail: String,
    pub progress: Option<f32>,
    pub finished: bool,
    pub cancel: Option<(String, String)>,
}
impl ExportActivity {
    pub(crate) fn title(self) -> String {
        match (self.percent, self.count) {
            (Some(percent), _) => format!("Exporting {percent}%"),
            (None, count) if count > 1 => format!("Exporting ({count})…"),
            (None, _) => "Exporting…".into(),
        }
    }

    pub(crate) fn tooltip(self) -> String {
        let progress = match self.percent {
            Some(percent) => format!("Exporting · {percent}%"),
            None => "Exporting…".into(),
        };
        let count = if self.count > 1 {
            format!(" · {} exports", self.count)
        } else {
            String::new()
        };
        format!("{progress}{count} — Click to view Export")
    }
}

impl TaskStatus {
    pub fn pill(&self) -> String {
        if self.finished {
            "Done".into()
        } else {
            self.progress
                .map(|p| format!("{}%", (p.clamp(0., 1.) * 100.).round() as u32))
                .unwrap_or_default()
        }
    }
    pub fn spoken(&self) -> String {
        if self.finished {
            "Tasks finished".into()
        } else if self.progress.is_some() {
            format!("{}, {}", self.title, self.pill())
        } else {
            self.title.clone()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportActivity {
    pub percent: Option<u8>,
    pub count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionToolbarMod {
    pub target: String,
    pub hidden: Option<bool>,
    pub label: Option<String>,
    pub icon: Option<String>,
    pub tooltip: Option<String>,
    pub badge: Option<String>,
    pub order: Option<i32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionAddMenuItem {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub section: Option<String>,
    pub tooltip: Option<String>,
    pub command: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionToolbarItem {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub tooltip: String,
    pub active: bool,
    pub badge: Option<String>,
    pub command: String,
    pub zone: String,
    pub order: i32,
    pub variant: String,
    pub disabled: bool,
    pub menu: Vec<ExtensionMenuItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionMenuItem {
    pub separator: bool,
    pub label: String,
    pub icon: Option<String>,
    pub key: Option<String>,
    pub checked: bool,
    pub disabled: bool,
    pub command: Option<String>,
    pub submenu: Vec<ExtensionMenuItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionMenuSection {
    pub menu_name: String,
    pub items: Vec<ExtensionMenuItem>,
}

pub const SHAPES: [(&str, &str, &str); 5] = [
    ("rectangle", "Rectangle", "rectangle"),
    ("ellipse", "Ellipse", "ellipse"),
    ("diamond", "Diamond", "diamond"),
    ("text", "Text", "text"),
    ("arrow", "Arrow", "arrow"),
];
pub const ADD: [(&str, &str); 6] = [
    ("import", "Import Media…"),
    ("", ""),
    ("newSolid", "New Solid"),
    ("newCamera", "New Camera"),
    ("newAdjustment", "New Adjustment Layer"),
    ("newNull", "New Null Object"),
];
pub const ADD_3D: [(&str, &str); 7] = [
    ("", ""),
    ("new3d:point", "Point Light"),
    ("new3d:sun", "Sun Light"),
    ("new3d:spot", "Spot Light"),
    ("new3d:area", "Area Light"),
    ("", ""),
    ("studio.addMenu", "Add 3D Object… (⇧A)"),
];
pub const PROJECT_MENU_RECENT: usize = 5;

/// Portable identity token for a native window. Linux window operations are
/// performed through GPUI, so this value carries only state needed by shell
/// callers; it deliberately implements the small methods the cross-platform
/// app layer reads (`isKeyWindow`, `title`, `attachedSheet`).
#[derive(Clone, Debug)]
pub struct NativeWindow {
    pub id: Rc<str>,
    xid: Option<u64>,
    title: Rc<RefCell<String>>,
    key: Rc<Cell<bool>>,
}
impl Default for NativeWindow {
    fn default() -> Self {
        Self::new("window")
    }
}
impl NativeWindow {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: Rc::from(id.into()),
            xid: None,
            title: Rc::new(RefCell::new("Powermove".into())),
            key: Rc::new(Cell::new(true)),
        }
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    /// The X11 window id when this token describes one. XDG portal requests
    /// use it to keep their chooser modal to the Powermove window.
    pub fn xid(&self) -> Option<u64> {
        self.xid
    }
    pub fn with_xid(mut self, xid: u64) -> Self {
        self.xid = Some(xid);
        self
    }
    #[allow(non_snake_case)]
    pub fn isKeyWindow(&self) -> bool {
        self.key.get()
    }
    #[allow(non_snake_case)]
    pub fn attachedSheet(&self) -> Option<NativeWindow> {
        None
    }
    #[allow(non_snake_case)]
    pub fn backingScaleFactor(&self) -> f64 {
        1.
    }
    #[allow(non_snake_case)]
    pub fn isVisible(&self) -> bool {
        true
    }
    #[allow(non_snake_case)]
    pub fn makeKeyAndOrderFront<T>(&self, _sender: Option<&T>) {
        self.key.set(true);
    }
    pub fn title(&self) -> String {
        self.title.borrow().clone()
    }
    pub fn set_title(&self, title: &str) {
        *self.title.borrow_mut() = title.into();
    }
    pub fn set_key(&self, key: bool) {
        self.key.set(key);
    }
    #[allow(non_snake_case)]
    pub fn makeKeyWindow(&self) {
        self.key.set(true);
    }
    #[allow(non_snake_case)]
    pub fn orderOut(&self, _sender: Option<&NativeWindow>) {
        self.key.set(false);
    }
    #[allow(non_snake_case)]
    pub fn parentWindow(&self) -> Option<std::sync::Arc<NativeWindow>> {
        None
    }
    #[allow(non_snake_case)]
    pub fn removeChildWindow(&self, _child: &NativeWindow) {}
    /// GPUI owns keyboard focus on Linux; there is no AppKit responder chain.
    #[allow(non_snake_case)]
    pub fn firstResponder(&self) -> Option<std::sync::Arc<NativeView>> {
        None
    }
    #[allow(non_snake_case)]
    pub fn makeFirstResponder(&self, _responder: Option<&NativeView>) -> bool {
        true
    }
}
impl PartialEq for NativeWindow {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for NativeWindow {}
impl From<&NativeWindow> for std::sync::Arc<NativeWindow> {
    fn from(window: &NativeWindow) -> Self {
        std::sync::Arc::new(window.clone())
    }
}

/// Portable stand-in for the GPUI-native view object exposed on macOS.
#[derive(Clone, Debug, Default)]
pub struct NativeView {
    layer: Option<ViewerLayer>,
}
impl NativeView {
    pub fn window(&self) -> Option<std::sync::Arc<NativeWindow>> {
        None
    }
    /// GPUI lays out the content view on Linux; the frame is read from the window.
    pub fn frame(&self) -> NativeFrame {
        NativeFrame::default()
    }
    pub fn layer(&self) -> Option<ViewerLayer> {
        self.layer.clone()
    }
    pub(crate) fn set_layer(&mut self, layer: ViewerLayer) {
        self.layer = Some(layer);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NativeSize {
    pub width: f64,
    pub height: f64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NativeFrame {
    pub origin: (f64, f64),
    pub size: NativeSize,
}

/// Linux rendering is GPUI/WGPU-backed; this token is the stable identity of
/// the viewer surface in APIs that pass Metal layers on macOS.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewerLayer {
    id: u64,
}
impl ViewerLayer {
    pub fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }
    pub fn id(&self) -> u64 {
        self.id
    }
}

/// Agent chooser rows and specification. This is a data contract even though
/// Linux uses the portable menu presentation rather than the AppKit chooser.
pub mod agent_chooser {
    use serde_json::Value;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Part {
        Harness,
        Heading,
        Model,
        Effort,
        Action,
        Status,
        Add,
    }
    impl Part {
        fn of(kind: &str) -> Option<Self> {
            Some(match kind {
                "harness" => Self::Harness,
                "heading" => Self::Heading,
                "model" => Self::Model,
                "effort" => Self::Effort,
                "action" => Self::Action,
                "status" => Self::Status,
                "add" => Self::Add,
                _ => return None,
            })
        }
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Row {
        pub part: Option<Part>,
        pub label: String,
        pub detail: String,
        pub icon: Option<String>,
        pub checked: bool,
        pub default: bool,
        pub disabled: bool,
        pub stays: bool,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum Menu {
        #[default]
        Models,
        Effort,
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Spec {
        pub rows: Vec<Row>,
        pub menu: Menu,
        pub usage: Vec<(String, String)>,
        pub placeholder: String,
    }
    impl Spec {
        pub fn from_request(input: &Value) -> Self {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            let rows = input["options"]
                .as_array()
                .map(|options| {
                    options
                        .iter()
                        .map(|o| Row {
                            part: o["kind"].as_str().and_then(Part::of),
                            label: text(&o["label"]),
                            detail: text(&o["detail"]),
                            icon: o["icon"].as_str().map(str::to_owned),
                            checked: o["checked"] == true,
                            default: o["default"] == true,
                            disabled: o["disabled"] == true,
                            stays: o["stays"] == true,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let usage = input["usage"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|f| {
                            Some((f[0].as_str()?.to_owned(), f[1].as_str()?.to_owned()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Self {
                rows,
                menu: if input["menu"] == "effort" {
                    Menu::Effort
                } else {
                    Menu::Models
                },
                usage,
                placeholder: text(&input["placeholder"]),
            }
        }
        pub fn listed(&self, query: &str) -> Vec<usize> {
            if self.menu == Menu::Effort {
                return self.of(Part::Effort).map(|(i, _)| i).collect();
            }
            let query = query.trim().to_lowercase();
            let mut out = vec![];
            let mut heading = None;
            for (i, row) in self.rows.iter().enumerate() {
                match row.part {
                    Some(Part::Heading) => {
                        heading = Some(i);
                        if row.disabled && query.is_empty() {
                            out.push(i);
                            heading = None;
                        }
                    }
                    Some(Part::Model)
                        if query.is_empty() || row.label.to_lowercase().contains(&query) =>
                    {
                        out.extend(heading.take());
                        out.push(i);
                    }
                    _ => {}
                }
            }
            out
        }
        pub fn numbered(&self, query: &str) -> Vec<usize> {
            if self.menu == Menu::Effort {
                return vec![];
            }
            self.listed(query)
                .into_iter()
                .filter(|&i| self.rows[i].part == Some(Part::Model) && !self.rows[i].disabled)
                .take(9)
                .collect()
        }
        pub fn keeps_place(&self, next: &Spec) -> bool {
            let harness = |spec: &Spec| {
                spec.of(Part::Harness)
                    .find(|(_, r)| r.checked)
                    .map(|(_, r)| r.label.clone())
            };
            harness(self).is_some() && harness(self) == harness(next)
        }
        fn of(&self, part: Part) -> impl Iterator<Item = (usize, &Row)> {
            self.rows
                .iter()
                .enumerate()
                .filter(move |(_, r)| r.part == Some(part))
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct NativePanelGeometry {
    pub bodies: Vec<(String, crate::layout::Rect)>,
    pub clips: Vec<(String, crate::layout::Rect)>,
    pub fades: Vec<(String, [f64; 2])>,
}

/// Portable popup token. Linux transient rows are GPUI-rendered by the app;
/// the shell keeps identity/state slots so the cross-platform host contract
/// can carry the palette and field menu as on macOS.
#[derive(Debug, Default)]
pub struct Popup {
    open: bool,
}
impl Popup {
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }
}

/// The command that asks a window's loop to deliver the keys let go.
pub const REPLAY_KEYS: &str = "shellLinuxReplayKeys";
/// The command that asks a window's loop to run its queued [`WindowOp`]s.
pub const WINDOW_OPS: &str = "shellLinuxWindowOps";
const CONTRIBUTED: &str = "contributed\u{1f}";

/// What a window is asked to do by code that has no GPUI window at hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowOp {
    Activate,
    Close,
    /// Draw again: the menu overlay changed.
    Refresh,
    Minimize,
    Zoom,
    FullScreen,
}

/// The keymap in use plus the menu bar's own keys, which Linux has no menu
/// bar to match.
fn linux_keymap(mut table: Vec<crate::keyboard::Binding>) -> Vec<crate::keyboard::Binding> {
    let fallbacks = crate::linux::keys::menu_fallbacks(&table);
    table.extend(fallbacks);
    table
}

pub struct Host {
    viewer_label: RefCell<String>,
    pub window: std::sync::Arc<NativeWindow>,
    pub gpui: NativeView,
    pub viewer_rect: Rc<Cell<Option<crate::layout::Rect>>>,
    pub viewer_split: Cell<u8>,
    pub viewer_tiles: Rc<RefCell<Vec<crate::layout::Rect>>>,
    pub viewer_corners: Cell<[bool; 2]>,
    pub splitter_focus: bool,
    pub keyboard_control_focus: Cell<bool>,
    pub keyboard_navigated: Cell<bool>,
    pub extension_toolbar_context: Cell<bool>,
    pub canvas_focus: Cell<bool>,
    pub viewer_crop: Rc<Cell<Option<[u32; 4]>>>,
    pub studio_flying: Rc<Cell<bool>>,
    pub tokens: Tokens,
    pub palette: Rc<RefCell<Popup>>,
    pub fields: Rc<RefCell<Popup>>,
    pub contributed_choices: Vec<Choice>,
    pub native_panels: Rc<RefCell<Vec<(String, crate::layout::Rect)>>>,
    pub native_panel_clips: Rc<RefCell<Vec<(String, crate::layout::Rect)>>>,
    pub native_panel_fades: Rc<RefCell<Vec<(String, [f64; 2])>>>,
    pub native_style: Option<Rc<dyn Fn(&Tokens)>>,
    pub native_pending: Option<Rc<dyn Fn() -> bool>>,
    pub native_present: Option<Rc<dyn Fn(f64, f64) -> bool>>,
    pub native_accessibility: Vec<NativeView>,
    /// The extension pages' pixels (WebKitGTK frames) the editor draws in
    /// their panel bodies and stage, and where their input goes.
    pub native_layers: Option<Rc<dyn Fn() -> Vec<pm_compat_host::PageLayer>>>,
    pub native_input: Option<Rc<dyn Fn(&pm_compat_host::PageInput) -> bool>>,
    native_images: RefCell<HashMap<u64, std::sync::Arc<gpui::RenderImage>>>,
    native_grab: Cell<bool>,
    pub restored_project: Option<(String, bool)>,
    pub restored_front: bool,
    pub restored_pages: Vec<String>,
    pub restored_name: Option<String>,
    layer: ViewerLayer,
    frame: Cell<[f64; 4]>,
    fullscreen: Cell<bool>,
    window_id: Cell<u64>,
    tab_index: Cell<usize>,
    tab_leader: Cell<Option<u64>>,
    pages: RefCell<(Vec<(String, String)>, Option<usize>)>,
    document: RefCell<(String, String)>,
    sender: async_channel::Sender<Command>,
    menu_state: RefCell<Option<MenuState>>,
    resolver: RefCell<Resolver>,
    releases: Rc<RefCell<HashMap<String, Command>>>,
    next_token: Cell<u64>,
    /// Presses the resolver still decides on, by token.
    key_events: RefCell<HashMap<u64, gpui::KeyDownEvent>>,
    /// Presses the resolver let go, waiting to reach the focused view.
    replays: RefCell<std::collections::VecDeque<(u64, gpui::KeyDownEvent)>>,
    window_ops: RefCell<Vec<WindowOp>>,
    pub(crate) overlay: RefCell<Option<crate::linux::menu_overlay::Overlay>>,
    /// Who hears the row picked in the open menu, and picks waiting for the
    /// window's command loop to deliver them.
    menu_pick: RefCell<Option<MenuPick>>,
    menu_picks: RefCell<Vec<(MenuPick, Option<usize>)>>,
    staged_native_panels: RefCell<Option<NativePanelGeometry>>,
    export_activity: Cell<Option<ExportActivity>>,
    agent_status: RefCell<AgentStatus>,
    agent_effect_frames: Rc<Cell<u64>>,
    agent_undo: RefCell<Option<(Option<u64>, u64)>>,
    task_status: RefCell<Option<TaskStatus>>,
    receiving_drops: Cell<usize>,
    extension_toolbar: RefCell<Vec<ExtensionToolbarItem>>,
    extension_toolbar_mods: RefCell<Vec<ExtensionToolbarMod>>,
    extension_add_items: RefCell<Vec<ExtensionAddMenuItem>>,
    panel_document_revision: Cell<u64>,
    flowchart_open: Cell<bool>,
    chooser: RefCell<Option<agent_chooser::Spec>>,
    menu_open: Cell<bool>,
    viewer_transform: RefCell<Option<([f64; 2], Option<f64>, [f64; 2])>>,
    viewer_raster: RefCell<Option<std::sync::Arc<gpui::RenderImage>>>,
    viewer_staged: RefCell<Option<std::sync::Arc<gpui::RenderImage>>>,
    viewer_deferred: Cell<bool>,
    viewer_retired: RefCell<Vec<std::sync::Arc<gpui::RenderImage>>>,
    viewer_raster_size: Cell<Option<(u32, u32)>>,
    viewer_overlay: crate::viewer_overlay::ViewerOverlay,
    /// The newest exported frame, copied into `viewer_gpu` at paint.
    viewer_shared: RefCell<Option<Box<dyn crate::viewer_share::SharedViewerFrame>>>,
    viewer_gpu: RefCell<crate::viewer_share::ViewerGpu>,
    /// Whether the viewer shows `viewer_gpu`'s texture rather than the raster.
    viewer_on_gpu: Cell<bool>,
    /// The window's device identity once painted (`Some(None)`: no import).
    viewer_share_identity: Cell<Option<Option<crate::viewer_share::DeviceIdentity>>>,
    viewer_share_failure: RefCell<Option<String>>,
    viewer_share_copied: Cell<u64>,
}

impl Host {
    pub fn install(
        window: &Window,
        tokens: Tokens,
    ) -> (Rc<RefCell<Self>>, async_channel::Receiver<Command>) {
        use raw_window_handle::HasWindowHandle;
        let (sender, receiver) = async_channel::unbounded();
        let layer = ViewerLayer::new();
        let mut gpui = NativeView::default();
        gpui.set_layer(layer.clone());
        // The identity token the app layer's `ns_window` derives for this same
        // GPUI window: sheets and dialogs find their owner by comparing it.
        // A synthetic id here never matches a real window, so every sheet
        // owner lookup silently failed.
        let native = {
            let raw = HasWindowHandle::window_handle(window).ok().map(|h| h.as_raw());
            let xid = match raw {
                Some(raw_window_handle::RawWindowHandle::Xlib(handle)) => Some(handle.window),
                Some(raw_window_handle::RawWindowHandle::Xcb(handle)) => {
                    Some(u64::from(handle.window.get()))
                }
                _ => None,
            };
            let id = raw
                .map(|r| format!("{r:?}"))
                .unwrap_or_else(|| format!("editor-{}", layer.id()));
            let native = NativeWindow::new(id);
            match xid {
                Some(xid) => native.with_xid(xid),
                None => native,
            }
        };
        let host = Self {
            viewer_label: RefCell::default(),
            window: std::sync::Arc::new(native),
            gpui,
            viewer_rect: Default::default(),
            viewer_split: Cell::new(1),
            viewer_tiles: Default::default(),
            viewer_corners: Cell::new([true, true]),
            splitter_focus: false,
            keyboard_control_focus: Default::default(),
            keyboard_navigated: Default::default(),
            extension_toolbar_context: Default::default(),
            canvas_focus: Cell::new(true),
            viewer_crop: Default::default(),
            studio_flying: Default::default(),
            tokens,
            palette: Default::default(),
            fields: Default::default(),
            contributed_choices: vec![],
            native_panels: Default::default(),
            native_panel_clips: Default::default(),
            native_panel_fades: Default::default(),
            native_style: None,
            native_pending: None,
            native_present: None,
            native_accessibility: vec![],
            native_layers: None,
            native_input: None,
            native_images: Default::default(),
            native_grab: Cell::new(false),
            restored_project: None,
            restored_front: false,
            restored_pages: vec![],
            restored_name: None,
            layer,
            frame: Cell::new([0., 0., 1440., 900.]),
            fullscreen: Cell::new(false),
            window_id: Cell::new(0),
            tab_index: Cell::new(0),
            tab_leader: Cell::new(None),
            pages: RefCell::new((vec![], None)),
            document: RefCell::new(("Untitled".into(), String::new())),
            sender,
            menu_state: RefCell::new(None),
            resolver: RefCell::new(Resolver::with(linux_keymap(crate::keymap::current()))),
            releases: Default::default(),
            next_token: Cell::new(0),
            key_events: Default::default(),
            replays: Default::default(),
            window_ops: Default::default(),
            overlay: Default::default(),
            menu_pick: RefCell::default(),
            menu_picks: RefCell::default(),
            staged_native_panels: RefCell::new(None),
            export_activity: Cell::new(None),
            agent_status: RefCell::new(AgentStatus::default()),
            agent_effect_frames: Rc::new(Cell::new(0)),
            agent_undo: RefCell::new(None),
            task_status: RefCell::new(None),
            receiving_drops: Cell::new(0),
            extension_toolbar: RefCell::new(vec![]),
            extension_toolbar_mods: RefCell::new(vec![]),
            extension_add_items: RefCell::new(vec![]),
            panel_document_revision: Cell::new(0),
            flowchart_open: Cell::new(false),
            chooser: RefCell::new(None),
            menu_open: Cell::new(false),
            viewer_transform: RefCell::new(None),
            viewer_raster: RefCell::new(None),
            viewer_staged: RefCell::new(None),
            viewer_deferred: Cell::new(false),
            viewer_retired: RefCell::new(Vec::new()),
            viewer_raster_size: Cell::new(None),
            viewer_overlay: Default::default(),
            viewer_shared: RefCell::new(None),
            viewer_gpu: RefCell::new(Default::default()),
            viewer_on_gpu: Cell::new(false),
            viewer_share_identity: Cell::new(None),
            viewer_share_failure: RefCell::new(None),
            viewer_share_copied: Cell::new(0),
        };
        (Rc::new(RefCell::new(host)), receiver)
    }

    pub fn smoke_validate(&self) {}
    pub fn focus_canvas(&mut self) {
        self.canvas_focus.set(true);
    }
    pub fn focus_toolbar(&self, _reverse: bool) -> bool {
        false
    }
    pub fn set_home_title(&self) {}
    pub fn shown_project_name(&self) -> Option<String> {
        let title = self.document.borrow().0.clone();
        (!title.is_empty()).then_some(title)
    }
    pub fn set_attention(&self, _on: bool) {}
    pub fn tab_shown(&self) -> bool {
        true
    }
    pub fn set_document_metadata(
        &self,
        title: &str,
        subtitle: &str,
        _edited: bool,
        _path: Option<&Path>,
    ) {
        *self.document.borrow_mut() = (title.into(), subtitle.into());
        self.window.set_title(title);
    }
    pub fn sync_tabs(&self) {}
    pub fn set_pages(&self, pages: Vec<(String, String)>, shown: Option<usize>) {
        *self.pages.borrow_mut() = (pages, shown);
    }
    pub fn shown_page(&self) -> Option<String> {
        let pages = self.pages.borrow();
        pages
            .1
            .and_then(|i| pages.0.get(i))
            .map(|page| page.0.clone())
    }
    pub fn set_home(&self, _home: bool) {}
    pub fn sidebar_width(&self) -> f32 {
        0.
    }
    pub fn review_resize(&self, _dw: f64, _dh: f64) {}
    pub fn review_popup(&self, _action: &str, _value: &str) {}
    pub fn review_tab(&self, _action: &str, _index: usize) {}
    pub fn view_tree(&self) -> String {
        String::new()
    }
    pub fn document_title(&self) -> (String, String) {
        self.document.borrow().clone()
    }
    pub fn update_tokens(&mut self, tokens: Tokens) {
        if let Some(style) = &self.native_style {
            style(&tokens);
        }
        self.tokens = tokens;
    }
    pub fn replayed(&mut self, token: u64) {
        let effects = self.resolver.borrow_mut().replayed(token);
        self.effects(effects);
    }
    /// A key press in this window. True: the shell keeps it (a command is
    /// deciding on it, or it waits its turn behind one); false: no shortcut
    /// takes it and it goes on to the focused view now.
    pub fn key_down(&mut self, event: &gpui::KeyDownEvent, field: bool) -> bool {
        let k = &event.keystroke;
        let mods = crate::linux::keys::Mods {
            control: k.modifiers.control,
            platform: k.modifiers.platform,
            alt: k.modifiers.alt,
            shift: k.modifiers.shift,
        };
        let chord = crate::linux::keys::chord(&k.key, mods, &self.resolver.borrow().bindings);
        let token = self.next_token.get() + 1;
        self.next_token.set(token);
        self.key_events.borrow_mut().insert(token, event.clone());
        let effects = self.resolver.borrow_mut().submit(crate::keyboard::Key {
            token,
            chord,
            field,
            repeat: event.is_held,
            up: false,
            compat: false,
        });
        self.effects(effects);
        let passes = self
            .replays
            .borrow()
            .front()
            .is_some_and(|(t, _)| *t == token);
        if passes {
            self.replays.borrow_mut().pop_front();
            self.replayed(token);
        }
        !passes
    }
    /// The key came up: the command waiting on its release goes now.
    pub fn key_up(&self, key: &str) {
        if let Some(command) = self.releases.borrow_mut().remove(key) {
            let _ = self.sender.try_send(command);
        }
    }
    /// The window stopped being key: a held key never comes up here.
    pub fn release_held_keys(&self) {
        for (_, command) in self.releases.borrow_mut().drain() {
            let _ = self.sender.try_send(command);
        }
    }
    /// The next press the resolver let go, for the window to deliver;
    /// [`Self::replayed`] follows its delivery.
    pub fn take_replay(&self) -> Option<(u64, gpui::KeyDownEvent)> {
        self.replays.borrow_mut().pop_front()
    }
    fn effects(&self, effects: Vec<crate::keyboard::Effect>) {
        use crate::keyboard::{Class, Effect};
        for effect in effects {
            match effect {
                Effect::Dispatch {
                    token,
                    command,
                    args,
                    class,
                } => {
                    crate::telemetry::command(&command, pm_telemetry::Via::Shortcut);
                    let _ = self.sender.try_send(Command {
                        name: command,
                        args,
                        token: Some(token),
                    });
                    if class == Class::NeverDeclines {
                        self.key_events.borrow_mut().remove(&token);
                    }
                }
                Effect::Replay(token) => match self.key_events.borrow_mut().remove(&token) {
                    Some(event) => {
                        self.replays.borrow_mut().push_back((token, event));
                        // The window's command loop delivers it.
                        let _ = self.sender.try_send(Command {
                            name: REPLAY_KEYS.into(),
                            args: vec![],
                            token: None,
                        });
                    }
                    None => {
                        let next = self.resolver.borrow_mut().replayed(token);
                        self.effects(next);
                    }
                },
                Effect::Consumed(token) => {
                    self.key_events.borrow_mut().remove(&token);
                }
            }
        }
    }
    /// An open menu's turn at a key press. True: the menu took it.
    pub fn menu_key(&mut self, keystroke: &gpui::Keystroke) -> bool {
        let m = keystroke.modifiers;
        let outcome = match &mut *self.overlay.borrow_mut() {
            Some(overlay) => overlay.key(
                &keystroke.key,
                keystroke.key_char.as_deref(),
                m.control || m.platform || m.alt,
            ),
            None => return false,
        };
        self.menu_outcome(outcome);
        true
    }
    /// Closes the open menu without a choice.
    pub fn close_menu(&self) {
        if self.overlay.borrow().is_some() {
            self.menu_outcome(crate::linux::menu_overlay::Outcome::Close);
        }
    }
    pub fn menu_shown(&self) -> bool {
        self.overlay.borrow().is_some()
    }
    pub(crate) fn menu_hover(&self, depth: usize, index: usize) -> bool {
        self.overlay
            .borrow_mut()
            .as_mut()
            .is_some_and(|o| o.hover(depth, index))
    }
    pub(crate) fn menu_click(
        &self,
        depth: usize,
        index: usize,
    ) -> Option<crate::linux::menu_overlay::Outcome> {
        self.overlay.borrow_mut().as_mut().map(|o| o.click(depth, index))
    }
    pub(crate) fn menu_outcome(&self, outcome: crate::linux::menu_overlay::Outcome) {
        use crate::linux::menu_overlay::Outcome;
        let closed = match outcome {
            Outcome::Changed => None,
            Outcome::Run { command, .. } if self.menu_pick.borrow().is_some() => {
                self.overlay.borrow_mut().take();
                self.picked(command.parse().ok());
                Some(None)
            }
            Outcome::Run { command, stays } => {
                let (name, args) = crate::menu::split_palette_command(&command);
                crate::telemetry::command(name, pm_telemetry::Via::Menu);
                let closed = if stays {
                    None
                } else {
                    self.overlay.borrow_mut().take().map(|o| o.completion)
                };
                match name {
                    crate::menu::QUIT_ACTION => self.send_command("quit", vec![]),
                    "performMiniaturize:" => self.window_op(WindowOp::Minimize),
                    "performZoom:" => self.window_op(WindowOp::Zoom),
                    "toggleFullScreen:" => self.window_op(WindowOp::FullScreen),
                    _ => self.send_command(name, args),
                }
                closed
            }
            Outcome::Close => self.overlay.borrow_mut().take().map(|o| {
                self.picked(None);
                if let Some(dismiss) = o.dismiss {
                    self.send_command(&dismiss, vec![]);
                }
                o.completion
            }),
        };
        if let Some(completion) = closed {
            self.menu_open.set(false);
            if let Some(name) = completion {
                self.send_command(&name, vec![]);
            }
        }
        self.window_op(WindowOp::Refresh);
    }
    fn picked(&self, index: Option<usize>) {
        if let Some(choose) = self.menu_pick.borrow_mut().take() {
            self.menu_picks.borrow_mut().push((choose, index));
        }
    }
    /// The answers of menus opened with [`Self::pick_menu`], for the window's
    /// command loop to deliver.
    pub(crate) fn take_menu_picks(&self) -> Vec<(MenuPick, Option<usize>)> {
        std::mem::take(&mut *self.menu_picks.borrow_mut())
    }
    /// Opens `items` as a menu at window point (`x`, `y`). Each item's
    /// command is the index `choose` hears when it is picked; `choose` hears
    /// `None` when the menu closes without a pick, as an AppKit menu's
    /// tracking returns.
    pub fn pick_menu(&self, items: &[MenuEntry], x: f32, y: f32, choose: MenuPick) {
        self.close_menu();
        if items.is_empty() {
            self.menu_picks.borrow_mut().push((choose, None));
            self.window_op(WindowOp::Refresh);
            return;
        }
        self.show_overlay(crate::linux::menu_overlay::Overlay::at(
            items.to_vec(),
            x,
            y,
            None,
        ));
        *self.menu_pick.borrow_mut() = Some(choose);
    }
    fn show_overlay(&self, overlay: crate::linux::menu_overlay::Overlay) {
        // A menu still up is closed first, as AppKit ends its tracking.
        self.close_menu();
        *self.overlay.borrow_mut() = Some(overlay);
        self.menu_open.set(true);
        self.window_op(WindowOp::Refresh);
    }
    /// Opens the main menu (File, Edit, …) as a menu at the window's corner.
    pub fn open_main_menu(&self) {
        let items = crate::linux::menu_overlay::main_menu(self.menu_state.borrow().as_ref());
        self.show_overlay(crate::linux::menu_overlay::Overlay::at(
            items,
            8.,
            self.toolbar_inset().max(8.),
            None,
        ));
    }
    /// Asks the window's command loop to run `op` (it has the GPUI window).
    pub fn window_op(&self, op: WindowOp) {
        self.window_ops.borrow_mut().push(op);
        let _ = self.sender.try_send(Command {
            name: WINDOW_OPS.into(),
            args: vec![],
            token: None,
        });
    }
    pub fn take_window_ops(&self) -> Vec<WindowOp> {
        std::mem::take(&mut *self.window_ops.borrow_mut())
    }
    pub fn window_id(&self) -> u64 {
        self.window_id.get()
    }
    pub fn flush_typing(_host: &Rc<RefCell<Self>>) {}
    pub(crate) fn shell_owns_history(&self) -> bool {
        false
    }
    pub fn resolve(&mut self, token: u64, handled: bool) {
        let effects = self.resolver.borrow_mut().resolve(token, handled);
        self.effects(effects);
    }
    pub fn viewer_transform(&mut self, dimensions: [f64; 2], zoom: Option<f64>, pan: [f64; 2]) {
        *self.viewer_transform.borrow_mut() = Some((dimensions, zoom, pan));
    }
    pub fn defer_viewer_raster(&mut self, active: bool) {
        self.viewer_deferred.set(active);
        if !active {
            self.reveal_viewer_raster();
        }
    }
    pub fn place_cached_viewer(&mut self) -> bool {
        self.viewer_raster.borrow().is_some() || self.viewer_on_gpu.get()
    }
    pub fn stage_viewer_raster<L>(&mut self, _layer: L) -> bool {
        if self.viewer_raster.borrow().is_some() || self.viewer_on_gpu.get() {
            self.viewer_deferred.set(true);
            true
        } else {
            false
        }
    }
    pub fn reveal_viewer_raster(&mut self) {
        self.viewer_deferred.set(false);
        if let Some(staged) = self.viewer_staged.borrow_mut().take() {
            self.viewer_on_gpu.set(false);
            self.viewer_gpu.borrow_mut().clear();
            if let Some(old) = self.viewer_raster.borrow_mut().replace(staged) {
                self.viewer_retired.borrow_mut().push(old);
            }
        }
    }
    /// Publishes a presented BGRA8 frame from the Linux Vulkan engine into the
    /// GPUI viewer aperture. If a zoom/pan transition is staged, holds the new
    /// raster until [`Self::reveal_viewer_raster`] promotes it.
    pub fn set_viewer_raster(&self, width: u32, height: u32, bgra8: Vec<u8>) {
        let Some(buffer) = image::RgbaImage::from_raw(width, height, bgra8) else {
            return;
        };
        let image = std::sync::Arc::new(gpui::RenderImage::new([image::Frame::new(buffer)]));
        self.viewer_raster_size.set(Some((width, height)));
        self.viewer_shared.borrow_mut().take();
        if self.viewer_deferred.get() {
            if let Some(old) = self.viewer_staged.borrow_mut().replace(image) {
                self.viewer_retired.borrow_mut().push(old);
            }
        } else {
            self.viewer_on_gpu.set(false);
            self.viewer_gpu.borrow_mut().clear();
            if let Some(old) = self.viewer_raster.borrow_mut().replace(image) {
                self.viewer_retired.borrow_mut().push(old);
            }
        }
    }
    /// Publishes a frame the engine exported in video memory. It is copied
    /// into the viewer's GPU texture at the next paint, unless a zoom/pan
    /// transition holds it until [`Self::reveal_viewer_raster`].
    pub fn set_viewer_shared_frame(&self, frame: Box<dyn crate::viewer_share::SharedViewerFrame>) {
        self.viewer_raster_size.set(Some((frame.width(), frame.height())));
        *self.viewer_shared.borrow_mut() = Some(frame);
    }
    /// The window's import capability, known after its first viewer paint:
    /// `Some(None)` when it cannot import video memory.
    pub fn viewer_share_identity(&self) -> Option<Option<crate::viewer_share::DeviceIdentity>> {
        self.viewer_share_identity.get()
    }
    /// Why importing a shared frame failed, once (the producer falls back).
    pub fn take_viewer_share_failure(&self) -> Option<String> {
        self.viewer_share_failure.borrow_mut().take()
    }
    /// GPU bytes copied out of shared frames since the last call.
    pub fn take_viewer_share_copied(&self) -> u64 {
        self.viewer_share_copied.take()
    }
    /// The viewer's GPU texture to paint, after copying in a pending shared
    /// frame; `None` while the raster is current.
    pub fn viewer_texture(&self, window: &gpui::Window) -> Option<std::sync::Arc<gpui::NativeTexture>> {
        if self.viewer_share_identity.get().is_none() {
            self.viewer_share_identity
                .set(Some(crate::viewer_share::ViewerGpu::identity(window)));
        }
        if !self.viewer_deferred.get()
            && let Some(frame) = self.viewer_shared.borrow_mut().take()
        {
            match self.viewer_gpu.borrow_mut().upload(window, frame) {
                Ok(bytes) => {
                    self.viewer_share_copied.set(self.viewer_share_copied.get() + bytes);
                    if !self.viewer_on_gpu.replace(true) {
                        let mut retired = self.viewer_retired.borrow_mut();
                        retired.extend(self.viewer_raster.borrow_mut().take());
                        retired.extend(self.viewer_staged.borrow_mut().take());
                    }
                }
                Err(reason) => {
                    *self.viewer_share_failure.borrow_mut() = Some(reason);
                }
            }
        }
        self.viewer_on_gpu
            .get()
            .then(|| self.viewer_gpu.borrow().texture())
            .flatten()
    }
    pub fn clear_viewer_raster(&self) {
        self.viewer_deferred.set(false);
        self.viewer_raster_size.set(None);
        self.viewer_shared.borrow_mut().take();
        self.viewer_on_gpu.set(false);
        self.viewer_gpu.borrow_mut().clear();
        let mut retired = self.viewer_retired.borrow_mut();
        if let Some(old) = self.viewer_raster.borrow_mut().take() {
            retired.push(old);
        }
        if let Some(old) = self.viewer_staged.borrow_mut().take() {
            retired.push(old);
        }
    }
    /// The outline, handles and agent glow painted with the viewer.
    pub fn viewer_overlay(&self) -> crate::viewer_overlay::ViewerOverlay {
        self.viewer_overlay.clone()
    }
    pub fn viewer_raster(&self) -> Option<std::sync::Arc<gpui::RenderImage>> {
        self.viewer_raster.borrow().clone()
    }
    pub fn take_retired_viewer_rasters(&self) -> Vec<std::sync::Arc<gpui::RenderImage>> {
        std::mem::take(&mut *self.viewer_retired.borrow_mut())
    }
    pub fn viewer_image_bounds(&self, slot: crate::layout::Rect) -> crate::layout::Rect {
        if let Some((dims, zoom, pan)) = *self.viewer_transform.borrow()
            && dims[0] > 0.
            && dims[1] > 0.
        {
            let scale = zoom
                .unwrap_or_else(|| (f64::from(slot.w) / dims[0]).min(f64::from(slot.h) / dims[1]));
            let w = (dims[0] * scale) as f32;
            let h = (dims[1] * scale) as f32;
            return crate::layout::Rect {
                x: slot.x + (slot.w - w) * 0.5 + pan[0] as f32,
                y: slot.y + (slot.h - h) * 0.5 + pan[1] as f32,
                w,
                h,
            };
        }
        if let Some((rw, rh)) = self.viewer_raster_size.get()
            && rw > 0
            && rh > 0
            && slot.w > 0.
            && slot.h > 0.
        {
            let scale = (slot.w / rw as f32).min(slot.h / rh as f32);
            let w = rw as f32 * scale;
            let h = rh as f32 * scale;
            return crate::layout::Rect {
                x: slot.x + (slot.w - w) * 0.5,
                y: slot.y + (slot.h - h) * 0.5,
                w,
                h,
            };
        }
        slot
    }
    pub fn viewer_zoom_limit(&self, dimensions: [f64; 2]) -> f64 {
        zoom_limit(dimensions, 2.)
    }
    pub fn add_bindings(&mut self, bindings: impl IntoIterator<Item = crate::keyboard::Binding>) {
        self.resolver.borrow_mut().bindings.extend(bindings);
    }
    /// Replaces the table in place: keys already waiting keep their turn.
    pub fn set_keymap(&mut self, table: Vec<crate::keyboard::Binding>) {
        let contributed: Vec<_> = self
            .resolver
            .borrow()
            .bindings
            .iter()
            .filter(|b| b.id.starts_with(CONTRIBUTED))
            .cloned()
            .collect();
        let mut table = linux_keymap(table);
        table.extend(contributed);
        self.resolver.borrow_mut().bindings = table;
    }
    pub fn record_next_key(&mut self, _on: bool) {}
    pub fn set_contributed_bindings(
        &mut self,
        owner: &str,
        bindings: impl IntoIterator<Item = crate::keyboard::Binding>,
    ) {
        let prefix = format!("{CONTRIBUTED}{owner}\u{1f}");
        let mut resolver = self.resolver.borrow_mut();
        resolver.bindings.retain(|b| !b.id.starts_with(&prefix));
        resolver.bindings.extend(bindings.into_iter().map(|mut b| {
            b.id = format!("{prefix}{}", b.id);
            b
        }));
    }
    pub fn viewer_layer(&self) -> ViewerLayer {
        self.layer.clone()
    }
    pub fn viewer_view(&self) -> NativeView {
        self.gpui.clone()
    }
    pub fn native_container(&self) -> NativeView {
        self.gpui.clone()
    }
    pub fn replace_viewer_layer<L>(&mut self, _layer: L) {}
    pub fn set_viewer_label(&self, label: &str) {
        *self.viewer_label.borrow_mut() = label.into();
    }
    /// What the viewer's accessibility node is called.
    pub fn viewer_label(&self) -> String {
        self.viewer_label.borrow().clone()
    }
    pub fn pointer(&self) -> (f32, f32) {
        (0., 0.)
    }
    pub fn toolbar_inset(&self) -> f32 {
        self.tokens.metrics.toolbar
    }
    pub fn sync_native_panels(&mut self) -> bool {
        if let Some(geometry) = self.staged_native_panels.borrow().clone() {
            *self.native_panels.borrow_mut() = geometry.bodies;
            *self.native_panel_clips.borrow_mut() = geometry.clips;
            *self.native_panel_fades.borrow_mut() = geometry.fades;
            return true;
        }
        false
    }
    pub fn frame(&self) -> [f64; 4] {
        self.frame.get()
    }
    pub fn persist_other_tabs(&self) {}
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen.get()
    }
    pub fn is_key(&self) -> bool {
        self.window.isKeyWindow()
    }
    pub fn set_window_id(&self, id: u64) {
        self.window_id.set(id);
    }
    pub fn page_ids(&self) -> Vec<String> {
        self.pages
            .borrow()
            .0
            .iter()
            .map(|page| page.0.clone())
            .collect()
    }
    pub fn tab_index(&self) -> usize {
        self.tab_index.get()
    }
    pub fn tab_leader(&self) -> Option<u64> {
        self.tab_leader.get()
    }
    pub fn apply_frame(&self, frame: [f64; 4], fullscreen: bool) {
        self.frame.set(frame);
        self.fullscreen.set(fullscreen);
    }
    pub fn cascade_from(&self, frame: [f64; 4]) {
        self.frame.set(frame);
    }
    pub fn join_tabs(&self, leader: u64) {
        self.tab_leader.set(Some(leader));
    }
    pub fn tab_info(&self) -> (usize, bool) {
        (self.tab_index.get(), true)
    }
    pub fn publish_menu_state(&self, state: &MenuState) {
        *self.menu_state.borrow_mut() = Some(state.clone());
    }
    pub fn select_shape(&self, _variant: &str) {}
    pub fn select_timeline_tool(&self, _tool: &str) {}
    pub fn review_tool_menu(&self, _segment: isize) {}
    pub fn select_tool(&self, _command: &str) {}
    pub fn open_palette(&mut self, state: &MenuState) {
        self.publish_menu_state(state);
        let choices =
            crate::linux::menu_overlay::palette_choices(state, &self.contributed_choices);
        self.show_overlay(crate::linux::menu_overlay::Overlay::choices(
            &choices,
            None,
            None,
            "Search commands",
        ));
    }
    pub fn context_menu(&self, items: &[MenuEntry], x: f32, y: f32) {
        self.context_menu_with_completion(items, x, y, None);
    }
    pub fn context_menu_with_completion(
        &self,
        items: &[MenuEntry],
        x: f32,
        y: f32,
        completion: Option<String>,
    ) {
        if items.is_empty() {
            if let Some(command) = completion {
                self.send_command(&command, vec![]);
            }
            return;
        }
        self.show_overlay(crate::linux::menu_overlay::Overlay::at(
            items.to_vec(),
            x,
            y,
            completion,
        ));
    }
    pub fn prompt_workspace_name(&self, _workspace: &str) {}
    pub fn edit_workspace_definition(&self, _json: &str) {}
    /// Sends `name` once when the key that sent the pending `token` comes up
    /// (or the window stops being key). False: the token has no key event.
    pub fn on_release(&self, token: u64, name: &str, args: Vec<Value>) -> bool {
        let Some(key) = self
            .key_events
            .borrow()
            .get(&token)
            .map(|e| e.keystroke.key.clone())
        else {
            return false;
        };
        self.releases.borrow_mut().insert(
            key,
            Command {
                name: name.into(),
                args,
                token: None,
            },
        );
        true
    }
    pub fn send_command(&self, name: &str, args: Vec<Value>) {
        let _ = self.sender.try_send(Command {
            name: name.into(),
            args,
            token: None,
        });
    }
    pub fn dismiss_transients(&self) {
        self.close_menu();
        self.menu_open.set(false);
        self.flowchart_open.set(false);
        *self.chooser.borrow_mut() = None;
    }
    pub fn popup(&mut self, _field: bool) {
        self.menu_open.set(true);
    }
    #[allow(clippy::too_many_arguments)]
    pub fn open_menu(
        &mut self,
        _owner: Option<std::sync::Arc<NativeWindow>>,
        choices: Vec<Choice>,
        anchor: Option<crate::layout::Rect>,
        _other_triggers: Vec<crate::layout::Rect>,
        _page: Option<usize>,
        dismiss: Option<String>,
        placeholder: &str,
        _composer: Option<(ComposerPicker, bool)>,
    ) {
        self.show_overlay(crate::linux::menu_overlay::Overlay::choices(
            &choices,
            anchor.map(|r| (r.x, r.y + r.h)),
            dismiss,
            placeholder,
        ));
    }
    pub fn update_menu(
        &mut self,
        choices: Vec<Choice>,
        _search: Option<bool>,
        dismiss: Option<String>,
    ) -> bool {
        let Some(overlay) = &mut *self.overlay.borrow_mut() else {
            return false;
        };
        if overlay.query.is_none() {
            return false;
        }
        overlay.set_choices(&choices);
        if dismiss.is_some() {
            overlay.dismiss = dismiss;
        }
        self.window_op(WindowOp::Refresh);
        true
    }
    pub fn open_add_menu(&mut self, choices: Vec<Choice>, anchor: Option<crate::layout::Rect>) {
        self.open_menu(None, choices, anchor, vec![], None, None, "Search", None);
    }
    pub fn set_model_picker_profile(&mut self, _profile: &Path) {}
    /// Commands the window system answers on macOS.
    pub fn system(&self, name: &str) -> bool {
        match name {
            "quit" => self.send_command("quit", vec![]),
            // Linux windows have no tab group: a tab is its window.
            "closeWindow" | "closeTab" => self.window_op(WindowOp::Close),
            _ => return false,
        }
        true
    }

    pub fn composition_canvas_focused(&self) -> bool {
        self.canvas_focus.get()
    }
    pub fn close_flowchart(&mut self) {
        self.flowchart_open.set(false);
    }
    pub fn flowchart_open(&self) -> bool {
        self.flowchart_open.get()
    }
    pub fn toggle_flowchart(&mut self, _rows: Vec<FlowchartRow>, _document: u64) -> bool {
        self.flowchart_open.set(!self.flowchart_open.get());
        true
    }
    pub fn set_export_progress(&mut self, activity: Option<ExportActivity>) {
        self.export_activity.set(activity);
    }
    pub fn set_agent_launcher(&mut self, _snapshot: crate::agent_launcher::Snapshot) {}
    pub fn set_agent_button_context(&self, _has_project: bool, _panel_visible: bool) {}
    pub fn set_extension_toolbar(&mut self, items: &[ExtensionToolbarItem]) {
        *self.extension_toolbar.borrow_mut() = items.to_vec();
    }
    pub fn set_extension_toolbar_mods(&mut self, mods: &[ExtensionToolbarMod]) {
        *self.extension_toolbar_mods.borrow_mut() = mods.to_vec();
    }
    pub fn set_extension_add_items(&mut self, entries: &[ExtensionAddMenuItem]) {
        *self.extension_add_items.borrow_mut() = entries.to_vec();
    }
    pub fn set_panel_document_revision(&mut self, revision: u64) {
        self.panel_document_revision.set(revision);
    }
    pub fn agent_effect_frames(&self) -> u64 {
        self.agent_effect_frames.get()
    }
    pub fn set_agent_status(&mut self, status: AgentStatus) {
        *self.agent_status.borrow_mut() = status;
        self.agent_effect_frames
            .set(self.agent_effect_frames.get() + 1);
    }
    pub fn begin_agent_undo(&mut self, document: Option<u64>) -> Option<u64> {
        let version = self.agent_effect_frames.get() + 1;
        self.agent_effect_frames.set(version);
        *self.agent_undo.borrow_mut() = Some((document, version));
        Some(version)
    }
    pub fn agent_undo_pending(&self, document: Option<u64>, version: u64) -> bool {
        *self.agent_undo.borrow() == Some((document, version))
    }
    pub fn finish_agent_undo(
        &mut self,
        document: Option<u64>,
        version: u64,
        title: &'static str,
        retry: bool,
    ) -> bool {
        if !self.agent_undo_pending(document, version) {
            return false;
        }
        *self.agent_undo.borrow_mut() = None;
        let mut status = self.agent_status.borrow_mut();
        status.undo_feedback = Some(title);
        status.undo_available = retry;
        true
    }
    pub fn set_task(&mut self, status: Option<TaskStatus>) {
        *self.task_status.borrow_mut() = status;
    }
    pub fn set_receiving_drops(&mut self, pending: usize) {
        self.receiving_drops.set(pending);
    }
    pub fn open_chooser<W>(
        &mut self,
        _owner: Option<W>,
        _anchor: crate::layout::Rect,
        spec: agent_chooser::Spec,
        _dismiss: Option<String>,
    ) {
        *self.chooser.borrow_mut() = Some(spec);
    }
    pub fn update_chooser(&mut self, spec: agent_chooser::Spec, _dismiss: Option<String>) -> bool {
        if self.chooser.borrow().is_none() {
            return false;
        }
        *self.chooser.borrow_mut() = Some(spec);
        true
    }
    pub(crate) fn stage_native_panels(&self, geometry: &NativePanelGeometry) {
        *self.staged_native_panels.borrow_mut() = Some(geometry.clone());
    }
}

pub fn native_color(rgb: u32) -> u32 {
    rgb
}
pub fn settings() -> Accessibility {
    crate::linux::accessibility::settings()
}
pub fn zoom_limit(dimensions: [f64; 2], backing: f64) -> f64 {
    8192. / dimensions[0].max(dimensions[1]).max(1.) / backing.max(1.)
}
/// The behind-window blur macOS's translucent windows stand on, where the
/// compositor offers one (Wayland's KDE blur protocol, which GPUI asks for).
/// X11 and other compositors keep the opaque ground: see-through without a
/// blur reads worse than solid.
pub fn window_backdrop(window: &Window, tokens: &Tokens) {
    if tokens.translucent() && compositor_blurs() {
        window.set_background_appearance(gpui::WindowBackgroundAppearance::Blurred);
    }
}
fn compositor_blurs() -> bool {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var("XDG_SESSION_TYPE").map_or(true, |s| s == "wayland");
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    wayland && desktop.split(':').any(|d| d.eq_ignore_ascii_case("KDE"))
}
pub fn resize_from_top(_window: &Window, _height: f32, _tallest: f32, _cx: &mut App) {}
pub fn popover_frame(_window: &Window, _tokens: &Tokens) {}
pub fn editor_frame() -> Option<[f64; 4]> {
    None
}
pub fn install_menus() {}
pub fn install_identity() {}
pub fn install_accent() -> bool {
    false
}
pub fn system_accent(_scheme: Scheme) -> Option<u32> {
    None
}
pub fn history_titles(_undo: Option<&str>, _redo: Option<&str>) {}
pub fn composer_passes<R>(_responder: &R, _name: &str) -> bool {
    false
}
pub fn flush_typing() {}
/// Sends `name` to the current editor exactly as its menu item would.
/// `name`, or `name/arg/arg…` for a command with string arguments.
pub fn send_menu_command(name: &str) {
    let mut parts = name.split('/');
    let name = parts.next().unwrap_or_default();
    if let Some(host) = crate::linux::hosts().last() {
        host.borrow()
            .send_command(name, parts.map(Value::from).collect());
    }
}
pub fn check_view3d(_on: &dyn Fn(&str, &str) -> bool) {}
pub fn editor_window_tabbing<W>(_window: &W) {}
pub fn apply_tabs_mode(tabs: bool) {
    crate::set_tabs_mode(tabs)
}
pub fn merge_all_windows<W>(_into: Option<&W>) {}
pub fn show_in_tab_group<W>(_window: &W) {}
fn host_of_window(window: &NativeWindow) -> Option<Rc<RefCell<Host>>> {
    crate::linux::hosts()
        .into_iter()
        .find(|h| h.try_borrow().is_ok_and(|h| *h.window == *window))
}
/// Asks `window` to close on the next turn of its command loop.
pub fn request_close(window: &NativeWindow) {
    if let Some(host) = host_of_window(window) {
        host.borrow().window_op(WindowOp::Close);
    }
}
/// The session id of the editor window used last.
pub fn front_window_id() -> Option<u64> {
    crate::linux::hosts()
        .iter()
        .rev()
        .filter_map(|h| h.try_borrow().ok().map(|h| h.window_id()))
        .find(|id| *id != 0)
}
/// The session ids of the open editor windows.
pub fn live_window_ids() -> Vec<u64> {
    crate::linux::hosts()
        .iter()
        .filter_map(|h| h.try_borrow().ok().map(|h| h.window_id()))
        .filter(|id| *id != 0)
        .collect()
}
pub fn window_shown<W>(_window: &W) -> bool {
    true
}
pub fn set_restore_arranging(_arranging: bool) {}
pub fn restore_arranging() -> bool {
    false
}
pub fn set_front_restoring(_id: Option<u64>) {}
pub fn front_restoring() -> Option<u64> {
    None
}
pub fn restore_tab_index<W>(_window: &W, _index: usize) {}
pub(crate) fn join_restored_tab(_leader: u64, _member: u64) {}
/// Brings the editor window with session id `id` to the front.
pub fn bring_session_window(id: u64) {
    for host in crate::linux::hosts() {
        if let Ok(h) = host.try_borrow()
            && h.window_id() == id
        {
            h.window_op(WindowOp::Activate);
        }
    }
}
/// Brings `window` to the front and gives it the keyboard.
pub fn bring_forward(window: &NativeWindow) {
    if let Some(host) = host_of_window(window) {
        host.borrow().window_op(WindowOp::Activate);
    }
}
pub fn quit_blocker_window() -> Option<(std::sync::Arc<NativeWindow>, std::sync::Arc<NativeWindow>)>
{
    None
}
pub fn set_extension_menus(_sections: &[ExtensionMenuSection]) {}
/// From now on Quit calls `hook` (the app's quit coordinator).
pub fn set_quit_hook(hook: impl Fn() + 'static) {
    crate::linux::set_quit_hook(hook)
}
pub fn accent_color() -> u32 {
    0x0a84ff
}
pub fn agent_menu_windows<W>(_window: &W) -> Vec<usize> {
    vec![]
}
pub fn project_menu_entries(current: &str, recent: &[(String, String)]) -> Vec<MenuEntry> {
    let mut items = vec![
        MenuEntry::item("Home", "projects"),
        MenuEntry::item("Open…", "open"),
        MenuEntry::item("New Project", "newProject"),
        MenuEntry::item("New Window", "newWindow"),
    ];
    let others: Vec<&(String, String)> = recent
        .iter()
        .filter(|(_, name)| name != current)
        .take(PROJECT_MENU_RECENT)
        .collect();
    if !others.is_empty() {
        items.push(MenuEntry::separator());
        items.push(MenuEntry {
            enabled: false,
            ..MenuEntry::item("Recent", "")
        });
        for (id, name) in others {
            items.push(MenuEntry::item(
                name.clone(),
                format!("openRecentProject:{id}"),
            ));
        }
    }
    items.extend([
        MenuEntry::separator(),
        MenuEntry::item("Rename Project…", "renameProject"),
        MenuEntry::item("Show in Finder", "revealProject"),
        MenuEntry::separator(),
        MenuEntry::item("Close Project", "closeProject"),
    ]);
    items
}

#[doc(hidden)]
pub fn capture_agent_picker(
    _tokens: &Tokens,
    _input: &Value,
    _owner: crate::layout::Rect,
    _anchor: crate::layout::Rect,
    _query: &str,
) -> Option<(Vec<u8>, crate::layout::Rect, Vec<String>)> {
    None
}
pub fn opens_in_place(command: &str) -> bool {
    matches!(command, "palette" | "openProject" | "newProject")
}
pub fn document_subtitle(edited: bool, saving: bool) -> &'static str {
    if saving {
        "Saving…"
    } else if edited {
        "Edited"
    } else {
        ""
    }
}
pub fn check_palette_typing() {}
pub fn viewer_preference(_key: &str, default: bool) -> bool {
    default
}
pub fn set_viewer_preference(_key: &str, _value: bool) {}

/// Viewer-slot compositing hooks. Linux draws the viewer through GPUI, so
/// clipping, rounding and visibility are scene operations rather than native
/// layer mutations.
pub mod viewer_slot {
    pub fn clip<V, L>(_view: &V, _layer: &L, _ground: u32) {}
    pub fn round<V>(_view: &V, _corners: [f64; 2]) {}
    pub fn show<V, L>(_view: &V, _layer: &L, _shown: bool) {}
}

/// The viewer rectangle and crop window, in the array form used by Linux's
/// portable renderer: `[x, y, width, height]`.
pub fn viewer_window(
    slot: [f64; 2],
    canvas: [f64; 2],
    _scale: f64,
    pan: [f64; 2],
) -> ([f64; 4], Option<[u32; 4]>) {
    let x = (slot[0] - canvas[0]) / 2. + pan[0];
    let y = (slot[1] - canvas[1]) / 2. + pan[1];
    let visible = canvas[0] <= slot[0] && canvas[1] <= slot[1];
    (
        [x, y, canvas[0], canvas[1]],
        (!visible).then(|| {
            let left = (-x).max(0.) as u32;
            let top = (-y).max(0.) as u32;
            let width = (canvas[0] as u32).saturating_sub(left).max(1);
            let height = (canvas[1] as u32).saturating_sub(top).max(1);
            [left, top, width, height]
        }),
    )
}

fn page_modifiers(m: &gpui::Modifiers) -> pm_compat_host::Modifiers {
    pm_compat_host::Modifiers {
        shift: m.shift,
        control: m.control,
        alt: m.alt,
        platform: m.platform,
    }
}
fn page_button(button: gpui::MouseButton) -> u32 {
    match button {
        gpui::MouseButton::Middle => 2,
        gpui::MouseButton::Right => 3,
        _ => 1,
    }
}
fn page_rect(r: &pm_compat_host::Rect) -> gpui::Bounds<gpui::Pixels> {
    gpui::Bounds::new(
        gpui::point(gpui::px(r.x as f32), gpui::px(r.y as f32)),
        gpui::size(gpui::px(r.w as f32), gpui::px(r.h as f32)),
    )
}

impl Host {
    /// Hitboxes over the extension pages' clips, so a page only takes the
    /// pointer where no GPUI view above it does. Call in prepaint.
    pub fn native_page_hitboxes(
        host: &Rc<RefCell<Self>>,
        window: &mut Window,
    ) -> Vec<(gpui::Hitbox, pm_compat_host::PageCursor)> {
        let layers = host.borrow().native_layers.clone();
        let Some(layers) = layers else {
            return vec![];
        };
        layers()
            .iter()
            .flat_map(|layer| layer.clips.iter().map(move |clip| (*clip, layer.cursor)))
            .map(|(clip, cursor)| {
                (
                    window.insert_hitbox(page_rect(&clip), gpui::HitboxBehavior::Normal),
                    cursor,
                )
            })
            .collect()
    }

    /// Presents the extension pages for this frame's panel geometry, paints
    /// their latest WebKit frames into their clips over the panels' ground,
    /// and routes pointer input over them to the pages. Call in paint.
    pub(crate) fn paint_native_pages(
        host: &Rc<RefCell<Self>>,
        window: &mut Window,
        panels: &NativePanelGeometry,
        viewport: (f32, f32),
        hitboxes: Vec<(gpui::Hitbox, pm_compat_host::PageCursor)>,
    ) {
        use gpui::*;
        host.borrow().stage_native_panels(panels);
        host.borrow_mut().sync_native_panels();
        let present = host.borrow().native_present.clone();
        if let Some(present) = present {
            present(viewport.0 as f64, viewport.1 as f64);
        }
        let layers = host
            .borrow()
            .native_layers
            .clone()
            .map(|f| f())
            .unwrap_or_default();
        let mut images = std::mem::take(&mut *host.borrow().native_images.borrow_mut());
        let mut kept = HashMap::new();
        for layer in &layers {
            let serial = layer.image.serial;
            let image = images.remove(&serial).or_else(|| {
                let buffer = image::RgbaImage::from_raw(
                    layer.image.width,
                    layer.image.height,
                    layer.image.bgra.to_vec(),
                )?;
                Some(std::sync::Arc::new(RenderImage::new([image::Frame::new(
                    buffer,
                )])))
            });
            let Some(image) = image else { continue };
            let bounds = page_rect(&pm_compat_host::Rect::new(
                layer.origin[0],
                layer.origin[1],
                layer.size[0],
                layer.size[1],
            ));
            for clip in &layer.clips {
                let clip_bounds = page_rect(clip);
                let bottom = clip.y + clip.h >= layer.origin[1] + layer.size[1] - 0.5;
                let r = px(if bottom { layer.radius as f32 } else { 0. });
                let corners = Corners {
                    top_left: px(0.),
                    top_right: px(0.),
                    bottom_left: r,
                    bottom_right: r,
                };
                if let Some([red, green, blue, alpha]) = layer.fill {
                    window.paint_quad(
                        PaintQuad::new(clip_bounds)
                            .corner_radii(corners)
                            .background(gpui::Rgba::new(
                                red as f32,
                                green as f32,
                                blue as f32,
                                alpha as f32,
                            )),
                    );
                }
                window.with_content_mask(
                    Some(ContentMask {
                        bounds: clip_bounds,
                        ..Default::default()
                    }),
                    |window| {
                        let _ = window.paint_image(
                            bounds,
                            bounds,
                            corners,
                            0.,
                            image.clone(),
                            0,
                            false,
                        );
                    },
                );
            }
            kept.insert(serial, image);
        }
        for (_, old) in images {
            let _ = window.drop_image(old);
        }
        *host.borrow().native_images.borrow_mut() = kept;
        for (hitbox, cursor) in &hitboxes {
            let style = match cursor {
                pm_compat_host::PageCursor::Pointer => CursorStyle::PointingHand,
                pm_compat_host::PageCursor::Text => CursorStyle::IBeam,
                pm_compat_host::PageCursor::Arrow => CursorStyle::Arrow,
            };
            window.set_cursor_style(style, hitbox);
        }
        let Some(input) = host.borrow().native_input.clone() else {
            return;
        };
        let hitboxes: Rc<Vec<Hitbox>> = Rc::new(hitboxes.into_iter().map(|(h, _)| h).collect());
        let over =
            |hitboxes: &[Hitbox], window: &Window| hitboxes.iter().any(|h| h.is_hovered(window));
        let grab = Rc::downgrade(host);
        let (send, boxes) = (input.clone(), hitboxes.clone());
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let inside = over(&boxes, window);
            let page = pm_compat_host::PageInput::Down {
                x: f32::from(e.position.x) as f64,
                y: f32::from(e.position.y) as f64,
                button: page_button(e.button),
                clicks: e.click_count as u32,
                modifiers: page_modifiers(&e.modifiers),
            };
            // Outside every page this only releases a page's keyboard.
            if send(&page) && inside {
                if let Some(host) = grab.upgrade() {
                    host.borrow().native_grab.set(true);
                }
                cx.stop_propagation();
            }
        });
        let grab = Rc::downgrade(host);
        let send = input.clone();
        window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
            let Some(host) = grab.upgrade() else { return };
            if phase != DispatchPhase::Capture || !host.borrow().native_grab.replace(false) {
                return;
            }
            send(&pm_compat_host::PageInput::Up {
                x: f32::from(e.position.x) as f64,
                y: f32::from(e.position.y) as f64,
                button: page_button(e.button),
                modifiers: page_modifiers(&e.modifiers),
            });
            cx.stop_propagation();
        });
        let grab = Rc::downgrade(host);
        let (send, boxes) = (input.clone(), hitboxes.clone());
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let held = grab.upgrade().is_some_and(|h| h.borrow().native_grab.get());
            let buttons = match e.pressed_button {
                Some(MouseButton::Left) => 1,
                Some(MouseButton::Middle) => 2,
                Some(MouseButton::Right) => 4,
                _ => 0,
            };
            let (x, y) = (
                f32::from(e.position.x) as f64,
                f32::from(e.position.y) as f64,
            );
            let inside = over(&boxes, window);
            // Off the pages a move still tells the page under it the pointer left.
            let (x, y) = if inside || held { (x, y) } else { (-1e6, -1e6) };
            send(&pm_compat_host::PageInput::Move {
                x,
                y,
                buttons,
                modifiers: page_modifiers(&e.modifiers),
            });
            if held {
                cx.stop_propagation();
            }
        });
        let (send, boxes) = (input, hitboxes);
        window.on_mouse_event(move |e: &ScrollWheelEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !over(&boxes, window) {
                return;
            }
            let (dx, dy) = match e.delta {
                ScrollDelta::Pixels(p) => {
                    (-f32::from(p.x) as f64 / 40., -f32::from(p.y) as f64 / 40.)
                }
                ScrollDelta::Lines(l) => (-l.x as f64, -l.y as f64),
            };
            let page = pm_compat_host::PageInput::Scroll {
                x: f32::from(e.position.x) as f64,
                y: f32::from(e.position.y) as f64,
                dx,
                dy,
                modifiers: page_modifiers(&e.modifiers),
            };
            if send(&page) {
                cx.stop_propagation();
            }
        });
    }

    /// A key for the extension page holding the keyboard; `true` when the
    /// page took it (the editor's own bindings then do not see it).
    pub fn forward_native_key(&self, down: bool, keystroke: &gpui::Keystroke) -> bool {
        let Some(input) = &self.native_input else {
            return false;
        };
        input(&pm_compat_host::PageInput::Key {
            down,
            key: keystroke.key.clone(),
            text: keystroke.key_char.clone(),
            modifiers: page_modifiers(&keystroke.modifiers),
        })
    }
}
