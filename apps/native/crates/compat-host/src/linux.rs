//! Linux presentation host for V8-owned DOM panels: WebKitGTK documents in
//! offscreen windows on the app's main thread. The protocol, channel, Store
//! policy and per-panel renderers are the macOS host's (`mac.rs`); where AppKit
//! puts a WKWebView below GPUI, this host hands the shell each page's pixels
//! ([`LinuxDomHost::layers`]) and takes its pointer and keys
//! ([`LinuxDomHost::dispatch_input`]). GLib work runs in [`pump`].
use crate::{
    CanvasFrame, CaptureTicket, DomPanelHost, Error, Generation, HostEvent, PageCursor, PageFace,
    PageInput, PanelId, PanelSlot, PanelSpec, Rect, Result, SyncHandler, Trust,
    canvas::CanvasResources,
    contract::Panels,
    panel_document::PanelDocument,
    panel_renderers::{CanvasCache, PanelFeedback, PanelPageEvents, WarmPanels},
    transport::{self, Channel, MAX_MESSAGE_BYTES},
};
use gtk::{cairo, gdk, gio, glib, prelude::*};
use javascriptcore::ValueExt as _;
use pm_remote_dom::protocol::Batch;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Read,
    rc::{Rc, Weak},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use webkit2gtk::{
    CacheModel, ContextMenu, FileChooserRequestExt, HardwareAccelerationPolicy, HitTestResult,
    HitTestResultExt, NavigationPolicyDecision, NavigationPolicyDecisionExt, PermissionRequestExt,
    PolicyDecision, PolicyDecisionExt, PolicyDecisionType, ResponsePolicyDecision,
    ResponsePolicyDecisionExt, ScriptDialog, ScriptDialogType, SecurityManagerExt, Settings,
    SettingsExt, SnapshotOptions, SnapshotRegion, URIRequestExt, URISchemeRequest,
    URISchemeRequestExt, URISchemeResponse, URISchemeResponseExt, WebContext, WebContextExt,
    WebProcessTerminationReason, WebView, WebViewExt,
};

/// A deferred platform-window call. Linux shows modal sheets as GTK windows;
/// the gate keeps one policy boundary with the app's own dialogs.
pub type SheetCall = Box<dyn FnOnce()>;
#[derive(Clone, Copy)]
pub struct SheetGate {
    pub begin: fn(*mut std::ffi::c_void, *mut std::ffi::c_void, SheetCall, SheetCall) -> bool,
    pub forget: fn(*mut std::ffi::c_void),
}
static SHEET_GATE: Mutex<Option<SheetGate>> = Mutex::new(None);
pub fn set_sheet_gate(gate: SheetGate) {
    *SHEET_GATE.lock().unwrap() = Some(gate);
}

const SCHEME: &str = "pmcompat";
/// Shortest gap between two frame snapshots of one page, and how long a
/// change keeps refreshing (transitions, late layout, image decode).
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const FRAME_SETTLE: Duration = Duration::from_millis(400);
/// How long a page's web process may stop answering before it is ended.
const HUNG_PROCESS: Duration = Duration::from_secs(10);
/// How many times a capture snapshots again while a resize lands.
const CAPTURE_RETRIES: u32 = 60;

thread_local! {
    static GTK: Cell<Option<bool>> = const { Cell::new(None) };
    static SANDBOX: Cell<Option<bool>> = const { Cell::new(None) };
    static ROUTES: RefCell<BTreeMap<String, Weak<Shared>>> = RefCell::default();
}

/// GTK on this (the app's main) thread. The app keeps its own locale.
pub(crate) fn gtk_available() -> bool {
    GTK.with(|ready| {
        if let Some(ready) = ready.get() {
            return ready;
        }
        gtk::disable_setlocale();
        let ok = gtk::init().is_ok();
        ready.set(Some(ok));
        ok
    })
}

/// Runs pending GLib/WebKit work on the main thread: page channel requests,
/// script and snapshot completions, and frame refreshes. Call often (every
/// few milliseconds) while any host lives; never while a host is borrowed
/// mutably by the caller. `true` when anything ran.
pub fn pump() -> bool {
    if GTK.with(Cell::get) != Some(true) {
        return false;
    }
    let context = glib::MainContext::default();
    let mut worked = false;
    for _ in 0..256 {
        if !context.iteration(false) {
            break;
        }
        worked = true;
    }
    let live: Vec<Rc<Shared>> = ROUTES.with_borrow_mut(|routes| {
        routes.retain(|_, page| page.strong_count() > 0);
        routes.values().filter_map(Weak::upgrade).collect()
    });
    for page in live {
        page.check_responsive();
        worked |= page.refresh_frame();
    }
    worked
}

/// WebKit's bubblewrap sandbox for page processes, where it can run: an
/// unprivileged user namespace and xdg-dbus-proxy. `PM_WEBKIT_SANDBOX=0|1`
/// overrides the probe.
fn sandbox_available() -> bool {
    SANDBOX.with(|cached| {
        if let Some(on) = cached.get() {
            return on;
        }
        let on = match std::env::var("PM_WEBKIT_SANDBOX").as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            _ => {
                let found = |name: &str| {
                    std::env::var_os("PATH").is_some_and(|path| {
                        std::env::split_paths(&path).any(|dir| dir.join(name).is_file())
                    })
                };
                found("xdg-dbus-proxy")
                    && std::process::Command::new("bwrap")
                        .args(["--unshare-all", "--ro-bind", "/", "/", "true"])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success())
            }
        };
        cached.set(Some(on));
        on
    })
}

/// A page process context: one nonpersistent website data manager, the host
/// channel scheme and no downloads.
fn new_context() -> WebContext {
    let context = WebContext::new_ephemeral();
    if let Some(security) = context.security_manager() {
        security.register_uri_scheme_as_cors_enabled(SCHEME);
        security.register_uri_scheme_as_secure(SCHEME);
    }
    context.register_uri_scheme(SCHEME, route_scheme);
    context.connect_download_started(|_, download| {
        use webkit2gtk::DownloadExt;
        download.cancel()
    });
    context.set_cache_model(CacheModel::DocumentViewer);
    if sandbox_available() {
        context.set_sandbox_enabled(true);
    }
    context
}

/// Registry preserving the macOS host's ownership semantics: trusted pages
/// get a fresh nonpersistent store each; a Store extension keeps one
/// distinct store per profile identity while this registry lives.
#[derive(Default)]
pub struct StoreDataStores {
    stores: BTreeMap<String, (String, WebContext)>,
}
impl StoreDataStores {
    fn get_for(
        &mut self,
        trust: &Trust,
        identity: Option<&pm_store_host::identity::DataStoreIdentity>,
    ) -> Result<(String, WebContext)> {
        if !gtk_available() {
            return Err(Error::Unsupported("compat_gui_session_unavailable"));
        }
        Ok(match trust {
            Trust::Trusted => (String::new(), new_context()),
            Trust::Store { extension, .. } => self
                .stores
                .entry(
                    identity
                        .map(|id| format!("profile:{}", id.key))
                        .unwrap_or_else(|| format!("legacy:{extension}")),
                )
                .or_insert_with_key(|key| (key.clone(), new_context()))
                .clone(),
        })
    }
}

/// Detached panel bitmaps are each renderer's last frame on Linux; the cache
/// object keeps the shell's ownership flow.
#[derive(Clone, Default)]
pub struct PanelSnapshotCache;

static IMAGE_SERIAL: AtomicU64 = AtomicU64::new(1);

/// One page frame: straight-alpha BGRA rows, `width × height` device pixels
/// at `scale` pixels per point. `serial` is unique per distinct frame.
#[derive(Clone, Debug)]
pub struct LinuxPanelImage {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub serial: u64,
    pub bgra: Arc<[u8]>,
}
impl LinuxPanelImage {
    fn from_surface(surface: cairo::Surface, scale: f64) -> Option<Self> {
        // GDK's window scale (`GDK_SCALE`) multiplies the surface's pixels.
        let (device, _) = surface.device_scale();
        let scale = scale
            * if device.is_finite() && device > 0. {
                device
            } else {
                1.
            };
        let image = cairo::ImageSurface::try_from(surface).ok()?;
        image.flush();
        let format = image.format();
        let (width, height, stride) = (
            image.width().max(0) as usize,
            image.height().max(0) as usize,
            image.stride().max(0) as usize,
        );
        if width == 0 || height == 0 {
            return None;
        }
        let opaque = format == cairo::Format::Rgb24;
        if !opaque && format != cairo::Format::ARgb32 {
            return None;
        }
        let data = image.take_data().ok()?;
        let mut bgra = Vec::with_capacity(width * height * 4);
        for row in data.chunks(stride).take(height) {
            for px in row[..width * 4].chunks_exact(4) {
                let a = if opaque { 255 } else { px[3] };
                // Cairo is premultiplied; GPUI and PNG want straight alpha.
                let un = |c: u8| match a {
                    0 => 0,
                    255 => c,
                    a => ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8,
                };
                bgra.extend_from_slice(&[un(px[0]), un(px[1]), un(px[2]), a]);
            }
        }
        Some(Self {
            width: width as u32,
            height: height as u32,
            scale,
            serial: IMAGE_SERIAL.fetch_add(1, Ordering::Relaxed),
            bgra: bgra.into(),
        })
    }
    /// The pixels inside `rect` (points from the image's top left).
    pub fn crop(&self, rect: Rect) -> Option<Self> {
        let s = self.scale;
        let x0 = ((rect.x * s).round().max(0.) as u32).min(self.width);
        let y0 = ((rect.y * s).round().max(0.) as u32).min(self.height);
        let x1 = (((rect.x + rect.w) * s).round().max(0.) as u32).min(self.width);
        let y1 = (((rect.y + rect.h) * s).round().max(0.) as u32).min(self.height);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let (w, h) = (x1 - x0, y1 - y0);
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in y0..y1 {
            let start = ((y * self.width + x0) * 4) as usize;
            out.extend_from_slice(&self.bgra[start..start + (w * 4) as usize]);
        }
        Some(Self {
            width: w,
            height: h,
            scale: s,
            serial: IMAGE_SERIAL.fetch_add(1, Ordering::Relaxed),
            bgra: out.into(),
        })
    }
    /// RGBA at a point (points from the image's top left).
    pub fn rgba_at(&self, x: f64, y: f64) -> Option<[u8; 4]> {
        let (px, py) = ((x * self.scale).floor(), (y * self.scale).floor());
        if px < 0. || py < 0. || px >= self.width as f64 || py >= self.height as f64 {
            return None;
        }
        let i = ((py as u32 * self.width + px as u32) * 4) as usize;
        let p = &self.bgra[i..i + 4];
        Some([p[2], p[1], p[0], p[3]])
    }
    pub fn png(&self) -> Result<Vec<u8>> {
        let mut rgba = Vec::with_capacity(self.bgra.len());
        for p in self.bgra.chunks_exact(4) {
            rgba.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .and_then(|mut w| w.write_image_data(&rgba))
            .map_err(|_| Error::Unsupported("WebKit PNG encoding failed"))?;
        Ok(out)
    }
}

/// A page's pixels for the shell to draw: `image` with its top left at
/// `origin` (window points), shown only inside `clips`, over `fill` (sRGB
/// 0–1) where set. Bottom corners round by `radius` when a clip reaches the
/// layer's bottom.
#[derive(Clone, Debug)]
pub struct PageLayer {
    pub panel: Option<String>,
    pub image: LinuxPanelImage,
    pub origin: [f64; 2],
    pub size: [f64; 2],
    pub clips: Vec<Rect>,
    pub fill: Option<[f64; 4]>,
    pub radius: f64,
    pub cursor: PageCursor,
}

/// Events a page fires by itself while it is off screen, not input.
fn passes_detached(event: &str) -> bool {
    matches!(
        event,
        "focus"
            | "blur"
            | "focusin"
            | "focusout"
            | "selectionchange"
            | "scroll"
            | "visibilitychange"
            | "pagehide"
            | "pageshow"
            | "resize"
    )
}

fn reply_bytes(request: &URISchemeRequest, bytes: &[u8], mime: &str) {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(bytes));
    let response = URISchemeResponse::new(&stream, bytes.len() as i64);
    response.set_content_type(mime);
    let headers = soup::MessageHeaders::new(soup::MessageHeadersType::Response);
    headers.append("Access-Control-Allow-Origin", "*");
    headers.append("Cache-Control", "no-store");
    response.set_http_headers(headers);
    request.finish_with_response(&response);
}
fn reply(request: &URISchemeRequest, value: &Value) {
    reply_bytes(
        request,
        &serde_json::to_vec(value).expect("JSON value"),
        "application/json",
    );
}
fn fail(request: &URISchemeRequest) {
    request.finish_error(&mut glib::Error::new(
        gio::IOErrorEnum::Failed,
        "PMCompatChannel",
    ));
}

/// Every page's channel requests arrive here; the capability in the path
/// names the page, and its channel checks the rest of the URL.
fn route_scheme(request: &URISchemeRequest) {
    let token = request.uri().and_then(|uri| {
        url::Url::parse(&uri)
            .ok()?
            .path_segments()?
            .next()
            .map(str::to_owned)
    });
    let page =
        token.and_then(|token| ROUTES.with_borrow(|r| r.get(&token).and_then(Weak::upgrade)));
    match page {
        Some(page) => page.serve(request),
        None => fail(request),
    }
}

struct Shared {
    trust: Trust,
    handler: Rc<dyn SyncHandler>,
    channel: RefCell<Channel>,
    token: String,
    panels: RefCell<Panels>,
    pending: RefCell<Option<(URISchemeRequest, u64)>>,
    ready: Cell<bool>,
    closed: Cell<bool>,
    web: WebView,
    window: gtk::OffscreenWindow,
    sheets: RefCell<Vec<(gtk::Window, WebView)>>,
    panel_feedback: RefCell<Option<Rc<PanelFeedback>>>,
    slot_owner: RefCell<Option<String>>,
    slot_dom_ready: Cell<bool>,
    slot_painted: Cell<bool>,
    slot_applied: Cell<u64>,
    slot_theme_applied: Cell<u64>,
    slot_size: Cell<[f64; 2]>,
    geometry_dirty: Cell<bool>,
    layouts: RefCell<BTreeMap<String, (u64, Rect, bool)>>,
    stale_layouts: RefCell<BTreeMap<String, Rect>>,
    retiring_layouts: RefCell<BTreeMap<String, (u64, Rect)>>,
    visibility_sequence: Cell<u64>,
    layout_sequence: Cell<u64>,
    canvases: RefCell<CanvasResources>,
    fonts: RefCell<BTreeMap<String, Arc<[u8]>>>,
    frame: RefCell<Option<LinuxPanelImage>>,
    frame_dirty: Cell<bool>,
    settle_until: Cell<Option<Instant>>,
    snapshot_busy: Cell<bool>,
    last_snapshot: Cell<Option<Instant>>,
    size: Cell<(i32, i32)>,
    scale: Cell<f64>,
    cursor: Cell<PageCursor>,
    /// The page's web process ended (crash, memory limit or a hang this host
    /// ended); the document is gone until the app makes a new host.
    crashed: Cell<bool>,
    unresponsive_since: Cell<Option<Instant>>,
}

impl Shared {
    /// Something on the page may look different: refresh its frame soon and
    /// keep refreshing while it settles.
    fn mark_paint(&self) {
        self.frame_dirty.set(true);
        self.settle_until.set(Some(Instant::now() + FRAME_SETTLE));
    }

    /// GTK units per page point: the backing scale over GDK's own window
    /// scale (`GDK_SCALE`), so a page is rendered once at the backing scale.
    fn zoom(&self) -> f64 {
        self.scale.get() / f64::from(self.window.scale_factor().max(1))
    }

    /// Device pixels the page's frames have at its current size.
    fn frame_size(&self) -> (u32, u32) {
        let (w, h) = self.size.get();
        let factor = self.window.scale_factor().max(1);
        ((w.max(0) * factor) as u32, (h.max(0) * factor) as u32)
    }

    /// The web process went: no frame, no channel, no captures; the app is
    /// told once and makes a new page (`ProcessTerminated`).
    fn process_ended(&self, why: &str) {
        if self.closed.get() || self.crashed.replace(true) {
            return;
        }
        eprintln!("extension page: web process ended ({why})");
        self.ready.set(false);
        self.snapshot_busy.set(false);
        self.frame.replace(None);
        self.unresponsive_since.set(None);
        if let Some((request, _)) = self.pending.borrow_mut().take() {
            fail(&request);
        }
        self.geometry_dirty.set(true);
        self.handler.event(HostEvent::ProcessTerminated);
    }

    /// A web process that stopped answering for [`HUNG_PROCESS`] is ended and
    /// reported as a crash, so its panel is made again rather than frozen.
    fn check_responsive(&self) {
        if self.closed.get() || self.crashed.get() {
            return;
        }
        if self.web.is_web_process_responsive() {
            self.unresponsive_since.set(None);
            return;
        }
        let now = Instant::now();
        let since = *self.unresponsive_since.get().get_or_insert(now);
        self.unresponsive_since.set(Some(since));
        if now.duration_since(since) >= HUNG_PROCESS {
            self.process_ended("not responding");
            self.web.terminate_web_process();
        }
    }

    fn refresh_frame(self: &Rc<Self>) -> bool {
        if self.closed.get() || self.crashed.get() || self.snapshot_busy.get() || !self.ready.get()
        {
            return false;
        }
        let now = Instant::now();
        let settling = self.settle_until.get().is_some_and(|until| until > now);
        if !self.frame_dirty.get() && !settling {
            return false;
        }
        if self
            .last_snapshot
            .get()
            .is_some_and(|last| now.duration_since(last) < FRAME_INTERVAL)
        {
            return false;
        }
        let (w, h) = self.size.get();
        if w <= 0 || h <= 0 {
            return false;
        }
        self.frame_dirty.set(false);
        self.snapshot_busy.set(true);
        self.last_snapshot.set(Some(now));
        let page = Rc::downgrade(self);
        let scale = self.scale.get();
        let expected = self.frame_size();
        self.web.snapshot(
            SnapshotRegion::Visible,
            SnapshotOptions::TRANSPARENT_BACKGROUND,
            None::<&gio::Cancellable>,
            move |result| {
                let Some(page) = page.upgrade() else { return };
                page.snapshot_busy.set(false);
                if page.closed.get() || page.crashed.get() {
                    return;
                }
                let Some(image) = result
                    .ok()
                    .and_then(|surface| LinuxPanelImage::from_surface(surface, scale))
                else {
                    return;
                };
                // A frame from before the last resize: show it, take another.
                if (image.width, image.height) != expected || page.frame_size() != expected {
                    page.mark_paint();
                }
                let same = page.frame.borrow().as_ref().is_some_and(|old| {
                    old.width == image.width && old.height == image.height && old.bgra == image.bgra
                });
                let first_slot_paint = page.slot_owner.borrow().is_some()
                    && page.slot_dom_ready.get()
                    && !page.slot_painted.get();
                if !same {
                    page.frame.replace(Some(image));
                }
                if first_slot_paint {
                    page.slot_painted.set(true);
                    page.geometry_dirty.set(true);
                }
                if !same || first_slot_paint {
                    page.handler.event(HostEvent::GeometryChanged);
                }
            },
        );
        true
    }

    fn resize(&self, w: f64, h: f64) {
        let scale = self.zoom();
        let size = (
            (w * scale).round().clamp(1., 16384.) as i32,
            (h * scale).round().clamp(1., 16384.) as i32,
        );
        if self.size.get() == size {
            return;
        }
        self.size.set(size);
        self.web.set_size_request(size.0, size.1);
        self.window.resize(size.0, size.1);
        self.mark_paint();
    }

    fn send(&self, event: Value) -> Result<()> {
        let generation = self.channel.borrow().generation;
        self.channel.borrow_mut().send(generation, event)?;
        let pending = self.pending.borrow_mut().take();
        if let Some((request, after)) = pending {
            let response = self.channel.borrow_mut().poll(after);
            match response {
                Ok(Some(value)) => reply(&request, &value),
                Ok(None) => *self.pending.borrow_mut() = Some((request, after)),
                Err(_) => fail(&request),
            }
        }
        self.mark_paint();
        Ok(())
    }

    fn queue_document(&self) -> Result<()> {
        if self.panel_feedback.borrow().is_some() {
            self.send(json!({"kind": "panel_stage", "panel": 0}))?;
        }
        let slots: Vec<_> = self
            .panels
            .borrow()
            .items
            .iter()
            .map(|(id, panel)| (*id, panel.spec.label.clone(), panel.slot.clone()))
            .collect();
        for (id, label, slot) in slots {
            self.send(json!({"kind":"create","panel":id,"label":label}))?;
            self.send(json!({"kind":"slot","panel":id,"slot":slot}))?;
        }
        Ok(())
    }

    /// Whether a channel request comes from this page (or one of its sheets)
    /// as a plain GET: a capability seen by another page is useless to it.
    fn owns_request(&self, request: &URISchemeRequest) -> bool {
        let from_page = request.web_view().is_some_and(|view| {
            view == self.web || self.sheets.borrow().iter().any(|(_, sheet)| *sheet == view)
        });
        let method = request.http_method();
        from_page
            && method
                .as_deref()
                .is_none_or(|m| m.eq_ignore_ascii_case("GET"))
    }

    fn serve(self: &Rc<Self>, request: &URISchemeRequest) {
        if self.closed.get() || self.crashed.get() || !self.owns_request(request) {
            fail(request);
            return;
        }
        let raw = request.uri().map(|u| u.to_string()).unwrap_or_default();
        let route = self.channel.borrow().route(&raw);
        match route {
            Ok((route, Some(q))) if route == "canvas" => {
                let resource = q
                    .parse::<u64>()
                    .ok()
                    .and_then(|id| self.canvases.borrow().get(id).ok());
                match resource {
                    Some((bytes, mime)) => reply_bytes(request, &bytes, &mime),
                    None => fail(request),
                }
            }
            Ok((route, Some(q))) if route == "font" => {
                let bytes = self.fonts.borrow().get(&q).cloned();
                match bytes {
                    Some(bytes) => reply_bytes(request, &bytes, "font/sfnt"),
                    None => fail(request),
                }
            }
            Ok((route, Some(q))) if route == "call" => {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.handle(&q)))
                        .unwrap_or(Err(Error::InvalidRequest));
                let value = match result {
                    Ok(v) => json!({"ok":true,"value":v}),
                    Err(e) => json!({"ok":false,"error":e.to_string()}),
                };
                self.mark_paint();
                reply(request, &value);
            }
            Ok((route, Some(q))) if route == "events" => {
                let Ok(after) = q.parse::<u64>() else {
                    fail(request);
                    return;
                };
                let polled = self.channel.borrow_mut().poll(after);
                match polled {
                    Ok(Some(v)) => reply(request, &v),
                    Ok(None) => {
                        // A newer poll replaces one the page abandoned (reload).
                        if let Some((old, _)) = self.pending.borrow_mut().take() {
                            fail(&old);
                        }
                        *self.pending.borrow_mut() = Some((request.clone(), after));
                    }
                    Err(_) => fail(request),
                }
            }
            _ => fail(request),
        }
    }

    fn handle(&self, payload: &str) -> Result<Value> {
        let m: Value = serde_json::from_str(payload).map_err(|_| Error::InvalidRequest)?;
        let generation = m["generation"].as_u64().ok_or(Error::InvalidRequest)?;
        if generation != self.channel.borrow().generation || self.closed.get() {
            return Err(Error::StaleGeneration);
        }
        let id = m["panel"].as_u64().ok_or(Error::InvalidRequest)?;
        let kind = m["kind"].as_str().ok_or(Error::InvalidRequest)?;
        let payload = &m["payload"];
        let changed = || {
            self.geometry_dirty.set(true);
            self.handler.event(HostEvent::GeometryChanged);
        };
        match kind {
            "ready" => {
                if self.ready.get() {
                    return Err(Error::InvalidRequest);
                }
                if self.trust.is_store() && payload["origin"] != "null" {
                    self.closed.set(true);
                    self.handler
                        .event(HostEvent::Failure("compat_store_origin_not_opaque"));
                    return Err(Error::Forbidden);
                }
                self.ready.set(true);
                self.layouts.borrow_mut().clear();
                self.stale_layouts.borrow_mut().clear();
                self.retiring_layouts.borrow_mut().clear();
                if self.slot_owner.borrow().is_none() {
                    self.queue_document()?;
                }
                self.mark_paint();
                self.handler.event(HostEvent::Ready { generation });
                return Ok(Value::Null);
            }
            "failure" => {
                let why: String = payload.to_string().chars().take(600).collect();
                eprintln!("extension page stopped: {why}");
                self.handler
                    .event(HostEvent::Failure("compat_applier_stopped"));
                return Ok(Value::Null);
            }
            "overscan_dirty" | "overscan_cleared" | "overscan_ready" => {
                changed();
                return Ok(Value::Null);
            }
            "dock_content" => {
                if let (Some(id), Some(height)) = (
                    payload["id"].as_str().filter(|id| id.len() <= 256),
                    payload["height"]
                        .as_f64()
                        .filter(|h| h.is_finite() && *h > 0.),
                ) {
                    self.handler.event(HostEvent::DockContent {
                        id: id.into(),
                        height,
                    });
                }
                return Ok(Value::Null);
            }
            "dock_scroll" | "dock_reveal" => {
                if let Some(id) = payload["id"].as_str().filter(|id| id.len() <= 256) {
                    if kind == "dock_scroll" {
                        if let Some(delta) = payload["delta"].as_f64().filter(|v| v.is_finite()) {
                            self.handler.event(HostEvent::DockScroll {
                                id: id.into(),
                                delta,
                            });
                        }
                    } else if let (Some(top), Some(height)) =
                        (payload["top"].as_f64(), payload["height"].as_f64())
                        && top.is_finite()
                        && height.is_finite()
                    {
                        self.handler.event(HostEvent::DockReveal {
                            id: id.into(),
                            top,
                            height,
                        });
                    }
                }
                return Ok(Value::Null);
            }
            "panel_visibility_applied" => {
                let sequence = payload["sequence"].as_u64().ok_or(Error::InvalidRequest)?;
                if sequence <= self.visibility_sequence.get() {
                    let mut retiring = self.retiring_layouts.borrow_mut();
                    let count = retiring.len();
                    retiring.retain(|_, (pending, _)| *pending > sequence);
                    if retiring.len() != count {
                        drop(retiring);
                        changed();
                    }
                }
                return Ok(Value::Null);
            }
            "panel_slot_ready" => {
                let id = payload["id"].as_str().ok_or(Error::InvalidRequest)?;
                if self.slot_owner.borrow().as_deref() == Some(id)
                    && !self.slot_dom_ready.replace(true)
                {
                    self.mark_paint();
                    changed();
                }
                return Ok(Value::Null);
            }
            "panel_theme_applied" => {
                if self.slot_owner.borrow().is_some()
                    && let Some(theme) = payload.as_u64()
                {
                    self.slot_theme_applied.set(theme);
                    self.handler.event(HostEvent::GeometryChanged);
                }
                return Ok(Value::Null);
            }
            "panel_layout_applied" => {
                let id = payload["id"].as_str().ok_or(Error::InvalidRequest)?;
                let generation = payload["generation"]
                    .as_u64()
                    .ok_or(Error::InvalidRequest)?;
                let mut layouts = self.layouts.borrow_mut();
                if let Some(layout) = layouts.get_mut(id)
                    && layout.0 == generation
                    && !layout.2
                {
                    let painted: Rect = serde_json::from_value(payload["rect"].clone())
                        .map_err(|_| Error::InvalidGeometry)?;
                    if painted.valid()
                        && [
                            painted.x - layout.1.x,
                            painted.y - layout.1.y,
                            painted.w - layout.1.w,
                            painted.h - layout.1.h,
                        ]
                        .iter()
                        .all(|d| d.abs() <= 0.5)
                    {
                        layout.2 = true;
                        drop(layouts);
                        self.stale_layouts.borrow_mut().remove(id);
                        changed();
                    }
                }
                return Ok(Value::Null);
            }
            "fonts_loaded" => {
                let keys = payload["keys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|k| k.as_str().map(str::to_owned))
                    .filter(|k| self.fonts.borrow().contains_key(k))
                    .collect();
                self.handler.event(HostEvent::FontsLoaded(keys));
                return Ok(Value::Null);
            }
            _ => {}
        }
        if !self.panels.borrow().items.contains_key(&id) {
            return Err(Error::UnknownPanel);
        }
        let payload = payload.clone();
        match kind {
            "canvas_applied" => {
                let resource = payload["resource"].as_u64().ok_or(Error::InvalidRequest)?;
                self.canvases.borrow_mut().remove(resource)?;
                if payload["failed"] == true {
                    self.handler
                        .event(HostEvent::Failure("compat_canvas_frame_unavailable"));
                }
                Ok(Value::Null)
            }
            "remote_dom" => {
                // Hidden pages still acknowledge DOM/layout; only input needs a
                // slot (PM-509: focus, selection and scroll pass).
                if payload["kind"] == "event"
                    && !payload["event"].as_str().is_some_and(passes_detached)
                    && self.panels.borrow().items[&id].slot.is_none()
                {
                    eprintln!(
                        "extension page: input refused while hidden: {}",
                        payload["event"]
                    );
                    return Err(Error::Forbidden);
                }
                if self.slot_owner.borrow().is_some()
                    && payload["kind"] == "applied"
                    && let Some(sequence) = payload["seq"].as_u64()
                {
                    self.slot_applied.set(sequence);
                }
                let feedback = self.panel_feedback.borrow().clone();
                match feedback {
                    Some(feedback) => feedback.received(None, payload)?,
                    None => self.handler.remote_dom(payload)?,
                }
                Ok(Value::Null)
            }
            _ => Err(Error::InvalidRequest),
        }
    }

    /// ui.modal on a trusted page: a GTK window around the child web view
    /// the page moves the modal's DOM into, with native title and buttons.
    fn make_modal(self: &Rc<Self>, parent: &WebView, frame: &str) -> Option<WebView> {
        if self.trust.is_store() || self.sheets.borrow().len() >= 8 {
            return None;
        }
        let frame: Value = serde_json::from_str(&percent_decode(frame)).unwrap_or_default();
        let width = frame["width"].as_f64().unwrap_or(420.).clamp(240., 1200.);
        let child = WebView::with_related_view(parent);
        child.set_background_color(&gdk::RGBA::new(0., 0., 0., 0.));
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(frame["title"].as_str().unwrap_or_default());
        window.set_default_size(width as i32, 380);
        window.set_modal(true);
        window.set_keep_above(true);
        window.set_type_hint(gdk::WindowTypeHint::Dialog);
        window.set_position(gtk::WindowPosition::Center);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
        column.set_border_width(20);
        let title = gtk::Label::new(None);
        title.set_markup(&format!(
            "<b>{}</b>",
            glib::markup_escape_text(frame["title"].as_str().unwrap_or_default())
        ));
        title.set_xalign(0.);
        column.pack_start(&title, false, false, 0);
        child.set_size_request(-1, 280);
        column.pack_start(&child, true, true, 0);
        let buttons = gtk::ButtonBox::new(gtk::Orientation::Horizontal);
        buttons.set_layout(gtk::ButtonBoxStyle::End);
        buttons.set_spacing(12);
        let mut actions: Vec<(String, bool, isize)> = frame["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(i, a)| {
                (
                    a["label"].as_str().unwrap_or("OK").to_owned(),
                    a["pri"] == true,
                    i as isize,
                )
            })
            .collect();
        if actions.is_empty() {
            actions.push(("Close".into(), true, -1));
        }
        for (label, primary, tag) in actions {
            let button = gtk::Button::with_label(&label);
            let page = child.clone();
            button.connect_clicked(move |_| {
                let script = if tag >= 0 {
                    format!("document.querySelector('[data-pm-modal-action=\"{tag}\"]')?.click()")
                } else {
                    "document.querySelector('[data-pm-modal-dismiss]')?.click()".to_owned()
                };
                page.evaluate_javascript(&script, None, None, None::<&gio::Cancellable>, |_| {});
            });
            buttons.pack_start(&button, false, false, 0);
            if primary {
                button.set_can_default(true);
                window.set_default(Some(&button));
            }
        }
        column.pack_start(&buttons, false, false, 0);
        window.add(&column);
        {
            let page = child.clone();
            window.connect_delete_event(move |_, _| {
                page.evaluate_javascript(
                    "document.querySelector('[data-pm-modal-dismiss]')?.click()",
                    None,
                    None,
                    None::<&gio::Cancellable>,
                    |_| {},
                );
                glib::Propagation::Stop
            });
        }
        deny_page_prompts(&child, true);
        let weak = Rc::downgrade(self);
        child.connect_decide_policy(|_, decision, kind| {
            if kind == PolicyDecisionType::NavigationAction {
                let uri = navigation_uri(decision);
                if uri == "about:blank" || uri.starts_with("about:blank#pm-modal=") {
                    decision.use_();
                } else {
                    decision.ignore();
                }
                return true;
            }
            decision.ignore();
            true
        });
        child.connect_close(move |child| {
            let Some(page) = weak.upgrade() else { return };
            let mut sheets = page.sheets.borrow_mut();
            if let Some(i) = sheets.iter().position(|(_, v)| v == child) {
                let (window, _) = sheets.remove(i);
                // SAFETY: the window is ours and nothing else holds it.
                unsafe { window.destroy() };
            }
        });
        {
            let shown = window.clone();
            let page = child.clone();
            child.connect_ready_to_show(move |_| {
                let (on, sheet) = (shown.clone(), shown.clone());
                let begin: SheetCall = Box::new(move || on.show_all());
                let dismiss = page.clone();
                let cancel: SheetCall = Box::new(move || {
                    dismiss.evaluate_javascript(
                        "document.querySelector('[data-pm-modal-dismiss]')?.click()",
                        None,
                        None,
                        None::<&gio::Cancellable>,
                        |_| {},
                    );
                });
                let gate = *SHEET_GATE.lock().unwrap();
                match gate {
                    Some(gate) => {
                        let _ = (gate.begin)(
                            std::ptr::null_mut(),
                            sheet.as_ptr() as *mut _,
                            begin,
                            cancel,
                        );
                    }
                    None => begin(),
                }
            });
        }
        self.sheets.borrow_mut().push((window, child.clone()));
        Some(child)
    }
}

/// Every page and sheet: alert/confirm/prompt answer at once (confirm is
/// false), browser permissions and the context menu are refused, and a
/// Store page (`no_files`) gets no file chooser.
fn deny_page_prompts(web: &WebView, no_files: bool) {
    web.connect_script_dialog(|_, dialog: &ScriptDialog| {
        if dialog.dialog_type() == ScriptDialogType::Confirm {
            dialog.confirm_set_confirmed(false);
        }
        true
    });
    web.connect_permission_request(|_, request| {
        request.deny();
        true
    });
    web.connect_context_menu(|_, _: &ContextMenu, _, _| true);
    web.connect_run_file_chooser(move |_, request| {
        if no_files {
            request.cancel();
            return true;
        }
        false
    });
}

fn navigation_uri(decision: &PolicyDecision) -> String {
    decision
        .downcast_ref::<NavigationPolicyDecision>()
        .and_then(|d| d.navigation_action())
        .and_then(|action| action.request())
        .and_then(|request| request.uri())
        .map(|uri| uri.to_string())
        .unwrap_or_default()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(v) = u8::from_str_radix(&text[i + 1..(i + 3).min(text.len())], 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| Error::Unsupported("compat_entropy_unavailable"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn panel_aperture(body: Rect, clip: Rect) -> Rect {
    let clip = clip.intersection(body);
    Rect::new(clip.x - body.x, clip.y - body.y, clip.w, clip.h)
}

fn covering_rect(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect::new(
        x,
        y,
        (a.x + a.w).max(b.x + b.w) - x,
        (a.y + a.h).max(b.y + b.h) - y,
    )
}

struct PanelMirror {
    page: Box<LinuxDomHost>,
    sequence: u64,
    theme_applied: bool,
    batches: VecDeque<(Batch, Option<u64>)>,
    canvases: BTreeMap<u64, CanvasFrame>,
}
impl PanelMirror {
    fn send_updates(
        &mut self,
        id: &str,
        feedback: &PanelFeedback,
        theme: Option<&(String, pm_design::Scheme)>,
        theme_revision: u64,
        fonts: &[PageFace],
    ) {
        if !self.theme_applied
            && let Some((css, scheme)) = theme
        {
            self.theme_applied = self
                .page
                .send_native_style(css, *scheme, Some(theme_revision))
                .is_ok();
        }
        if !fonts.is_empty() {
            let _ = self.page.add_fonts(fonts);
        }
        while let Some((batch, source)) = self.batches.front() {
            let mut batch = batch.clone();
            batch.seq = self.sequence + 1;
            batch.caused_by = feedback.local_input(Some(id), batch.caused_by);
            let event = json!({"kind":"batch", "panel":1, "batch":batch, "source_seq":source});
            if self.page.shared.send(event).is_err() {
                break;
            }
            self.sequence += 1;
            self.batches.pop_front();
        }
    }
}

struct PanelRenderers {
    document: PanelDocument,
    feedback: Rc<PanelFeedback>,
    views: BTreeMap<String, PanelMirror>,
    warm: WarmPanels<PanelMirror>,
    requested: Vec<(String, Rect, Rect)>,
    canvases: CanvasCache,
    fonts: BTreeMap<String, PageFace>,
    theme: Option<(String, pm_design::Scheme)>,
    theme_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Stage,
    Panel(String),
}

/// The Linux compat host: one WebKitGTK document per realm (the stage page,
/// window-sized) and, with panel renderers enabled, one per visible
/// contribution, seeded from the realm's document as on macOS.
pub struct LinuxDomHost {
    shared: Rc<Shared>,
    applier: String,
    context: WebContext,
    data_store: String,
    page_bytes: usize,
    renderers: Option<PanelRenderers>,
    mirror_source: bool,
    panel_mode: bool,
    /// An attached panel renderer's body and clip (window points).
    panel_frame: Option<(Rect, Rect)>,
    bodies: Option<Vec<(String, Rect)>>,
    body_fades: Vec<(Rect, [f64; 2])>,
    content: Option<Vec<Rect>>,
    fill: Option<[f64; 4]>,
    corner_radius: f64,
    job_count: u32,
    snapshot_targets: BTreeMap<String, Rect>,
    grab: Option<Target>,
    keyboard: Option<Target>,
    hover: Option<Target>,
    /// Keys whose press a page took, and which page: each release goes
    /// where its press went, and only there.
    pressed: BTreeMap<String, Target>,
}

impl LinuxDomHost {
    pub fn new_store_remote_dom<M>(
        marker: M,
        session: &pm_store_host::adapter::StoreSession,
        handler: Rc<dyn SyncHandler>,
        stores: &mut StoreDataStores,
        page_bundle: &str,
    ) -> Result<Self> {
        let permissions = session
            .grants
            .iter()
            .map(|p| {
                serde_json::to_value(p)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        let trust = Trust::Store {
            extension: session.data_store.extension.as_str().into(),
            permissions,
        };
        Self::new_configured(
            marker,
            trust,
            handler,
            stores,
            page_bundle,
            Some(&session.data_store),
        )
    }
    /// A dedicated WebKit document using the production protocol applier
    /// bundle. `marker` mirrors macOS's main-thread evidence; pass `()`.
    pub fn new_remote_dom<M>(
        marker: M,
        trust: Trust,
        handler: Rc<dyn SyncHandler>,
        stores: &mut StoreDataStores,
        page_bundle: &str,
    ) -> Result<Self> {
        Self::new_configured(marker, trust, handler, stores, page_bundle, None)
    }
    fn new_configured<M>(
        _marker: M,
        trust: Trust,
        handler: Rc<dyn SyncHandler>,
        stores: &mut StoreDataStores,
        page_bundle: &str,
        identity: Option<&pm_store_host::identity::DataStoreIdentity>,
    ) -> Result<Self> {
        let (data_store, context) = stores.get_for(&trust, identity)?;
        let mut host = Self::with_context(
            trust,
            handler,
            context,
            format!(
                "{page_bundle}\n{}\n{}",
                include_str!("panel-layout.js"),
                crate::REMOTE_DOM_SHELL
            ),
        )?;
        host.data_store = data_store;
        host.page_bytes = page_bundle.len();
        host.load();
        Ok(host)
    }

    fn with_context(
        trust: Trust,
        handler: Rc<dyn SyncHandler>,
        context: WebContext,
        applier: String,
    ) -> Result<Self> {
        if !gtk_available() {
            return Err(Error::Unsupported("compat_gui_session_unavailable"));
        }
        let token = random_token()?;
        let settings = Settings::new();
        settings.set_javascript_can_open_windows_automatically(!trust.is_store());
        settings.set_enable_developer_extras(std::env::var_os("PM_WEBKIT_INSPECTOR").is_some());
        settings.set_enable_write_console_messages_to_stdout(
            std::env::var_os("PM_WEBKIT_CONSOLE").is_some(),
        );
        settings.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Never);
        settings.set_enable_back_forward_navigation_gestures(false);
        settings.set_enable_fullscreen(false);
        settings.set_enable_webaudio(false);
        settings.set_enable_media_stream(false);
        // No origin storage, prefetch, back-forward cache or encrypted
        // media: durable extension storage is the kernel's, and Store pages
        // load with an opaque origin.
        settings.set_enable_html5_local_storage(false);
        settings.set_enable_html5_database(false);
        settings.set_enable_page_cache(false);
        settings.set_enable_dns_prefetching(false);
        settings.set_enable_encrypted_media(false);
        settings.set_allow_top_navigation_to_data_urls(false);
        settings.set_allow_file_access_from_file_urls(false);
        settings.set_allow_universal_access_from_file_urls(false);
        settings.set_media_playback_requires_user_gesture(true);
        let web = WebView::builder()
            .web_context(&context)
            .settings(&settings)
            .build();
        // Transparent: the shell's panel ground shows through, as below a
        // WKWebView that draws no background.
        web.set_background_color(&gdk::RGBA::new(0., 0., 0., 0.));
        let window = gtk::OffscreenWindow::new();
        window.set_default_size(1, 1);
        window.add(&web);
        window.show_all();
        let shared = Rc::new(Shared {
            trust: trust.clone(),
            handler,
            channel: RefCell::new(Channel::new(token.clone(), 1)),
            token: token.clone(),
            panels: RefCell::new(Panels::default()),
            pending: RefCell::new(None),
            ready: Cell::new(false),
            closed: Cell::new(false),
            web: web.clone(),
            window: window.clone(),
            sheets: RefCell::default(),
            panel_feedback: RefCell::default(),
            slot_owner: RefCell::default(),
            slot_dom_ready: Cell::default(),
            slot_painted: Cell::default(),
            slot_applied: Cell::default(),
            slot_theme_applied: Cell::default(),
            slot_size: Cell::default(),
            geometry_dirty: Cell::new(true),
            layouts: RefCell::default(),
            stale_layouts: RefCell::default(),
            retiring_layouts: RefCell::default(),
            visibility_sequence: Cell::new(0),
            layout_sequence: Cell::new(0),
            canvases: RefCell::new(CanvasResources::default()),
            fonts: RefCell::default(),
            frame: RefCell::default(),
            frame_dirty: Cell::new(true),
            settle_until: Cell::new(None),
            snapshot_busy: Cell::new(false),
            last_snapshot: Cell::new(None),
            size: Cell::new((1, 1)),
            scale: Cell::new(1.),
            cursor: Cell::default(),
            crashed: Cell::new(false),
            unresponsive_since: Cell::new(None),
        });
        shared.web.set_zoom_level(shared.zoom());
        ROUTES.with_borrow_mut(|routes| routes.insert(token, Rc::downgrade(&shared)));
        Self::connect(&shared);
        Ok(Self {
            shared,
            applier,
            context,
            data_store: String::new(),
            page_bytes: 0,
            renderers: None,
            mirror_source: false,
            panel_mode: false,
            panel_frame: None,
            bodies: None,
            body_fades: Vec::new(),
            content: None,
            fill: None,
            corner_radius: 0.,
            job_count: 0,
            snapshot_targets: BTreeMap::new(),
            grab: None,
            keyboard: None,
            hover: None,
            pressed: BTreeMap::new(),
        })
    }

    /// The Store and navigation policy of `mac.rs`'s delegates.
    fn connect(shared: &Rc<Shared>) {
        let web = &shared.web;
        let weak = Rc::downgrade(shared);
        web.connect_decide_policy(move |_, decision, kind| {
            let Some(page) = weak.upgrade() else {
                decision.ignore();
                return true;
            };
            match kind {
                PolicyDecisionType::NavigationAction => {
                    // Only host-created about:blank loads; every external,
                    // file or data URL, frame navigation and download is denied.
                    let allow = navigation_uri(decision) == "about:blank" && !page.ready.get();
                    if allow {
                        decision.use_();
                    } else {
                        decision.ignore();
                    }
                    true
                }
                PolicyDecisionType::NewWindowAction => {
                    let uri = navigation_uri(decision);
                    if !page.trust.is_store() && uri.starts_with("about:blank#pm-modal=") {
                        decision.use_();
                    } else {
                        decision.ignore();
                    }
                    true
                }
                PolicyDecisionType::Response => {
                    let shows = decision
                        .downcast_ref::<ResponsePolicyDecision>()
                        .is_some_and(|d| d.is_mime_type_supported());
                    if shows {
                        decision.use_();
                    } else {
                        decision.ignore();
                    }
                    true
                }
                _ => {
                    decision.ignore();
                    true
                }
            }
        });
        let weak = Rc::downgrade(shared);
        web.connect_create(move |web, action| {
            let page = weak.upgrade()?;
            let uri = action.clone().request()?.uri()?.to_string();
            let frame = uri.strip_prefix("about:blank#pm-modal=")?;
            page.make_modal(web, frame).map(|child| child.upcast())
        });
        deny_page_prompts(web, shared.trust.is_store());
        let weak = Rc::downgrade(shared);
        web.connect_web_process_terminated(move |_, reason| {
            let Some(page) = weak.upgrade() else { return };
            // This host's own teardown ends its process too.
            if page.closed.get() {
                return;
            }
            page.process_ended(match reason {
                WebProcessTerminationReason::ExceededMemoryLimit => "memory limit",
                WebProcessTerminationReason::TerminatedByApi => "ended by the host",
                _ => "crashed",
            });
        });
        let weak = Rc::downgrade(shared);
        web.connect_mouse_target_changed(move |_, hit: &HitTestResult, _| {
            if let Some(page) = weak.upgrade() {
                page.cursor.set(if hit.context_is_link() {
                    PageCursor::Pointer
                } else if hit.context_is_editable() {
                    PageCursor::Text
                } else {
                    PageCursor::Arrow
                });
            }
        });
        let weak = Rc::downgrade(shared);
        shared.window.connect_damage_event(move |_, _| {
            if let Some(page) = weak.upgrade() {
                page.mark_paint();
            }
            false
        });
    }

    fn load(&self) {
        let channel = self.shared.channel.borrow();
        let nonce = random_token().expect("OS entropy");
        let html = transport::page(
            &channel.base(),
            &nonce,
            channel.generation,
            &self.applier,
            &self.shared.trust,
        );
        self.shared.web.load_html(&html, None);
    }
    fn live(&self) -> Result<()> {
        if self.shared.closed.get() {
            Err(Error::StaleGeneration)
        } else {
            Ok(())
        }
    }
    fn check(&self, generation: Generation, panel: PanelId) -> Result<()> {
        self.live()?;
        if generation != self.generation() {
            return Err(Error::StaleGeneration);
        }
        if !self.shared.panels.borrow().items.contains_key(&panel) {
            return Err(Error::UnknownPanel);
        }
        Ok(())
    }

    /// Pixels per point the pages render at: the window's backing scale.
    pub fn set_backing_scale(&mut self, scale: f64) {
        let scale = if scale.is_finite() {
            scale.clamp(1., 4.)
        } else {
            1.
        };
        let mut pages = vec![&self.shared];
        if let Some(renderers) = &self.renderers {
            pages.extend(renderers.views.values().map(|m| &m.page.shared));
        }
        for page in pages {
            if page.scale.get() != scale {
                page.scale.set(scale);
                page.web.set_zoom_level(page.zoom());
                page.size.set((0, 0));
                page.geometry_dirty.set(true);
            }
        }
    }

    pub fn update_native_style(
        &self,
        light: &pm_design::Tokens,
        dark: &pm_design::Tokens,
        scheme: pm_design::Scheme,
    ) -> Result<()> {
        self.set_native_style(&crate::native_style::stylesheet(light, dark), scheme)
    }
    pub fn update_renderer_style(&mut self, css: &str, scheme: pm_design::Scheme) {
        if let Some(renderers) = self.renderers.as_mut() {
            if renderers
                .theme
                .as_ref()
                .is_none_or(|(previous, appearance)| previous != css || *appearance != scheme)
            {
                renderers.theme_revision += 1;
            }
            renderers.theme = Some((css.to_owned(), scheme));
            let revision = renderers.theme_revision;
            for mirror in renderers
                .views
                .values_mut()
                .chain(renderers.warm.panes().map(|(_, pane)| pane))
            {
                mirror.theme_applied = mirror
                    .page
                    .send_native_style(css, scheme, Some(revision))
                    .is_ok();
            }
        }
        let _ = self.set_native_style(css, scheme);
    }
    pub fn set_native_style(&self, css: &str, scheme: pm_design::Scheme) -> Result<()> {
        self.send_native_style(css, scheme, None)
    }
    fn send_native_style(
        &self,
        css: &str,
        scheme: pm_design::Scheme,
        revision: Option<u64>,
    ) -> Result<()> {
        self.live()?;
        self.shared.send(json!({
            "kind": "theme",
            "css": css,
            "snapshot_revision": revision,
            "scheme": if scheme == pm_design::Scheme::Dark { "dark" } else { "light" },
        }))
    }

    /// Read exactly one rendered page node; no expression supplied by an
    /// extension or caller executes in WebKit. Poll the ticket.
    pub fn inspect_capture(
        &self,
        generation: Generation,
        selector: &str,
        value: bool,
    ) -> Result<CaptureTicket<Value>> {
        if generation != self.generation() {
            return Err(Error::StaleGeneration);
        }
        self.live()?;
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        if selector.len() > 4096 {
            return Err(Error::InvalidRequest);
        }
        let selector = serde_json::to_string(selector).map_err(|_| Error::InvalidRequest)?;
        let property = if value { "value" } else { "textContent" };
        let source = format!(
            "(()=>{{const nodes=document.querySelectorAll({selector});if(nodes.length!==1)throw Error('capture requires exactly one node');return JSON.stringify(nodes[0].{property})}})()"
        );
        Ok(self.evaluate_json(generation, &source))
    }
    /// One contributed panel's text and controls (`get_panel_state`), read by
    /// the fixed script macOS uses.
    pub fn read_contribution(&self, panel: &str) -> Result<CaptureTicket<Value>> {
        self.live()?;
        if let Some(renderers) = &self.renderers
            && let Some(mirror) = renderers.views.get(panel)
            && mirror.page.shared.ready.get()
            && mirror.page.panel_is_attached()
        {
            return mirror.page.read_contribution(panel);
        }
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        if panel.is_empty() || panel.len() > 512 {
            return Err(Error::InvalidRequest);
        }
        let id = serde_json::to_string(panel).map_err(|_| Error::InvalidRequest)?;
        Ok(self.evaluate_json(
            self.generation(),
            &crate::READ_CONTRIBUTION.replace("$ID", &id),
        ))
    }
    fn evaluate_json(&self, generation: Generation, source: &str) -> CaptureTicket<Value> {
        let (sender, ticket) = crate::capture::ticket();
        let shared = Rc::downgrade(&self.shared);
        self.shared.web.evaluate_javascript(
            source,
            None,
            None,
            None::<&gio::Cancellable>,
            move |result| {
                let result = match shared.upgrade() {
                    Some(page)
                        if !page.closed.get() && page.channel.borrow().generation == generation =>
                    {
                        result.map_err(|_| Error::InvalidRequest).and_then(|value| {
                            serde_json::from_str(&value.to_str()).map_err(|_| Error::InvalidRequest)
                        })
                    }
                    _ => Err(Error::StaleGeneration),
                };
                let _ = sender.try_send(result);
            },
        );
        ticket
    }
    /// Test probe: an async function body run in the page's realm (the
    /// realm's own CSP applies to what it loads), its result as a string.
    #[doc(hidden)]
    pub fn probe_page_script(&self, body: &str) -> CaptureTicket<String> {
        let (sender, ticket) = crate::capture::ticket();
        self.shared.web.call_async_javascript_function(
            body,
            None,
            None,
            None,
            None::<&gio::Cancellable>,
            move |result| {
                let _ = sender.try_send(
                    result
                        .map(|value| value.to_str().to_string())
                        .map_err(|_| Error::InvalidRequest),
                );
            },
        );
        ticket
    }
    /// Test probe: this page's channel base (`pmcompat://host/<token>/`).
    #[doc(hidden)]
    pub fn probe_channel_base(&self) -> String {
        self.shared.channel.borrow().base()
    }
    /// Test probe: end this page's web process as a crash would.
    #[doc(hidden)]
    pub fn probe_end_web_process(&self) {
        self.shared.web.terminate_web_process();
    }
    /// Whether the page's web process ended; the app makes a new host.
    pub fn process_ended(&self) -> bool {
        self.shared.crashed.get()
    }
    /// A real WebKit snapshot of this document.
    pub fn capture_png(&self, generation: Generation) -> Result<CaptureTicket<Vec<u8>>> {
        if generation != self.generation() {
            return Err(Error::StaleGeneration);
        }
        self.live()?;
        self.snapshot(generation, None)
    }
    /// The page's pixels inside `rect` (window points; a panel renderer's own
    /// page starts at its body's origin).
    pub fn capture_rect_png(&self, rect: Rect) -> Result<CaptureTicket<Vec<u8>>> {
        self.live()?;
        if !(rect.valid() && rect.w > 0. && rect.h > 0.) {
            return Err(Error::InvalidGeometry);
        }
        let crop = if self.panel_mode {
            Rect::new(0., 0., rect.w, rect.h)
        } else {
            rect
        };
        self.snapshot(self.generation(), Some(crop))
    }
    /// One panel's pixels: its renderer when renderers are active (the stage
    /// page hides contributions), otherwise the shared page at `rect`.
    pub fn capture_panel_png(&self, panel: &str, rect: Rect) -> Result<CaptureTicket<Vec<u8>>> {
        self.live()?;
        if panel.is_empty() || !rect.valid() {
            return Err(Error::InvalidGeometry);
        }
        if let Some(renderers) = &self.renderers {
            let mirror = renderers.views.get(panel).ok_or(Error::Backpressure)?;
            if !mirror.page.panel_is_attached() {
                return Err(Error::Backpressure);
            }
            return mirror.page.capture_rect_png(rect);
        }
        self.capture_rect_png(rect)
    }
    pub fn panel_capture_ready(&self, panel: &str, rect: Rect) -> bool {
        if let Some(renderers) = &self.renderers {
            return renderers.views.get(panel).is_some_and(|mirror| {
                let page = &mirror.page.shared;
                page.ready.get()
                    && mirror.page.panel_is_attached()
                    && mirror.batches.is_empty()
                    && page.slot_applied.get() >= renderers.document.sequence()
                    && page.slot_theme_applied.get() == renderers.theme_revision
                    && page.slot_size.get() == [rect.w, rect.h]
            });
        }
        self.shared.ready.get()
    }
    fn snapshot(
        &self,
        generation: Generation,
        crop: Option<Rect>,
    ) -> Result<CaptureTicket<Vec<u8>>> {
        if !self.shared.ready.get() || self.shared.crashed.get() {
            return Err(Error::Backpressure);
        }
        let (sender, ticket) = crate::capture::ticket();
        capture_snapshot(Rc::downgrade(&self.shared), generation, crop, sender, 0);
        Ok(ticket)
    }
    /// Faces for the page's text layout, served by the `font` route.
    pub fn add_fonts(&mut self, faces: &[PageFace]) -> Result<()> {
        self.live()?;
        if let Some(renderers) = self.renderers.as_mut() {
            renderers
                .fonts
                .extend(faces.iter().map(|face| (face.key(), face.clone())));
        }
        let mut added = vec![];
        for face in faces {
            if face.bytes.is_empty() || face.family.is_empty() {
                return Err(Error::InvalidRequest);
            }
            let key = face.key();
            if self.shared.fonts.borrow().contains_key(&key) {
                continue;
            }
            self.shared
                .fonts
                .borrow_mut()
                .insert(key.clone(), face.bytes.clone());
            added.push(json!({"family":face.family,"weight":face.weight,
                "style":if face.italic {"italic"} else {"normal"},"key":key}));
        }
        if added.is_empty() {
            return Ok(());
        }
        self.shared.send(json!({"kind":"fonts","faces":added}))
    }
    /// Keep the caller's frame on Backpressure; the page releases resources
    /// only after decoding and replacing its bitmap.
    pub fn present_canvas(&mut self, panel: PanelId, frame: &CanvasFrame) -> Result<()> {
        self.check(frame.generation, panel)?;
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        if let Some(renderers) = self.renderers.as_mut() {
            renderers.canvases.update(frame);
            for mirror in renderers
                .views
                .values_mut()
                .chain(renderers.warm.panes().map(|(_, pane)| pane))
            {
                mirror.canvases.insert(frame.node, frame.clone());
            }
        }
        let resource = self.shared.canvases.borrow_mut().insert(frame)?;
        let result = self.shared.send(json!({"kind":"canvas","panel":panel,
            "node":frame.node,"dom_sequence":frame.dom_sequence,"resource":resource,
            "width":frame.width,"height":frame.height}));
        if result.is_err() {
            self.shared.canvases.borrow_mut().remove(resource)?;
        }
        result
    }
    /// P-A11Y: WebKitGTK exposes its own AT-SPI tree; the shell's platform
    /// view type is supplied by inference for source compatibility.
    pub fn accessibility_view<V: Default>(&self) -> V {
        V::default()
    }
    /// The shell draws [`Self::layers`]; there is no native view to install.
    pub fn install_below<C, G>(&self, _container: &C, _gpui: &G) {}
    pub fn enable_panel_renderers<P, E>(
        &mut self,
        _parent: &P,
        _editor: &E,
        _snapshots: PanelSnapshotCache,
    ) {
        let feedback = Rc::new(PanelFeedback::new(self.shared.handler.clone()));
        self.shared.panel_feedback.replace(Some(feedback.clone()));
        if self.shared.ready.get() {
            let _ = self.shared.send(json!({"kind": "panel_stage", "panel": 0}));
        }
        self.renderers = Some(PanelRenderers {
            document: PanelDocument::default(),
            feedback,
            views: BTreeMap::new(),
            warm: WarmPanels::default(),
            requested: Vec::new(),
            canvases: CanvasCache::default(),
            fonts: BTreeMap::new(),
            theme: None,
            theme_revision: 0,
        });
    }
    pub fn set_panel_document_revision(&mut self, _: Option<(u64, u64)>) {}
    pub fn present_panel_renderers(&mut self, placements: &[(String, Rect, Rect)]) -> bool {
        self.present_dock_panel_renderers(placements, &[], self.fill, self.corner_radius)
    }
    pub fn present_dock_panel_renderers(
        &mut self,
        placements: &[(String, Rect, Rect)],
        fades: &[(String, [f64; 2])],
        fill: Option<[f64; 4]>,
        radius: f64,
    ) -> bool {
        let Some(renderers) = self.renderers.as_mut() else {
            return false;
        };
        let changed = renderers.requested != placements;
        if changed {
            renderers.requested = placements.to_vec();
        }
        let now = Instant::now();
        let retired: Vec<_> = renderers
            .views
            .keys()
            .filter(|id| {
                !placements
                    .iter()
                    .any(|(panel, _, clip)| panel == *id && clip.w > 0. && clip.h > 0.)
            })
            .cloned()
            .collect();
        let mut presented = !retired.is_empty();
        for id in retired {
            if let Some(mut mirror) = renderers.views.remove(&id) {
                mirror.page.detach_panel_view();
                renderers.feedback.retired(&id);
                renderers.warm.retain(id.clone(), mirror, now);
            }
            for target in [&mut self.grab, &mut self.keyboard, &mut self.hover] {
                if *target == Some(Target::Panel(id.clone())) {
                    *target = None;
                }
            }
        }
        let mut missing = false;
        for (id, body, clip) in placements {
            if clip.w <= 0. || clip.h <= 0. {
                continue;
            }
            if !renderers.views.contains_key(id)
                && let Some(mirror) = renderers.warm.reveal(id, now)
            {
                renderers.feedback.opening(id);
                renderers.views.insert(id.clone(), mirror);
            }
            let fade = fades
                .iter()
                .find(|(owner, _)| owner == id)
                .map_or([0., 0.], |(_, fade)| *fade);
            let Some(mirror) = renderers.views.get_mut(id) else {
                missing = true;
                continue;
            };
            mirror.page.set_body_fades(
                (fade != [0., 0.])
                    .then(|| (panel_aperture(*body, *clip), fade))
                    .into_iter()
                    .collect(),
            );
            mirror.page.set_fill(fill);
            mirror.page.set_corner_radius(radius);
            let placed = mirror.page.panel_frame != Some((*body, clip.intersection(*body)));
            if changed || placed || mirror.page.composition_dirty() {
                let attached = mirror.page.panel_is_attached();
                if mirror.page.present_panel_view(id, *body, *clip).is_ok() {
                    let now_attached = mirror.page.panel_is_attached();
                    if now_attached {
                        renderers.feedback.place(id, (body.x, body.y));
                    }
                    presented |= attached != now_attached || (changed && now_attached);
                }
            }
        }
        if changed && (missing || renderers.warm.next_expiry().is_some()) {
            self.shared.handler.event(HostEvent::GeometryChanged);
        }
        presented
    }
    pub fn warm_panels(&self) -> Vec<(String, Instant)> {
        self.renderers.as_ref().map_or_else(Vec::new, |r| {
            r.warm
                .ids_and_deadlines()
                .map(|(id, at)| (id.to_owned(), at))
                .collect()
        })
    }
    pub fn evict_warm_panel(&mut self, id: &str) {
        if let Some(renderers) = self.renderers.as_mut() {
            renderers.warm.remove(id);
        }
    }
    pub fn next_panel_expiry(&self) -> Option<Instant> {
        self.renderers.as_ref()?.warm.next_expiry()
    }
    /// Creates renderers for requested panels and feeds every renderer the
    /// realm's batches, theme, faces and canvases, as `mac.rs` does.
    pub fn service_panel_renderers(&mut self) {
        let Some(renderers) = self.renderers.as_mut() else {
            return;
        };
        renderers.warm.expire(Instant::now());
        // A renderer whose web process went is made again from the document.
        let crashed: Vec<String> = renderers
            .views
            .iter()
            .filter(|(_, mirror)| mirror.page.shared.crashed.get())
            .map(|(id, _)| id.clone())
            .collect();
        for id in crashed {
            renderers.views.remove(&id);
            renderers.feedback.retired(&id);
            for target in [&mut self.grab, &mut self.keyboard, &mut self.hover] {
                if *target == Some(Target::Panel(id.clone())) {
                    *target = None;
                }
            }
        }
        let warm_crashed: Vec<String> = renderers
            .warm
            .panes()
            .filter(|(_, mirror)| mirror.page.shared.crashed.get())
            .map(|(id, _)| id.to_owned())
            .collect();
        for id in warm_crashed {
            renderers.warm.remove(&id);
        }
        let mut seed = None;
        let fonts: Vec<_> = renderers.fonts.values().cloned().collect();
        let scale = self.shared.scale.get();
        for (id, body, clip) in renderers.requested.clone() {
            if clip.w <= 0. || clip.h <= 0. || renderers.views.contains_key(&id) {
                continue;
            }
            let Some(snapshot) = seed.get_or_insert_with(|| renderers.document.snapshot()) else {
                continue;
            };
            let handler = Rc::new(PanelPageEvents {
                owner: id.clone(),
                feedback: renderers.feedback.clone(),
            });
            let Ok(mut page) = Self::with_context(
                self.shared.trust.clone(),
                handler,
                self.context.clone(),
                self.applier.clone(),
            ) else {
                continue;
            };
            page.mirror_source = true;
            page.panel_mode = true;
            page.data_store = self.data_store.clone();
            page.shared.scale.set(scale);
            page.shared.web.set_zoom_level(page.shared.zoom());
            if page
                .create(PanelSpec {
                    id: 1,
                    label: id.clone(),
                })
                .is_err()
            {
                continue;
            }
            let viewport = Rect::new(0., 0., body.w, body.h);
            page.shared.panels.borrow_mut().viewport = viewport;
            page.shared.resize(body.w, body.h);
            let _ = page.attach(
                1,
                PanelSlot {
                    bounds: viewport,
                    clip: viewport,
                },
            );
            if page.shared.queue_document().is_err() || page.prepare_panel_document(&id).is_err() {
                continue;
            }
            let template = Batch {
                version: snapshot.version,
                session: snapshot.session.clone(),
                seq: snapshot.seq,
                caused_by: None,
                ops: Vec::new(),
            };
            let mut batches = VecDeque::new();
            let mut operations = Vec::new();
            let mut size = 0;
            for op in &snapshot.ops {
                let bytes = serde_json::to_vec(op).map_or(0, |bytes| bytes.len() + 1);
                if (size + bytes > MAX_MESSAGE_BYTES - 4096 || operations.len() >= 8192)
                    && !operations.is_empty()
                {
                    batches.push_back((
                        Batch {
                            ops: std::mem::take(&mut operations),
                            ..template.clone()
                        },
                        None,
                    ));
                    size = 0;
                }
                operations.push(op.clone());
                size += bytes;
            }
            batches.push_back((
                Batch {
                    ops: operations,
                    ..template
                },
                Some(snapshot.seq),
            ));
            renderers.feedback.new_document(&id);
            renderers.feedback.opening(&id);
            let mut mirror = PanelMirror {
                page: Box::new(page),
                sequence: 0,
                theme_applied: false,
                batches,
                canvases: renderers
                    .canvases
                    .frames()
                    .map(|frame| (frame.node, frame.clone()))
                    .collect(),
            };
            mirror.send_updates(
                &id,
                &renderers.feedback,
                renderers.theme.as_ref(),
                renderers.theme_revision,
                &fonts,
            );
            mirror.page.load();
            renderers.views.insert(id.clone(), mirror);
        }
        let theme = renderers.theme.clone();
        let revision = renderers.theme_revision;
        let feedback = renderers.feedback.clone();
        for (id, mirror) in renderers
            .views
            .iter_mut()
            .map(|(id, pane)| (id.as_str(), pane))
            .chain(renderers.warm.panes())
        {
            if !mirror.page.shared.ready.get() || mirror.page.prepare_panel_document(id).is_err() {
                continue;
            }
            mirror.send_updates(id, &feedback, theme.as_ref(), revision, &fonts);
            if mirror.batches.is_empty() {
                let sequence = mirror.sequence;
                let page = &mut mirror.page;
                mirror.canvases.retain(|_, frame| {
                    let mut local = frame.clone();
                    local.dom_sequence = sequence;
                    page.present_canvas(1, &local).is_err()
                });
            }
        }
    }
    pub fn install_panel_below<C, E>(&mut self, _container: &C, _editor: &E) {
        self.panel_mode = true;
    }
    pub fn panel_is_attached(&self) -> bool {
        self.panel_frame.is_some() && self.shared.slot_painted.get()
    }
    pub fn detach_panel_view(&mut self) {
        if self.panel_frame.is_some() {
            self.release_keyboard();
        }
        self.panel_frame = None;
    }
    fn prepare_panel_document(&self, id: &str) -> Result<()> {
        if self.shared.slot_owner.borrow().as_deref() != Some(id) {
            self.shared.send(json!({
                "kind": "panel_slot", "panel": 0, "id": id, "wait_for_seed": self.mirror_source
            }))?;
            self.shared.slot_owner.replace(Some(id.to_owned()));
            self.shared.slot_dom_ready.set(false);
            self.shared.slot_painted.set(false);
            self.shared.slot_applied.set(0);
        }
        Ok(())
    }
    /// A panel renderer's placement: its page is sized to the body and shown
    /// through the body's clip once it has painted the panel.
    pub fn present_panel_view(&mut self, id: &str, body: Rect, clip: Rect) -> Result<()> {
        self.live()?;
        if !body.valid() || !clip.valid() || !self.panel_mode {
            return Err(Error::InvalidGeometry);
        }
        self.shared.slot_size.set([body.w, body.h]);
        if !self.shared.ready.get() {
            return Ok(());
        }
        self.prepare_panel_document(id)?;
        self.shared.resize(body.w, body.h);
        if !self.shared.slot_painted.get() {
            self.shared.mark_paint();
            return Ok(());
        }
        self.panel_frame = Some((body, clip.intersection(body)));
        let viewport = Rect::new(0., 0., body.w, body.h);
        let mut layouts = self.shared.layouts.borrow_mut();
        if layouts.get(id).is_none_or(|(_, rect, _)| *rect != viewport) {
            let sequence = self.shared.layout_sequence.get() + 1;
            self.shared.layout_sequence.set(sequence);
            layouts.clear();
            layouts.insert(id.to_owned(), (sequence, viewport, true));
        }
        drop(layouts);
        self.set_regions_with_transparent_overlays(vec![viewport], Vec::new())?;
        self.set_content_regions(None)?;
        self.shared.panels.borrow_mut().viewport = viewport;
        self.shared.geometry_dirty.set(false);
        Ok(())
    }
    pub fn set_corner_radius(&mut self, radius: f64) {
        self.corner_radius = if radius.is_finite() {
            radius.max(0.)
        } else {
            0.
        };
    }
    pub fn set_regions_with_transparent_overlays(
        &mut self,
        panels: Vec<Rect>,
        overlays: Vec<Rect>,
    ) -> Result<()> {
        if self
            .shared
            .panels
            .borrow_mut()
            .set_regions_with_transparent_overlays(panels, overlays)?
        {
            self.shared.geometry_dirty.set(true);
        }
        Ok(())
    }
    pub fn set_content_regions(&mut self, content: Option<Vec<Rect>>) -> Result<()> {
        if content
            .as_ref()
            .is_some_and(|r| r.len() > 256 || r.iter().any(|rect| !rect.valid()))
        {
            return Err(Error::InvalidGeometry);
        }
        if self.content != content {
            self.content = content;
            self.shared.geometry_dirty.set(true);
        }
        Ok(())
    }
    pub fn ground_covers(&self, x: f64, y: f64) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        if let Some(content) = &self.content
            && !content.iter().any(|r| r.contains(x, y))
        {
            return false;
        }
        let panels = self.shared.panels.borrow();
        let visible = panels.visible();
        panels
            .fill_regions
            .as_deref()
            .unwrap_or(&visible)
            .iter()
            .any(|r| r.contains(x, y))
    }
    pub fn set_bodies(&mut self, bodies: Vec<(String, Rect)>) {
        if bodies.iter().all(|(_, r)| r.valid()) {
            self.bodies = Some(bodies);
        }
    }
    pub fn set_body_fades(&mut self, fades: Vec<(Rect, [f64; 2])>) {
        self.body_fades = fades
            .into_iter()
            .filter(|(r, _)| r.valid())
            .take(256)
            .collect();
    }
    pub fn set_fill(&mut self, fill: Option<[f64; 4]>) {
        self.fill = fill.filter(|rgba| rgba.iter().all(|v| v.is_finite()));
    }
    pub fn panel_build_snapshot(
        &mut self,
        id: &str,
        revision: u64,
        live_alpha: f32,
    ) -> (bool, Option<(Rect, LinuxPanelImage)>) {
        let _ = (revision, live_alpha);
        if !id.is_empty()
            && let Some((_, rect, _)) = self.shared.layouts.borrow().get(id).copied()
            && rect.valid()
        {
            self.snapshot_targets.insert(id.into(), rect);
        }
        (true, None)
    }
    pub fn forget_panel_snapshot(&mut self, id: &str) {
        self.snapshot_targets.remove(id);
    }
    pub fn finish_panel_build(&mut self, id: &str) {
        self.snapshot_targets.remove(id);
    }
    pub fn panel_layout_applied(&self, id: &str, rect: Rect) -> bool {
        self.shared
            .layouts
            .borrow()
            .get(id)
            .is_some_and(|(_, placed, applied)| *placed == rect && *applied)
    }
    /// Lays contributions out on the shared page (the mac host's
    /// `place_panels`): each changed placement waits for the page's ack.
    pub fn place_panels(
        &mut self,
        panels: Vec<(String, Rect)>,
        freeze: &BTreeSet<String>,
    ) -> Result<()> {
        self.live()?;
        if !self.shared.ready.get() {
            return Ok(());
        }
        let mut layouts = self.shared.layouts.borrow().clone();
        let mut stale = self.shared.stale_layouts.borrow().clone();
        let mut retiring = self.shared.retiring_layouts.borrow().clone();
        let active: Vec<String> = panels.iter().map(|(id, _)| id.clone()).collect();
        let visibility = self.shared.visibility_sequence.get() + 1;
        let mut retired = false;
        layouts.retain(|id, (_, rect, _)| {
            if active.contains(id) {
                return true;
            }
            retired = true;
            let mut footprint = stale
                .remove(id)
                .map_or(*rect, |old| covering_rect(old, *rect));
            if let Some((_, old)) = retiring.get(id) {
                footprint = covering_rect(*old, footprint);
            }
            retiring.insert(id.clone(), (visibility, footprint));
            false
        });
        let mut changed = vec![];
        for (id, rect) in panels {
            if !rect.valid() || id.is_empty() {
                return Err(Error::InvalidGeometry);
            }
            let previous = layouts.get(&id);
            if freeze.contains(&id) && self.snapshot_targets.contains_key(&id) {
                continue;
            }
            if !retired && previous.is_some_and(|(_, old, _)| *old == rect) {
                continue;
            }
            if let Some((_, old, _)) = previous {
                stale
                    .entry(id.clone())
                    .and_modify(|r| *r = covering_rect(*r, *old))
                    .or_insert(*old);
            }
            let generation = self.shared.layout_sequence.get() + 1;
            self.shared.layout_sequence.set(generation);
            layouts.insert(id.clone(), (generation, rect, false));
            changed.push(json!({"id":id,"generation":generation,"rect":rect}));
        }
        if retired || !changed.is_empty() {
            self.shared.send(json!({"kind":"panel_layout","panel":0,
                "placements":changed,"active":active,"sequence":visibility}))?;
            self.shared.visibility_sequence.set(visibility);
            self.shared.geometry_dirty.set(true);
        }
        *self.shared.layouts.borrow_mut() = layouts;
        *self.shared.stale_layouts.borrow_mut() = stale;
        *self.shared.retiring_layouts.borrow_mut() = retiring;
        Ok(())
    }
    pub fn panel_layouts_settled(&self) -> bool {
        self.shared
            .layouts
            .borrow()
            .values()
            .all(|(_, _, applied)| *applied)
    }
    pub fn panel_uses_snapshot(&self, id: &str) -> bool {
        self.snapshot_targets.contains_key(id)
    }
    /// Whether the page covers (x, y) in panel `id`, and the RGBA presented
    /// there.
    pub fn presented_panel_probe(&self, id: &str, x: f64, y: f64) -> (bool, Option<Vec<u8>>) {
        if let Some(renderers) = &self.renderers
            && let Some(mirror) = renderers.views.get(id)
            && let Some((body, clip)) = mirror.page.panel_frame
            && clip.contains(x, y)
        {
            let pixel = mirror
                .page
                .shared
                .frame
                .borrow()
                .as_ref()
                .and_then(|f| f.rgba_at(x - body.x, y - body.y));
            return (true, pixel.map(Vec::from));
        }
        let covered = self
            .shared
            .layouts
            .borrow()
            .get(id)
            .is_some_and(|(_, r, _)| r.contains(x, y))
            || self.ground_covers(x, y);
        let pixel = covered
            .then(|| {
                self.shared
                    .frame
                    .borrow()
                    .as_ref()
                    .and_then(|f| f.rgba_at(x, y))
            })
            .flatten();
        (covered, pixel.map(Vec::from))
    }
    /// Keep the stage outside panel bodies the page may still paint.
    pub fn panel_safe_stage(&self, stage: Rect) -> Vec<Rect> {
        if !stage.valid() || stage.w <= 0. || stage.h <= 0. {
            return vec![];
        }
        let layouts = self.shared.layouts.borrow();
        let stale = self.shared.stale_layouts.borrow();
        let retiring = self.shared.retiring_layouts.borrow();
        let cuts: Vec<Rect> = stale
            .values()
            .copied()
            .chain(retiring.values().map(|(_, r)| *r))
            .chain(
                self.snapshot_targets
                    .keys()
                    .filter_map(|id| layouts.get(id).map(|(_, r, _)| *r)),
            )
            .collect();
        cuts.iter().fold(vec![stage], |regions, cut| {
            regions
                .into_iter()
                .flat_map(|r| subtract(r, *cut))
                .collect()
        })
    }
    /// The full window viewport (origin 0, 0): sizes the stage page.
    pub fn present(&mut self, viewport: Rect) -> Result<()> {
        self.live()?;
        if !viewport.valid() || viewport.x != 0. || viewport.y != 0. {
            return Err(Error::InvalidGeometry);
        }
        self.shared.panels.borrow_mut().viewport = viewport;
        if !self.panel_mode {
            self.shared.resize(viewport.w, viewport.h);
        }
        // The panel holding the keyboard stopped showing: the app takes it.
        if let (Some(Target::Stage), Some(content)) = (&self.keyboard, &self.content)
            && content.is_empty()
        {
            self.release_keyboard();
        }
        self.shared.geometry_dirty.set(false);
        Ok(())
    }
    pub fn composition_dirty(&self) -> bool {
        self.shared.geometry_dirty.get()
    }
    /// Offscreen WebKit views are never occluded or throttled; jobs nest.
    pub fn begin_background_job(&mut self, _park: bool) -> Result<()> {
        self.live()?;
        self.job_count = self.job_count.checked_add(1).ok_or(Error::InvalidRequest)?;
        Ok(())
    }
    pub fn end_background_job(&mut self) {
        self.job_count = self.job_count.saturating_sub(1);
    }
    pub fn trust(&self) -> &Trust {
        &self.shared.trust
    }
    pub fn data_store_key(&self) -> &str {
        &self.data_store
    }
    pub fn page_bytes(&self) -> usize {
        self.page_bytes
    }
    /// Whether the page has applied its bundle and answered `ready`.
    pub fn is_ready(&self) -> bool {
        self.shared.ready.get()
    }

    /// What the shell draws for this realm: the stage page through its
    /// regions (when not a panel renderer itself) and each attached panel
    /// renderer through its body's clip.
    pub fn layers(&self) -> Vec<PageLayer> {
        let mut layers = Vec::new();
        if !self.panel_mode
            && let Some(image) = self.shared.frame.borrow().clone()
        {
            let clips: Vec<Rect> = match &self.content {
                Some(content) if self.renderers.is_some() => content.clone(),
                _ => self.shared.panels.borrow().visible(),
            };
            if !clips.is_empty() {
                let size = [
                    image.width as f64 / image.scale,
                    image.height as f64 / image.scale,
                ];
                layers.push(PageLayer {
                    panel: None,
                    image,
                    origin: [0., 0.],
                    size,
                    clips,
                    fill: None,
                    radius: 0.,
                    cursor: self.shared.cursor.get(),
                });
            }
        }
        if let Some(renderers) = &self.renderers {
            for (id, mirror) in &renderers.views {
                let page = &mirror.page;
                let (true, Some((body, clip)), Some(image)) = (
                    page.panel_is_attached(),
                    page.panel_frame,
                    page.shared.frame.borrow().clone(),
                ) else {
                    continue;
                };
                let size = [
                    image.width as f64 / image.scale,
                    image.height as f64 / image.scale,
                ];
                layers.push(PageLayer {
                    panel: Some(id.clone()),
                    image,
                    origin: [body.x, body.y],
                    size,
                    clips: vec![clip],
                    fill: page.fill,
                    radius: page.corner_radius,
                    cursor: page.shared.cursor.get(),
                });
            }
        }
        layers
    }

    fn target_at(&self, x: f64, y: f64) -> Option<Target> {
        if let Some(renderers) = &self.renderers {
            for (id, mirror) in &renderers.views {
                if mirror.page.panel_is_attached()
                    && mirror
                        .page
                        .panel_frame
                        .is_some_and(|(_, clip)| clip.contains(x, y))
                {
                    return Some(Target::Panel(id.clone()));
                }
            }
        }
        if self.panel_mode || !self.shared.ready.get() {
            return None;
        }
        let inside = match &self.content {
            Some(content) if self.renderers.is_some() => content.iter().any(|r| r.contains(x, y)),
            _ => self
                .shared
                .panels
                .borrow()
                .visible()
                .iter()
                .any(|r| r.contains(x, y)),
        };
        inside.then_some(Target::Stage)
    }

    fn target_page(&self, target: &Target) -> Option<(&LinuxDomHost, [f64; 2])> {
        match target {
            Target::Stage => Some((self, [0., 0.])),
            Target::Panel(id) => {
                let mirror = self.renderers.as_ref()?.views.get(id)?;
                let (body, _) = mirror.page.panel_frame?;
                Some((&mirror.page, [body.x, body.y]))
            }
        }
    }

    fn set_keyboard(&mut self, target: Option<Target>) {
        if self.keyboard == target {
            return;
        }
        if let Some(old) = self.keyboard.take()
            && let Some((page, _)) = self.target_page(&old)
        {
            crate::linux_input::focus(page.shared.window.upcast_ref(), &page.shared.web, false);
            page.shared.mark_paint();
        }
        if let Some(new) = &target
            && let Some((page, _)) = self.target_page(new)
        {
            crate::linux_input::focus(page.shared.window.upcast_ref(), &page.shared.web, true);
        }
        self.keyboard = target;
    }

    fn release_keyboard(&mut self) {
        self.set_keyboard(None);
    }

    /// Ends every press, hover and keyboard hold (window deactivated, page
    /// gone): held keys are released in the page that took them.
    pub fn release_input(&mut self) {
        for (key, target) in std::mem::take(&mut self.pressed) {
            if let Some((page, _)) = self.target_page(&target)
                && page.shared.ready.get()
            {
                crate::linux_input::dispatch(
                    page.shared.window.upcast_ref(),
                    &page.shared.web,
                    &PageInput::Key {
                        down: false,
                        key,
                        text: None,
                        modifiers: Default::default(),
                    },
                );
            }
        }
        if let Some(old) = self.hover.take()
            && let Some((page, _)) = self.target_page(&old)
        {
            crate::linux_input::leave(&page.shared.web);
            page.shared.cursor.set(PageCursor::Arrow);
        }
        self.grab = None;
        self.release_keyboard();
    }

    /// Whether `target`'s page can take input now.
    fn live_target(&self, target: &Target) -> bool {
        self.target_page(target).is_some_and(|(page, _)| {
            page.shared.ready.get() && !page.shared.crashed.get() && !page.shared.closed.get()
        }) && match target {
            Target::Stage => !self.panel_mode,
            Target::Panel(_) => true,
        }
    }

    /// Whether a page of this realm holds the keyboard (after a press in it).
    pub fn holds_keyboard(&self) -> bool {
        self.keyboard.is_some()
    }

    /// Delivers the shell's pointer or key input to the page under it (or
    /// holding the press or keyboard). `false`: no page here; the shell's own
    /// views take it. A press outside every page releases the keyboard.
    pub fn dispatch_input(&mut self, input: &PageInput) -> bool {
        if self.shared.closed.get() {
            return false;
        }
        // Holds on a page that went (crashed, retired, closed) end here.
        let stale: Vec<Target> = [&self.grab, &self.keyboard, &self.hover]
            .into_iter()
            .flatten()
            .filter(|t| !self.live_target(t))
            .cloned()
            .collect();
        for target in stale {
            for held in [&mut self.grab, &mut self.keyboard, &mut self.hover] {
                if held.as_ref() == Some(&target) {
                    *held = None;
                }
            }
        }
        let gone: Vec<String> = self
            .pressed
            .iter()
            .filter(|(_, target)| !self.live_target(target))
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            self.pressed.remove(&key);
        }
        let target = match input {
            PageInput::Key {
                down: true,
                key,
                modifiers,
                ..
            } => {
                if !crate::page_takes_key(key, *modifiers) {
                    return false;
                }
                self.keyboard.clone()
            }
            // A release goes where its press went; one the page never saw
            // stays with the app.
            PageInput::Key {
                down: false, key, ..
            } => self.pressed.remove(key),
            _ => {
                let (x, y) = input.position().unwrap_or_default();
                self.grab.clone().or_else(|| self.target_at(x, y))
            }
        };
        if let PageInput::Up { .. } = input {
            self.grab = None;
        }
        if let PageInput::Down { .. } = input {
            self.set_keyboard(target.clone());
        }
        if matches!(input, PageInput::Move { .. }) && self.hover != target {
            if let Some(old) = self.hover.take()
                && let Some((page, _)) = self.target_page(&old)
            {
                crate::linux_input::leave(&page.shared.web);
                page.shared.cursor.set(PageCursor::Arrow);
                page.shared.mark_paint();
            }
            self.hover = target.clone();
        }
        let Some(target) = target else {
            return false;
        };
        let Some((page, [ox, oy])) = self.target_page(&target) else {
            return false;
        };
        let local = input.offset(ox, oy, page.shared.zoom());
        crate::linux_input::dispatch(page.shared.window.upcast_ref(), &page.shared.web, &local);
        page.shared.mark_paint();
        match input {
            PageInput::Down { .. } => self.grab = Some(target),
            PageInput::Key {
                down: true, key, ..
            } => {
                self.pressed.insert(key.clone(), target);
            }
            _ => {}
        }
        true
    }

    /// The cursor the page under the pointer asks for.
    pub fn cursor(&self) -> Option<PageCursor> {
        let (page, _) = self.target_page(self.hover.as_ref()?)?;
        Some(page.shared.cursor.get())
    }

    fn close_sheets(&self) {
        for (window, _) in self.shared.sheets.borrow_mut().drain(..) {
            // SAFETY: the sheet window is ours and nothing else holds it.
            unsafe { window.destroy() };
        }
    }
}

/// One capture: a WebKit snapshot at the page's current size. A snapshot
/// taken before the last resize reached the page is taken again (bounded).
fn capture_snapshot(
    page: Weak<Shared>,
    generation: Generation,
    crop: Option<Rect>,
    sender: std::sync::mpsc::SyncSender<Result<Vec<u8>>>,
    attempt: u32,
) {
    let Some(shared) = page.upgrade() else {
        let _ = sender.try_send(Err(Error::StaleGeneration));
        return;
    };
    let scale = shared.scale.get();
    let expected = shared.frame_size();
    shared.web.snapshot(
        SnapshotRegion::Visible,
        SnapshotOptions::TRANSPARENT_BACKGROUND,
        None::<&gio::Cancellable>,
        move |result| {
            let live = page.upgrade().filter(|p| {
                !p.closed.get() && !p.crashed.get() && p.channel.borrow().generation == generation
            });
            let Some(live) = live else {
                let _ = sender.try_send(Err(Error::StaleGeneration));
                return;
            };
            let failed = Error::Unsupported("WebKit snapshot failed");
            let image = result
                .ok()
                .and_then(|surface| LinuxPanelImage::from_surface(surface, scale));
            let current = live.frame_size();
            let stale = image
                .as_ref()
                .is_none_or(|i| (i.width, i.height) != expected || current != expected);
            if stale && attempt < CAPTURE_RETRIES {
                glib::timeout_add_local_once(FRAME_INTERVAL, move || {
                    capture_snapshot(page, generation, crop, sender, attempt + 1)
                });
                return;
            }
            let result = image
                .ok_or(failed)
                .and_then(|image| match crop {
                    Some(rect) => image
                        .crop(rect)
                        .ok_or(Error::Unsupported("WebKit snapshot failed")),
                    None => Ok(image),
                })
                .and_then(|image| image.png());
            let _ = sender.try_send(result);
        },
    );
}

fn subtract(r: Rect, cut: Rect) -> Vec<Rect> {
    let hit = r.intersection(cut);
    if hit.w <= 0. || hit.h <= 0. {
        return vec![r];
    }
    [
        Rect::new(r.x, r.y, r.w, hit.y - r.y),
        Rect::new(r.x, hit.y + hit.h, r.w, r.y + r.h - hit.y - hit.h),
        Rect::new(r.x, hit.y, hit.x - r.x, hit.h),
        Rect::new(hit.x + hit.w, hit.y, r.x + r.w - hit.x - hit.w, hit.h),
    ]
    .into_iter()
    .filter(|p| p.valid() && p.w > 0. && p.h > 0.)
    .collect()
}

impl Drop for LinuxDomHost {
    fn drop(&mut self) {
        self.shared.closed.set(true);
        if let Some((request, _)) = self.shared.pending.borrow_mut().take() {
            fail(&request);
        }
        self.close_sheets();
        ROUTES.with_borrow_mut(|routes| routes.remove(&self.shared.token));
        self.shared.web.stop_loading();
        // SAFETY: the offscreen window is this host's; dropping it ends the page.
        unsafe { self.shared.window.destroy() };
    }
}

impl DomPanelHost for LinuxDomHost {
    fn generation(&self) -> Generation {
        self.shared.channel.borrow().generation
    }
    fn create(&mut self, panel: PanelSpec) -> Result<()> {
        self.live()?;
        if panel.id == 0 || panel.id > pm_remote_dom::protocol::MAX_ID {
            return Err(Error::InvalidRequest);
        }
        if !self.shared.panels.borrow().items.is_empty() {
            return Err(Error::DuplicatePanel);
        }
        if self.shared.ready.get() {
            self.shared
                .send(json!({"kind":"create","panel":panel.id,"label":panel.label}))?;
        }
        self.shared.panels.borrow_mut().create(panel)
    }
    fn attach(&mut self, id: PanelId, slot: PanelSlot) -> Result<()> {
        self.check(self.generation(), id)?;
        if !slot.bounds.valid() || !slot.clip.valid() {
            return Err(Error::InvalidGeometry);
        }
        if self.shared.panels.borrow().items[&id].slot.as_ref() == Some(&slot) {
            return Ok(());
        }
        if self.shared.ready.get() {
            self.shared
                .send(json!({"kind":"slot","panel":id,"slot":slot}))?;
        }
        self.shared.panels.borrow_mut().get(id)?.slot = Some(slot);
        self.shared.geometry_dirty.set(true);
        Ok(())
    }
    fn detach(&mut self, id: PanelId) -> Result<()> {
        self.check(self.generation(), id)?;
        self.release_keyboard();
        if self.shared.ready.get() {
            self.shared
                .send(json!({"kind":"slot","panel":id,"slot":Value::Null}))?;
        }
        self.shared.panels.borrow_mut().get(id)?.slot = None;
        self.shared.geometry_dirty.set(true);
        Ok(())
    }
    fn destroy(&mut self, id: PanelId) -> Result<()> {
        self.check(self.generation(), id)?;
        self.release_keyboard();
        if self.shared.ready.get() {
            self.shared.send(json!({"kind":"destroy","panel":id}))?;
        }
        self.shared.panels.borrow_mut().items.remove(&id);
        self.shared.geometry_dirty.set(true);
        Ok(())
    }
    fn apply(&mut self, generation: Generation, id: PanelId, batch: Value) -> Result<()> {
        self.check(generation, id)?;
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        if let Some(renderers) = self.renderers.as_mut() {
            let admitted: Batch =
                serde_json::from_value(batch).map_err(|_| Error::InvalidRequest)?;
            let mut primary = admitted.clone();
            primary.caused_by = renderers.feedback.local_input(None, primary.caused_by);
            self.shared
                .send(json!({"kind":"batch","panel":id,"batch":primary}))?;
            renderers.document.apply(&admitted);
            for mirror in renderers
                .views
                .values_mut()
                .chain(renderers.warm.panes().map(|(_, pane)| pane))
            {
                mirror
                    .batches
                    .push_back((admitted.clone(), Some(admitted.seq)));
            }
        } else {
            self.shared
                .send(json!({"kind":"batch","panel":id,"batch":batch}))?;
        }
        Ok(())
    }
    fn focus(&mut self, id: PanelId, node: Option<u64>) -> Result<()> {
        self.check(self.generation(), id)?;
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        if self.shared.panels.borrow().items[&id].slot.is_none() {
            return Err(Error::Forbidden);
        }
        self.shared
            .send(json!({"kind":"focus","panel":id,"node":node}))
    }
}

/// Source-compatible host name used by the application shell.
pub type MacDomHost = LinuxDomHost;
