//! Linux presentation host for V8-owned DOM panels.
//!
//! The protocol and geometry boundary is the production one; presentation is
//! deliberately headless until a WebKitGTK/Chromium process backend is connected.
//! Calls are admitted and validated here, while operations requiring real pixels
//! finish with explicit unsupported diagnostics instead of pretending to render.
use crate::{
    CanvasFrame, CaptureTicket, DomPanelHost, Error, Generation, HostEvent, PageFace, PanelId,
    PanelSlot, PanelSpec, Rect, Result, SyncHandler, Trust, canvas::CanvasResources,
    contract::Panels,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Mutex,
};

/// A deferred platform-window call. Linux has no AppKit sheet queue; the type
/// remains so platform callers can keep one policy boundary.
pub type SheetCall = Box<dyn FnOnce()>;
#[derive(Clone, Copy)]
pub struct SheetGate {
    pub begin: fn(*mut std::ffi::c_void, *mut std::ffi::c_void, SheetCall, SheetCall) -> bool,
    pub forget: fn(*mut std::ffi::c_void),
}
static SHEET_GATE: Mutex<Option<SheetGate>> = Mutex::new(None);
/// Linux rendering is headless. Accept the process-wide gate for API
/// compatibility; no window is created or shown by this crate.
pub fn set_sheet_gate(gate: SheetGate) {
    *SHEET_GATE.lock().unwrap() = Some(gate);
}

/// Opaque per-extension storage identity for the future Linux browser backend.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct LinuxDataStore(String);
/// Registry preserving the macOS host's ownership semantics: trusted pages are
/// ephemeral, Store extensions receive stable distinct storage identities.
#[derive(Default)]
pub struct StoreDataStores {
    stores: BTreeMap<String, LinuxDataStore>,
}
impl StoreDataStores {
    fn get_for(
        &mut self,
        trust: &Trust,
        identity: Option<&pm_store_host::identity::DataStoreIdentity>,
    ) -> LinuxDataStore {
        match trust {
            Trust::Trusted => LinuxDataStore(String::new()),
            Trust::Store { extension, .. } => self
                .stores
                .entry(
                    identity
                        .map(|id| format!("profile:{}", id.key))
                        .unwrap_or_else(|| format!("legacy:{extension}")),
                )
                .or_insert_with_key(|key| LinuxDataStore(key.clone()))
                .clone(),
        }
    }
}

/// Shared cache of detached panel bitmaps. The headless backend has no pixels,
/// but keeping the object preserves the shell's ownership and invalidation flow.
#[derive(Clone, Default)]
pub struct PanelSnapshotCache;

fn unsupported_capture<T>() -> CaptureTicket<T> {
    let (sender, ticket) = crate::capture::ticket();
    let _ = sender.try_send(Err(Error::Unsupported("linux_webview_unavailable")));
    ticket
}

fn valid_slot(slot: &PanelSlot) -> bool {
    slot.bounds.valid() && slot.clip.valid()
}

/// Placeholder bitmap type returned by snapshot APIs once a Linux renderer exists.
#[derive(Clone, Debug)]
pub struct LinuxPanelImage;

/// Headless Linux implementation of the compat host contract.
///
/// Generic constructor/view arguments mirror the macOS main-thread and NSView
/// parameters without naming macOS-only types. A future WebKitGTK/Chromium
/// backend can be attached behind this object without changing the V8-facing
/// admission API.
pub struct LinuxDomHost {
    trust: Trust,
    handler: Rc<dyn SyncHandler>,
    generation: Generation,
    panels: Panels,
    specs: BTreeMap<PanelId, PanelSpec>,
    ready: bool,
    closed: bool,
    canvases: CanvasResources,
    fonts: BTreeMap<String, PageFace>,
    content: Option<Vec<Rect>>,
    fill: Option<[f64; 4]>,
    bodies: Option<Vec<(String, Rect)>>,
    body_fades: Vec<(Rect, [f64; 2])>,
    corner_radius: f64,
    layouts: BTreeMap<String, (u64, Rect, bool)>,
    layout_sequence: u64,
    snapshot_targets: BTreeMap<String, Rect>,
    geometry_dirty: bool,
    job_count: u32,
    data_store: LinuxDataStore,
    page_bytes: usize,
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
    /// Create a headless remote-DOM document. `marker` is intentionally generic:
    /// Linux shells may pass their own main-thread evidence (or `()` headlessly).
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
        if page_bundle.len() > crate::MAX_MESSAGE_BYTES * 16 {
            return Err(Error::InvalidRequest);
        }
        let data_store = stores.get_for(&trust, identity);
        Ok(Self {
            trust,
            handler,
            generation: 1,
            panels: Panels::default(),
            specs: BTreeMap::new(),
            ready: true,
            closed: false,
            canvases: CanvasResources::default(),
            fonts: BTreeMap::new(),
            content: None,
            fill: None,
            bodies: None,
            body_fades: Vec::new(),
            corner_radius: 0.,
            layouts: BTreeMap::new(),
            layout_sequence: 0,
            snapshot_targets: BTreeMap::new(),
            geometry_dirty: true,
            job_count: 0,
            data_store,
            page_bytes: page_bundle.len(),
        })
    }
    fn live(&self) -> Result<()> {
        if self.closed {
            Err(Error::StaleGeneration)
        } else {
            Ok(())
        }
    }
    fn check(&self, generation: Generation, panel: PanelId) -> Result<()> {
        self.live()?;
        if generation != self.generation {
            return Err(Error::StaleGeneration);
        }
        if !self.specs.contains_key(&panel) {
            return Err(Error::UnknownPanel);
        }
        Ok(())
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
        let _ = self.set_native_style(css, scheme);
    }
    pub fn set_native_style(&self, css: &str, _: pm_design::Scheme) -> Result<()> {
        self.live()?;
        if css.len() > crate::MAX_MESSAGE_BYTES {
            Err(Error::Backpressure)
        } else {
            Ok(())
        }
    }
    /// Capture APIs remain explicit: no real browser pixels exist in the headless backend.
    pub fn inspect_capture(
        &self,
        generation: Generation,
        selector: &str,
        _: bool,
    ) -> Result<CaptureTicket<Value>> {
        if generation != self.generation {
            return Err(Error::StaleGeneration);
        }
        if selector.len() > 4096 {
            return Err(Error::InvalidRequest);
        }
        self.live()?;
        Ok(unsupported_capture())
    }
    pub fn read_contribution(&self, panel: &str) -> Result<CaptureTicket<Value>> {
        self.live()?;
        if panel.is_empty() || panel.len() > 4096 {
            return Err(Error::InvalidRequest);
        }
        Ok(unsupported_capture())
    }
    pub fn capture_png(&self, generation: Generation) -> Result<CaptureTicket<Vec<u8>>> {
        if generation != self.generation {
            return Err(Error::StaleGeneration);
        }
        self.live()?;
        Ok(unsupported_capture())
    }
    pub fn capture_rect_png(&self, rect: Rect) -> Result<CaptureTicket<Vec<u8>>> {
        self.live()?;
        if !rect.valid() {
            return Err(Error::InvalidGeometry);
        }
        Ok(unsupported_capture())
    }
    pub fn capture_panel_png(&self, panel: &str, rect: Rect) -> Result<CaptureTicket<Vec<u8>>> {
        self.live()?;
        if panel.is_empty() || !rect.valid() {
            return Err(Error::InvalidGeometry);
        }
        Ok(unsupported_capture())
    }
    pub fn panel_capture_ready(&self, _: &str, _: Rect) -> bool {
        false
    }
    pub fn add_fonts(&mut self, faces: &[PageFace]) -> Result<()> {
        self.live()?;
        let mut loaded = vec![];
        for face in faces {
            if face.bytes.is_empty() || face.family.is_empty() {
                return Err(Error::InvalidRequest);
            }
            let key = face.key();
            if !self.fonts.contains_key(&key) {
                self.fonts.insert(key.clone(), face.clone());
                loaded.push(key);
            }
        }
        if !loaded.is_empty() {
            self.handler.event(HostEvent::FontsLoaded(loaded));
        }
        Ok(())
    }
    pub fn present_canvas(&mut self, panel: PanelId, frame: &CanvasFrame) -> Result<()> {
        self.check(frame.generation, panel)?;
        self.canvases.insert(frame).map(|_| ())
    }
    /// P-A11Y: the headless backend has no native accessibility tree yet. The
    /// shell's platform view type is supplied by inference so this remains
    /// source-compatible with the macOS host call site.
    pub fn accessibility_view<V: Default>(&self) -> V {
        V::default()
    }
    /// Linux window installation is owned by the shell/backend. Generic view
    /// parameters keep this callable from the same shell code as on macOS.
    pub fn install_below<C, G>(&self, _container: &C, _gpui: &G) {}
    pub fn enable_panel_renderers<P, E>(
        &mut self,
        _parent: &P,
        _editor: &E,
        _snapshots: PanelSnapshotCache,
    ) {
    }
    pub fn set_panel_document_revision(&mut self, _: Option<(u64, u64)>) {}
    pub fn present_panel_renderers(&mut self, _: &[(String, Rect, Rect)]) -> bool {
        false
    }
    pub fn present_dock_panel_renderers(
        &mut self,
        _: &[(String, Rect, Rect)],
        _: &[(String, [f64; 2])],
        _: Option<[f64; 4]>,
        _: f64,
    ) -> bool {
        false
    }
    pub fn warm_panels(&self) -> Vec<(String, std::time::Instant)> {
        vec![]
    }
    pub fn evict_warm_panel(&mut self, _: &str) {}
    pub fn next_panel_expiry(&self) -> Option<std::time::Instant> {
        None
    }
    pub fn service_panel_renderers(&mut self) {}
    pub fn install_panel_below<C, E>(&mut self, _container: &C, _editor: &E) {}
    pub fn panel_is_attached(&self) -> bool {
        false
    }
    pub fn detach_panel_view(&mut self) {}
    pub fn present_panel_view(&mut self, _: &str, body: Rect, clip: Rect) -> Result<()> {
        self.live()?;
        if !body.valid() || !clip.valid() {
            Err(Error::InvalidGeometry)
        } else {
            Ok(())
        }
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
        self.panels
            .set_regions_with_transparent_overlays(panels, overlays)?;
        self.geometry_dirty = true;
        Ok(())
    }
    pub fn set_content_regions(&mut self, content: Option<Vec<Rect>>) -> Result<()> {
        if content
            .as_ref()
            .is_some_and(|r| r.len() > 256 || r.iter().any(|rect| !rect.valid()))
        {
            return Err(Error::InvalidGeometry);
        }
        self.content = content;
        self.geometry_dirty = true;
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
        let visible = self.panels.visible();
        self.panels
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
        let _ = live_alpha.is_finite();
        if !id.is_empty()
            && let Some((_, rect, _)) = self.layouts.get(id).copied()
            && rect.valid()
        {
            self.snapshot_targets.insert(id.into(), rect);
        }
        let _ = revision;
        (true, None)
    }
    pub fn forget_panel_snapshot(&mut self, id: &str) {
        self.snapshot_targets.remove(id);
    }
    pub fn finish_panel_build(&mut self, _: &str) {}
    pub fn panel_layout_applied(&self, id: &str, rect: Rect) -> bool {
        self.layouts
            .get(id)
            .is_some_and(|(_, placed, applied)| *placed == rect && *applied)
    }
    /// Record shell geometry. The headless page acknowledges immediately, so
    /// layout settling semantics remain useful to callers and tests.
    pub fn place_panels(
        &mut self,
        panels: Vec<(String, Rect)>,
        freeze: &BTreeSet<String>,
    ) -> Result<()> {
        self.live()?;
        let active: BTreeSet<String> = panels.iter().map(|(id, _)| id.clone()).collect();
        self.layouts.retain(|id, _| active.contains(id));
        for (id, rect) in panels {
            if !rect.valid() || id.is_empty() {
                return Err(Error::InvalidGeometry);
            }
            if freeze.contains(&id) && self.snapshot_targets.contains_key(&id) {
                continue;
            }
            self.layout_sequence += 1;
            self.layouts.insert(id, (self.layout_sequence, rect, true));
        }
        self.geometry_dirty = true;
        Ok(())
    }
    pub fn panel_layouts_settled(&self) -> bool {
        self.layouts.values().all(|(_, _, applied)| *applied)
    }
    pub fn panel_uses_snapshot(&self, id: &str) -> bool {
        self.snapshot_targets.contains_key(id)
    }
    pub fn presented_panel_probe(&self, id: &str, x: f64, y: f64) -> (bool, Option<Vec<u8>>) {
        let covered = self
            .layouts
            .get(id)
            .is_some_and(|(_, r, _)| r.contains(x, y))
            || self.ground_covers(x, y);
        (covered, None)
    }
    /// Keep the stage outside panel bodies. This is a conservative rectangular
    /// subtraction for a headless compositor.
    pub fn panel_safe_stage(&self, stage: Rect) -> Vec<Rect> {
        if !stage.valid() || stage.w <= 0. || stage.h <= 0. {
            return vec![];
        }
        let mut regions = vec![stage];
        for (_, rect, _) in self.layouts.values() {
            let mut next = vec![];
            for r in regions {
                let hit = r.intersection(*rect);
                if hit.w <= 0. || hit.h <= 0. {
                    next.push(r);
                    continue;
                }
                for part in [
                    Rect::new(r.x, r.y, r.w, hit.y - r.y),
                    Rect::new(r.x, hit.y + hit.h, r.w, r.y + r.h - hit.y - hit.h),
                    Rect::new(r.x, hit.y, hit.x - r.x, hit.h),
                    Rect::new(hit.x + hit.w, hit.y, r.x + r.w - hit.x - hit.w, hit.h),
                ] {
                    if part.valid() && part.w > 0. && part.h > 0. {
                        next.push(part);
                    }
                }
            }
            regions = next;
        }
        regions
    }
    pub fn present(&mut self, viewport: Rect) -> Result<()> {
        self.live()?;
        if !viewport.valid() || viewport.x != 0. || viewport.y != 0. {
            return Err(Error::InvalidGeometry);
        }
        self.panels.viewport = viewport;
        self.geometry_dirty = false;
        Ok(())
    }
    pub fn composition_dirty(&self) -> bool {
        self.geometry_dirty
    }
    pub fn begin_background_job(&mut self, _: bool) -> Result<()> {
        self.live()?;
        self.job_count = self.job_count.checked_add(1).ok_or(Error::InvalidRequest)?;
        Ok(())
    }
    pub fn end_background_job(&mut self) {
        self.job_count = self.job_count.saturating_sub(1);
    }
    pub fn trust(&self) -> &Trust {
        &self.trust
    }
    pub fn data_store_key(&self) -> &str {
        &self.data_store.0
    }
    pub fn page_bytes(&self) -> usize {
        self.page_bytes
    }
}
impl Drop for LinuxDomHost {
    fn drop(&mut self) {
        self.closed = true;
    }
}
impl DomPanelHost for LinuxDomHost {
    fn generation(&self) -> Generation {
        self.generation
    }
    fn create(&mut self, panel: PanelSpec) -> Result<()> {
        self.live()?;
        if panel.id == 0 || panel.id > pm_remote_dom::protocol::MAX_ID {
            return Err(Error::InvalidRequest);
        }
        if self.specs.contains_key(&panel.id) {
            return Err(Error::DuplicatePanel);
        }
        self.specs.insert(panel.id, panel.clone());
        self.panels.items.insert(
            panel.id,
            crate::contract::Panel {
                #[cfg(target_os = "macos")]
                spec: panel,
                slot: None,
            },
        );
        Ok(())
    }
    fn attach(&mut self, panel: PanelId, slot: PanelSlot) -> Result<()> {
        self.live()?;
        if !valid_slot(&slot) {
            return Err(Error::InvalidGeometry);
        }
        let item = self
            .panels
            .items
            .get_mut(&panel)
            .ok_or(Error::UnknownPanel)?;
        item.slot = Some(slot);
        self.geometry_dirty = true;
        Ok(())
    }
    fn detach(&mut self, panel: PanelId) -> Result<()> {
        self.live()?;
        let item = self
            .panels
            .items
            .get_mut(&panel)
            .ok_or(Error::UnknownPanel)?;
        item.slot = None;
        self.geometry_dirty = true;
        Ok(())
    }
    fn destroy(&mut self, panel: PanelId) -> Result<()> {
        self.live()?;
        if self.specs.remove(&panel).is_none() || self.panels.items.remove(&panel).is_none() {
            return Err(Error::UnknownPanel);
        }
        self.geometry_dirty = true;
        Ok(())
    }
    fn apply(&mut self, generation: Generation, panel: PanelId, batch: Value) -> Result<()> {
        self.check(generation, panel)?;
        if serde_json::to_vec(&batch)
            .map_err(|_| Error::InvalidRequest)?
            .len()
            > crate::MAX_REMOTE_DOM_BATCH_BYTES
        {
            return Err(Error::Backpressure);
        }
        // Admission succeeds; there is deliberately no silent DOM execution here.
        Ok(())
    }
    fn focus(&mut self, panel: PanelId, _: Option<u64>) -> Result<()> {
        self.check(self.generation, panel)
    }
}

/// Source-compatible host name used by the application shell. On Linux this is
/// the headless implementation above rather than AppKit/WKWebView.
pub type MacDomHost = LinuxDomHost;

pub mod visual {
    /// Opaque headless visual-reply window token.
    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct VisualWindow {
        reply: String,
    }
    /// Reuse one visual token per reply. No HTML is executed in the headless
    /// backend; embedding shells can replace this with WebKitGTK/Chromium IPC.
    pub fn show<P>(
        _parent: Option<&P>,
        reply: &str,
        _title: &str,
        document: &str,
        height: f64,
    ) -> VisualWindow {
        let _ = (document.len(), height.is_finite());
        VisualWindow {
            reply: reply.into(),
        }
    }
}
