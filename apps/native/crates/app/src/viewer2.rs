//! Viewer output, channels, overlays and popout transport. The macOS
//! implementation is AppKit/CAMetalLayer-backed; Linux keeps the same viewer
//! policy and transport seams while presentation is GPUI/wgpu-owned.
#[cfg(target_os = "macos")]
mod viewer2_macos;
#[cfg(target_os = "macos")]
pub use viewer2_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux_impl {
    use crate::session::Controller;
    use gpui::{App, Context};
    use pm_engine_service::{Channels, MediaMode, OverlayGeometry, OverlayLine, color::Mastering};
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    /// The viewer's output transform. SDR keeps the default extended-linear P3
    /// output; PQ and HLG use the engine's explicit mastering transform.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum OutputMode {
        #[default]
        Sdr,
        Edr,
        Pq,
        Hlg,
    }
    pub const SOURCE_PEAK: f32 = 1000.;
    pub const TARGET_PEAK: f32 = 1000.;
    impl OutputMode {
        pub const ALL: [OutputMode; 4] = [Self::Sdr, Self::Edr, Self::Pq, Self::Hlg];
        pub fn parse(s: &str) -> Option<Self> {
            match s.to_ascii_lowercase().as_str() {
                "sdr" | "linear" | "p3" => Some(Self::Sdr),
                "edr" => Some(Self::Edr),
                "pq" | "hdr10" | "st2084" => Some(Self::Pq),
                "hlg" => Some(Self::Hlg),
                _ => None,
            }
        }
        pub fn name(self) -> &'static str {
            match self {
                Self::Sdr => "sdr",
                Self::Edr => "edr",
                Self::Pq => "pq",
                Self::Hlg => "hlg",
            }
        }
        pub fn label(self) -> &'static str {
            match self {
                Self::Sdr => "SDR (Extended Linear P3)",
                Self::Edr => "HDR EDR (Extended Linear P3)",
                Self::Pq => "HDR PQ (BT.2100)",
                Self::Hlg => "HDR HLG (BT.2100)",
            }
        }
        pub fn mastering(self) -> Mastering {
            match self {
                Self::Sdr => Mastering::LinearP3,
                Self::Edr => Mastering::Edr,
                Self::Pq => Mastering::Pq {
                    source_peak: SOURCE_PEAK,
                    target_peak: TARGET_PEAK,
                },
                Self::Hlg => Mastering::Hlg {
                    source_peak: SOURCE_PEAK,
                    target_peak: TARGET_PEAK,
                },
            }
        }
        pub fn from_env() -> Self {
            std::env::var("PM_NATIVE_VIEWER_OUTPUT")
                .ok()
                .and_then(|s| Self::parse(&s))
                .unwrap_or_default()
        }
    }

    pub const ACTION_SAFE: f32 = 0.93;
    pub const TITLE_SAFE: f32 = 0.90;
    const SAFE_COLOR: [f32; 4] = [0.75, 0.75, 0.75, 0.7];
    const GIZMO_WAIT_AT_MOST: std::time::Duration = std::time::Duration::from_secs(1);
    const GUIDE_COLOR: [f32; 4] = [0.05, 0.35, 1.0, 0.7];

    fn rect(lines: &mut Vec<OverlayLine>, scale: f32, color: [f32; 4]) {
        let (a, b) = ((1. - scale) / 2., (1. + scale) / 2.);
        for ends in [[a, a, b, a], [b, a, b, b], [b, b, a, b], [a, b, a, a]] {
            lines.push(OverlayLine { ends, color });
        }
    }
    pub fn overlay_lines(safe: bool, guides: bool) -> Vec<OverlayLine> {
        let mut lines = vec![];
        if safe {
            rect(&mut lines, ACTION_SAFE, SAFE_COLOR);
            rect(&mut lines, TITLE_SAFE, SAFE_COLOR);
        }
        if guides {
            for third in [1. / 3., 2. / 3.] {
                lines.push(OverlayLine {
                    ends: [third, 0., third, 1.],
                    color: GUIDE_COLOR,
                });
                lines.push(OverlayLine {
                    ends: [0., third, 1., third],
                    color: GUIDE_COLOR,
                });
            }
            lines.push(OverlayLine {
                ends: [0.48, 0.5, 0.52, 0.5],
                color: GUIDE_COLOR,
            });
            lines.push(OverlayLine {
                ends: [0.5, 0.48, 0.5, 0.52],
                color: GUIDE_COLOR,
            });
        }
        lines
    }
    pub fn engine_quality(
        chosen: pm_panel_viewerchrome::state::Quality,
    ) -> pm_engine_service::Quality {
        use pm_engine_service::Quality as Q;
        use pm_panel_viewerchrome::state::Quality as Chosen;
        match chosen {
            Chosen::Auto => Q::Auto,
            Chosen::Full => Q::Full,
            Chosen::Half => Q::Half,
            Chosen::Quarter => Q::Quarter,
        }
    }

    /// Menu/palette actions. Stable ordering is part of automation.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Action {
        Output(OutputMode),
        Channels(Channels),
        Rulers,
        Grid,
        ClearGuides,
        LockGuides,
        Snapping,
        SafeAreas,
        Guides,
        Popout,
        Media(MediaMode),
        ToggleProxies,
        ApplyLut,
        Interpret(Option<usize>),
        InterpretFootage,
        CleanAperture,
        RenderSelection,
        KeepRendered,
        DeleteRendered,
        Skimming,
        AudioSkimming,
    }
    pub const CHANNELS: [(Channels, &str, &str); 7] = [
        (Channels::Rgb, "RGB", "viewer.showRGB"),
        (Channels::Red, "Red", "viewer.showRed"),
        (Channels::Green, "Green", "viewer.showGreen"),
        (Channels::Blue, "Blue", "viewer.showBlue"),
        (Channels::Alpha, "Alpha", "viewer.showAlpha"),
        (
            Channels::AlphaOverlay,
            "Alpha Overlay",
            "viewer.showAlphaOverlay",
        ),
        (
            Channels::RangeOverlay,
            "Over-Range and Out-of-Gamut",
            "viewer.showRangeOverlay",
        ),
    ];
    const MEDIA_MODES: [(MediaMode, &str); 4] = [
        (MediaMode::Automatic, "Automatic"),
        (MediaMode::Originals, "Originals"),
        (MediaMode::ProxyPreferred, "Proxy Preferred"),
        (MediaMode::ProxyOnly, "Proxy Only"),
    ];
    impl Action {
        const ALL: [Action; 40] = [
            Action::Output(OutputMode::Sdr),
            Action::Output(OutputMode::Pq),
            Action::Output(OutputMode::Hlg),
            Action::SafeAreas,
            Action::Guides,
            Action::Popout,
            Action::Media(MediaMode::Automatic),
            Action::Media(MediaMode::Originals),
            Action::Media(MediaMode::ProxyPreferred),
            Action::Media(MediaMode::ProxyOnly),
            Action::ToggleProxies,
            Action::Output(OutputMode::Edr),
            Action::ApplyLut,
            Action::Interpret(None),
            Action::Interpret(Some(0)),
            Action::Interpret(Some(1)),
            Action::Interpret(Some(2)),
            Action::Interpret(Some(3)),
            Action::Interpret(Some(4)),
            Action::Interpret(Some(5)),
            Action::CleanAperture,
            Action::RenderSelection,
            Action::KeepRendered,
            Action::DeleteRendered,
            Action::Skimming,
            Action::AudioSkimming,
            Action::InterpretFootage,
            Action::Channels(Channels::Rgb),
            Action::Channels(Channels::Red),
            Action::Channels(Channels::Green),
            Action::Channels(Channels::Blue),
            Action::Channels(Channels::Alpha),
            Action::Channels(Channels::AlphaOverlay),
            Action::Channels(Channels::RangeOverlay),
            Action::Rulers,
            Action::Grid,
            Action::ClearGuides,
            Action::LockGuides,
            Action::Snapping,
            Action::Interpret(Some(6)),
        ];
        fn tag(self) -> isize {
            Self::ALL.iter().position(|a| *a == self).unwrap() as isize
        }
        fn from_tag(tag: isize) -> Option<Self> {
            usize::try_from(tag)
                .ok()
                .and_then(|i| Self::ALL.get(i).copied())
        }
    }

    /// Linux menus are portable shell menus; the editor already receives these
    /// actions through command routing, so there is no AppKit menu to install.
    pub fn install(_entity: &gpui::Entity<Controller>, _cx: &mut App) {}
    #[allow(clippy::too_many_arguments)]
    pub fn update_checks(
        _output: OutputMode,
        _media: MediaMode,
        _channels: Channels,
        _rulers_grid: [bool; 2],
        _safe: bool,
        _guides: bool,
        _popout: bool,
    ) {
    }
    pub fn update_skim_checks(_skimming: bool, _audio: bool) {}

    /// Pointer input on an embedded pane (Studio 3D views).
    #[derive(Clone, Copy, Debug)]
    pub enum PaneInput {
        Down([f64; 2]),
        Drag([f64; 2]),
        Up([f64; 2]),
        Scroll(f64),
    }

    struct ClockLink {
        stop: async_channel::Sender<()>,
        paused: Arc<std::sync::atomic::AtomicBool>,
    }
    impl ClockLink {
        fn start(viewer: pm_engine_service::Viewer, hz: f64) -> Self {
            let (stop, rx) = async_channel::bounded(1);
            let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let thread_paused = paused.clone();
            let hz = hz.clamp(24., 240.);
            std::thread::Builder::new()
                .name("pm-popout-clock".into())
                .spawn(move || {
                    let every = std::time::Duration::from_secs_f64(1. / hz);
                    let start = std::time::Instant::now();
                    let mut next = start;
                    while rx.try_recv().is_err() {
                        next += every;
                        std::thread::sleep(
                            next.saturating_duration_since(std::time::Instant::now()),
                        );
                        if !thread_paused.load(std::sync::atomic::Ordering::Acquire) {
                            let _ = viewer
                                .display_tick(start.elapsed().as_secs_f64() + 1. / hz, 1. / hz);
                        }
                    }
                })
                .ok();
            Self { stop, paused }
        }
        fn set_paused(&self, paused: bool) {
            self.paused
                .store(paused, std::sync::atomic::Ordering::Release);
        }
    }
    impl Drop for ClockLink {
        fn drop(&mut self) {
            let _ = self.stop.try_send(());
        }
    }

    /// A second viewer following the editor. On Linux the engine renders to a
    /// portable offscreen surface; shell presentation attaches that surface to
    /// GPUI, so this object owns viewer state and its frame clock rather than a
    /// platform layer hierarchy.
    pub struct Popout {
        pub window: crate::platform::Retained<crate::platform::NSWindow>,
        pub layer: pm_engine_service::NativeLayer,
        pub viewer: Rc<RefCell<Option<pm_engine_service::Viewer>>>,
        pub output: Rc<std::cell::Cell<Option<pm_engine_service::Output>>>,
        link: Option<ClockLink>,
        pub mirrored: Option<(bool, i64)>,
        embedded: bool,
        pub menu: Option<()>,
    }
    impl Popout {
        pub fn open(title: &str) -> anyhow::Result<(Self, async_channel::Receiver<()>)> {
            let (_closed, rx) = async_channel::bounded(1);
            let window = crate::platform::NSWindow::new(format!("popout:{title}"));
            Ok((Self::new(window, false), rx))
        }
        pub fn embed<W>(_window: &W) -> anyhow::Result<Self> {
            Ok(Self::new(
                crate::platform::NSWindow::new("embedded"),
                true,
            ))
        }
        fn new(window: crate::platform::NSWindow, embedded: bool) -> Self {
            Self {
                window: std::sync::Arc::new(window),
                layer: pm_engine_service::NativeLayer::default(),
                viewer: Default::default(),
                output: Default::default(),
                link: None,
                mirrored: None,
                embedded,
                menu: None,
            }
        }
        pub fn hide(&self) {}
        pub fn place(&self, _rect: [f64; 4], _tile: [f64; 4]) {}
        pub fn view(&self) -> &crate::platform::NSView {
            static VIEW: crate::platform::NSView = crate::platform::NSView;
            &VIEW
        }
        pub fn listen(&self, _input: async_channel::Sender<PaneInput>) {}
        pub fn bind(&mut self, viewer: pm_engine_service::Viewer, hz: f64) {
            if let Some(old) = self.viewer.borrow_mut().replace(viewer.clone()) {
                old.retire();
            }
            self.mirrored = None;
            let output = pm_engine_service::Output {
                width: 640,
                height: 360,
                display: 0,
                headroom: 1.,
                crop: None,
            };
            self.output.set(Some(output));
            let _ = viewer.configure(output);
            self.link = Some(ClockLink::start(viewer, hz));
        }
        pub fn initial_output(&self) -> pm_engine_service::Output {
            self.output.get().unwrap_or(pm_engine_service::Output {
                width: 640,
                height: 360,
                display: 0,
                headroom: 1.,
                crop: None,
            })
        }
        pub fn set_link_paused(&self, paused: bool) {
            if let Some(link) = &self.link {
                link.set_paused(paused);
            }
        }
        pub fn shutdown(mut self) {
            self.link.take();
            if let Some(v) = self.viewer.borrow_mut().take() {
                v.retire();
            }
        }
    }

    pub fn move_to_screen<W>(_window: &W, index: usize) -> anyhow::Result<()> {
        anyhow::ensure!(index == 0, "no screen {index} (1 screens)");
        Ok(())
    }
    pub fn screens() -> Vec<serde_json::Value> {
        vec![serde_json::json!({
            "display": 0,
            "frame": [0, 0, 1920, 1080],
            "headroom": 1.0,
            "potential_headroom": 1.0,
            "max_fps": 60,
        })]
    }

    #[cfg(debug_assertions)]
    pub fn review_action(title: &str) -> Option<Action> {
        match title {
            "Render Selection" => Some(Action::RenderSelection),
            "Keep Rendered" => Some(Action::KeepRendered),
            "Delete Rendered Frames" => Some(Action::DeleteRendered),
            _ => None,
        }
    }

    pub fn command_action(command: &str) -> Option<Action> {
        if let Some((mode, _, _)) = CHANNELS.iter().find(|(_, _, c)| *c == command) {
            return Some(Action::Channels(*mode));
        }
        Some(match command {
            "viewer.safeAreas" => Action::SafeAreas,
            "viewer.rulers" => Action::Rulers,
            "viewer.grid" => Action::Grid,
            "viewer.clearGuides" => Action::ClearGuides,
            "viewer.lockGuides" => Action::LockGuides,
            "viewer.snapping" => Action::Snapping,
            "viewer.guides" => Action::Guides,
            "viewer.popout" => Action::Popout,
            "viewer.toggleProxies" => Action::ToggleProxies,
            "viewer.renderSelection" => Action::RenderSelection,
            "viewer.keepRendered" => Action::KeepRendered,
            "viewer.deleteRendered" => Action::DeleteRendered,
            "viewer.applyLut" => Action::ApplyLut,
            _ => return None,
        })
    }

    fn proxies_checked(media: MediaMode) -> bool {
        matches!(media, MediaMode::ProxyPreferred | MediaMode::ProxyOnly)
    }

    impl Controller {
        pub fn viewer_action(&mut self, action: Action, cx: &mut Context<Self>) {
            match action {
                Action::Output(mode) => self.set_output_mode(mode, cx),
                Action::Channels(mode) => {
                    self.channels = if self.channels == mode {
                        Channels::Rgb
                    } else {
                        mode
                    };
                    self.apply_viewer_options();
                    self.update_builtins(cx);
                    cx.notify();
                }
                Action::Skimming => self.toggle_skimming(cx),
                Action::AudioSkimming => self.toggle_audio_skimming(cx),
                Action::Rulers | Action::Grid => {
                    match action {
                        Action::Rulers => self.rulers = !self.rulers,
                        _ => self.grid = !self.grid,
                    }
                    let (rulers, grid) = (self.rulers, self.grid);
                    if let Some(g) = self.builtins.gizmos.clone() {
                        g.update(cx, |g, cx| g.set_rulers(rulers, grid, cx));
                    }
                    self.apply_viewer_options();
                    cx.notify();
                }
                Action::Snapping => {
                    if let Some(g) = self.builtins.gizmos.clone() {
                        g.update(cx, |g, cx| g.toggle_snapping(cx));
                        self.apply_viewer_options();
                    }
                }
                Action::LockGuides => {
                    if let Some(g) = self.builtins.gizmos.clone() {
                        g.update(cx, |g, cx| g.toggle_guides_locked(cx));
                        self.apply_viewer_options();
                    }
                }
                Action::ClearGuides => {
                    if let Some(g) = self.builtins.gizmos.clone() {
                        g.update(cx, |g, cx| g.clear_guides(cx));
                    }
                }
                Action::SafeAreas => self.set_overlays(!self.safe_areas, self.guides, cx),
                Action::Guides => self.set_overlays(self.safe_areas, !self.guides, cx),
                Action::Popout => self.toggle_popout(cx),
                Action::Media(mode) => self.set_media_mode(mode, cx),
                Action::ToggleProxies => self.set_media_mode(
                    if proxies_checked(self.media_mode) {
                        MediaMode::Originals
                    } else {
                        MediaMode::ProxyPreferred
                    },
                    cx,
                ),
                Action::ApplyLut => self.apply_lut(cx),
                Action::Interpret(log) => {
                    let log = log.map(|index| crate::colour::CAMERA_LOGS[index]);
                    self.interpret_selection(log, cx);
                }
                Action::InterpretFootage => self.interpret_footage_sheet(cx),
                Action::CleanAperture => self.crop_selection(cx),
                Action::RenderSelection => self.render_selection(cx),
                Action::KeepRendered => self.keep_rendered(cx),
                Action::DeleteRendered => self.delete_rendered(cx),
            }
        }
        pub fn set_media_mode(&mut self, mode: MediaMode, cx: &mut Context<Self>) {
            self.media_mode = mode;
            self.apply_viewer_options();
            self.publish_offline_media(cx);
            self.update_builtins(cx);
            let label = MEDIA_MODES
                .iter()
                .find(|(m, _)| *m == mode)
                .map_or("", |(_, l)| l);
            self.message = format!("Viewer media: {label}");
            cx.notify();
        }
        pub fn set_output_mode(&mut self, mode: OutputMode, cx: &mut Context<Self>) {
            self.output_mode = mode;
            self.apply_viewer_options();
            self.message = format!("Viewer output: {}", mode.label());
            cx.notify();
        }
        pub fn set_overlays(&mut self, safe: bool, guides: bool, cx: &mut Context<Self>) {
            self.safe_areas = safe;
            self.guides = guides;
            self.apply_viewer_options();
            cx.notify();
        }
        pub fn set_gizmos(
            &mut self,
            lines: Vec<OverlayLine>,
            at: Option<crate::gizmo_layer::Placement>,
        ) {
            let overlay = self.host.borrow().viewer_overlay();
            let scale = overlay.scale().map_or(1., f64::from);
            self.gizmo_lock.attach(overlay);
            self.gizmo_lock.draw(crate::gizmo_layer::Drawing {
                depicts: if at.is_some() {
                    self.gizmo_depicts
                } else {
                    crate::gizmo_layer::Depicts::Now
                },
                lines,
                marks: self.gizmo_marks.clone(),
                at,
                scale,
                since: std::time::Instant::now(),
            });
        }
        pub fn settle_gizmos(&self, frame: Option<&pm_engine_service::FrameReport>) {
            if let Some(frame) = frame {
                self.gizmo_lock.retired(frame.stamp.revision);
            }
            if self
                .gizmo_lock
                .waiting_since()
                .is_some_and(|since| since.elapsed() >= GIZMO_WAIT_AT_MOST)
            {
                self.gizmo_lock.flush();
            }
        }
        fn overlay(&self) -> OverlayGeometry {
            OverlayGeometry::lossy(overlay_lines(self.safe_areas, self.guides))
                .with_channels(self.channels)
        }
        pub fn apply_viewer_options(&mut self) {
            let popout = self.popout.as_ref().and_then(|p| p.viewer.borrow().clone());
            let geometries = [
                (self.viewer.as_ref(), self.overlay()),
                (
                    popout.as_ref(),
                    OverlayGeometry::lossy(overlay_lines(self.safe_areas, self.guides))
                        .with_channels(self.channels),
                ),
            ];
            for (viewer, geometry) in geometries {
                let Some(viewer) = viewer else { continue };
                if let Err(e) = viewer
                    .media_mode(self.media_mode)
                    .and_then(|_| viewer.quality(self.quality))
                    .and_then(|_| viewer.focus_group(self.focus_group.clone()))
                    .and_then(|_| viewer.safe_areas(geometry))
                {
                    self.message = format!("Viewer: {e}");
                }
            }
            update_checks(
                self.output_mode,
                self.media_mode,
                self.channels,
                [self.rulers, self.grid],
                self.safe_areas,
                self.guides,
                self.popout.is_some(),
            );
        }
        pub fn toggle_popout(&mut self, cx: &mut Context<Self>) {
            if let Some(p) = self.popout.take() {
                p.shutdown();
                self.apply_viewer_options();
                cx.notify();
                return;
            }
            let title = format!("{} — Viewer", self.host.borrow().window.title());
            match Popout::open(&title) {
                Ok((popout, _closed)) => {
                    self.popout = Some(popout);
                    self.rebuild_popout_viewer();
                }
                Err(e) => self.message = format!("Popout viewer failed: {e}"),
            }
            self.apply_viewer_options();
            cx.notify();
        }
        pub fn rebuild_popout_viewer(&mut self) {
            let (Some(popout), Some(p)) = (&mut self.popout, &self.published) else {
                return;
            };
            let comp = p.snapshot.render_comp();
            let hz = std::env::var("PM_NATIVE_VERIFY_HZ")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(60.);
            let fed = self.engine.viewer_fed(
                pm_engine_service::ViewerConfig {
                    snapshot: p.snapshot.clone(),
                    composition: comp,
                    media: self.media.clone(),
                    output: popout.initial_output(),
                    layer: Some(popout.layer.clone()),
                    rate: self.rate,
                    end: Some(
                        (crate::session::composition_duration(p)
                            * pm_protocol::common::TICKS_PER_SECOND as f64)
                            as i64,
                    ),
                    audio: false,
                },
                &self.resource_feed,
            );
            match fed {
                Ok(viewer) => popout.bind(viewer, hz),
                Err(e) => self.message = format!("Popout viewer failed: {e}"),
            }
            self.apply_viewer_options();
        }
        pub fn sync_popout(&mut self, clock: &pm_protocol::clock::ClockSample) {
            use pm_protocol::clock::{SeekMode, TransportCommand, TransportState};
            let Some(popout) = &mut self.popout else {
                return;
            };
            let Some(viewer) = popout.viewer.borrow().clone() else {
                return;
            };
            let playing = clock.state != TransportState::Stopped && clock.rate.num != 0;
            let time = clock.media_time.get();
            let want = (playing, if playing { 0 } else { time });
            if popout.mirrored == Some(want) {
                return;
            }
            let result = if playing {
                viewer
                    .command(TransportCommand::Seek {
                        time: clock.media_time,
                        mode: SeekMode::Exact,
                    })
                    .and_then(|_| viewer.command(TransportCommand::Play { rate: clock.rate }))
            } else {
                viewer.scrub(clock.media_time)
            };
            if result.is_ok() {
                popout.mirrored = Some(want);
            }
            popout.set_link_paused(!playing);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn output_modes_parse_and_map_to_valid_engine_mastering() {
            assert_eq!(OutputMode::parse("pq"), Some(OutputMode::Pq));
            assert_eq!(OutputMode::parse("HLG"), Some(OutputMode::Hlg));
            assert_eq!(OutputMode::parse("linear"), Some(OutputMode::Sdr));
            for mode in OutputMode::ALL {
                mode.mastering().params().unwrap();
            }
        }
        #[test]
        fn overlays_are_normalized_closed_rectangles_and_fit_the_engine_limit() {
            let lines = overlay_lines(true, true);
            assert!(lines.len() <= pm_engine_service::OverlayGeometry::MAX_LINES);
            for line in lines {
                assert!(line.ends.iter().all(|v| (0. ..=1.).contains(v)));
            }
        }
        #[test]
        fn menu_tags_round_trip() {
            for action in Action::ALL {
                assert_eq!(Action::from_tag(action.tag()), Some(action));
            }
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux_impl::*;
