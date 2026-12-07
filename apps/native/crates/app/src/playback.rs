//! Transport feed. macOS presents through CoreAnimation layers; Linux drives
//! the same viewer status loop with a software frame clock and lets GPUI paint
//! transport chrome. The clock maths and panel-update policy are shared.
#[cfg(target_os = "macos")]
mod playback_macos;
#[cfg(target_os = "macos")]
pub use playback_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux_impl {
    use crate::session::Controller;
    use gpui::*;
    use std::{cell::RefCell, rc::Rc};

    /// When panels hear about the transport: every paused time change, and only
    /// the start and end of playback.
    #[derive(Default)]
    pub struct PanelClock {
        time: f64,
        playing: bool,
    }
    impl PanelClock {
        pub fn due(&mut self, time: f64, playing: bool) -> bool {
            let due = playing != self.playing || (!playing && time != self.time);
            self.time = time;
            self.playing = playing;
            due
        }
    }

    /// The clock the head and timecode show: paused during a ruler scrub, the
    /// time the scrub last asked for, not yet the viewer's.
    pub fn scrub_shown(
        mut clock: pm_protocol::clock::ClockSample,
        playing: bool,
        asked: Option<f64>,
    ) -> pm_protocol::clock::ClockSample {
        if !playing
            && let Some(seconds) = asked.filter(|s| s.is_finite() && *s >= 0.)
            && let Ok(ticks) = pm_protocol::common::Ticks::new(
                (seconds * pm_protocol::common::TICKS_PER_SECOND as f64).round() as i64,
            )
        {
            clock.media_time = ticks;
        }
        clock
    }

    /// The host instant a playing playhead and timecode stand for. Linux uses
    /// the software frame target in the same host-second units as the macOS
    /// display link.
    pub fn shown_at(
        clock: &pm_protocol::clock::ClockSample,
        vsync: Option<f64>,
        playing: bool,
    ) -> pm_protocol::common::HostMicros {
        match vsync {
            Some(target) if playing && target.is_finite() && target > 0. => {
                pm_protocol::common::HostMicros::new((target * 1e6) as u64)
                    .map_or(clock.host_time, |t| t.max(clock.host_time))
            }
            _ => clock.host_time,
        }
    }

    pub struct Slot {
        pub w: f32,
        pub h: f32,
    }
    /// Portable text metrics for `00:00:00:00`. GPUI shapes the final text;
    /// the slot is intentionally a little wider than an average digit so a
    /// mono fallback never clips.
    pub fn timecode_slot(t: &pm_design::Tokens) -> Slot {
        Slot {
            w: (t.typography.timecode * 5.1).ceil() + t.metrics.border,
            h: (t.typography.timecode * t.typography.dense_leading).ceil(),
        }
    }

    /// GPUI draws the Linux frame outline; this records visibility/color for
    /// callers and renderers without owning a platform layer.
    #[derive(Default)]
    pub struct FrameOutline {
        pub(crate) visible: bool,
        pub(crate) color: u32,
        pub(crate) width: f32,
    }
    impl FrameOutline {
        pub fn show(&mut self, _host: &pm_shell::Host, visible: bool, color: u32, width: f32) {
            self.visible = visible;
            self.color = color;
            self.width = width;
        }
    }

    fn record_layer_failures(
        log: &mut crate::error_log::Log,
        failures: &[pm_render::LayerFailure],
        source: impl Fn(&pm_render::LayerFailure) -> String,
    ) {
        for failure in failures {
            let source = source(failure);
            if !log
                .entries
                .iter()
                .any(|entry| entry.source == source && entry.message == failure.message)
            {
                log.push(&source, &failure.message);
            }
        }
    }
    fn definition_failure_source(
        layer: &str,
        definition: &str,
        contributions: Option<&serde_json::Value>,
    ) -> String {
        let owner = contributions
            .and_then(|value| value["layers"].as_array())
            .and_then(|layers| layers.iter().find(|item| item["id"] == definition))
            .and_then(|item| item["owner"].as_str())
            .unwrap_or(definition);
        format!("Extension {owner} ({definition}), layer {layer}")
    }
    fn layer_failure_source(
        failure: &pm_render::LayerFailure,
        published: Option<&pm_kernel::Published>,
        contributions: Option<&serde_json::Value>,
    ) -> String {
        let layer = published.and_then(|p| {
            let root = p.snapshot.root()?;
            let comp =
                pm_kernel::model::comp_node(root, Some(&failure.composition)).unwrap_or(root);
            let at = pm_kernel::model::find_layer(comp, &failure.layer)?;
            Some(pm_kernel::model::layer_at(comp, &at)?.to_value())
        });
        match layer
            .as_ref()
            .and_then(|layer| layer.get("d"))
            .and_then(|data| data.get("definition"))
            .and_then(pm_model::Value::as_str)
        {
            Some(definition) => {
                definition_failure_source(&failure.layer, definition, contributions)
            }
            None => format!("Layer {}", failure.layer),
        }
    }
    fn failures_line(
        status: &pm_engine_service::ViewerStatus,
        published: Option<&pm_kernel::Published>,
    ) -> Option<String> {
        let mut ids: Vec<&str> = vec![];
        for f in &status.layer_failures {
            if !ids.contains(&f.layer.as_str()) {
                ids.push(&f.layer);
            }
        }
        let first = *ids.first()?;
        let name = published
            .and_then(|p| {
                let root = p.snapshot.root()?;
                let at = pm_kernel::model::find_layer(root, first)?;
                let layer = pm_kernel::model::layer_at(root, &at)?.to_value();
                layer
                    .get("name")
                    .and_then(pm_model::Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|n| !n.is_empty());
        Some(match (ids.len(), name) {
            (1, Some(name)) => format!("“{name}” isn’t drawn. Select it to see why in Properties."),
            (1, None) => "1 layer isn’t drawn. Select it to see why in Properties.".into(),
            (n, Some(name)) => format!(
                "“{name}” and {} more aren’t drawn. Select one to see why in Properties.",
                n - 1
            ),
            (n, None) => format!("{n} layers aren’t drawn. Select one to see why in Properties."),
        })
    }

    /// Install the Linux software-clock transport loop. It performs the same
    /// viewer ticking, publication, status and panel policy as the native feed;
    /// presentation itself is GPUI/wgpu-owned rather than a layer side channel.
    pub fn install(entity: &Entity<Controller>, cx: &mut App) {
        let (tx, rx) = async_channel::bounded(1);
        entity.update(cx, |v, _| v.playback_wake = Some(tx.clone()));
        let notifications = entity.read(cx).engine.notifications();
        let notify_tx = tx.clone();
        cx.spawn(async move |_| {
            while notifications.recv().await.is_ok() {
                if notify_tx.send(()).await.is_err() {
                    break;
                }
            }
        })
        .detach();
        let hz = std::env::var("PM_NATIVE_VERIFY_HZ")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(60.)
            .clamp(24., 240.);
        let tick_tx = tx.clone();
        std::thread::Builder::new()
            .name("pm-playback-clock".into())
            .spawn(move || {
                let every = std::time::Duration::from_secs_f64(1. / hz);
                let mut next = std::time::Instant::now();
                loop {
                    next += every;
                    std::thread::sleep(next.saturating_duration_since(std::time::Instant::now()));
                    match tick_tx.try_send(()) {
                        Err(async_channel::TrySendError::Closed(())) => break,
                        _ => {}
                    }
                }
            })
            .ok();
        let weak = entity.downgrade();
        let start = std::time::Instant::now();
        let frame = Rc::new(RefCell::new(0u64));
        let mut shown = None::<String>;
        let mut last_playing_event = None::<bool>;
        cx.spawn(async move |cx| {
            while rx.recv().await.is_ok() {
                let tick_number = {
                    let mut frame = frame.borrow_mut();
                    *frame = frame.wrapping_add(1);
                    *frame
                };
                let target = start.elapsed().as_secs_f64() + 1. / hz;
                if weak
                    .update(cx, |v, cx| {
                        let Some(viewer) = v.viewer.clone() else {
                            return;
                        };
                        if let Some(slot) = v.host.borrow().viewer_rect.get()
                            && slot.w >= 2.
                            && slot.h >= 2.
                        {
                            let bounds = v.host.borrow().viewer_image_bounds(slot);
                            let w = bounds.w.round().clamp(2., 4096.) as u32;
                            let h = bounds.h.round().clamp(2., 4096.) as u32;
                            let desired = pm_engine_service::Output {
                                width: w,
                                height: h,
                                display: 0,
                                headroom: 1.,
                                crop: None,
                            };
                            if v.viewer_output != Some(desired) {
                                v.viewer_output = Some(desired);
                                let _ = viewer.configure(desired);
                            }
                        }
                        #[cfg(target_os = "linux")]
                        if let Some(layer) = v.viewer_layer.clone() {
                            let shared = {
                                let host = v.host.borrow();
                                match host.viewer_share_identity() {
                                    Some(Some((device_uuid, driver_uuid))) => {
                                        layer.offer_shared(Some(pm_engine_service::DeviceIdentity {
                                            device_uuid,
                                            driver_uuid,
                                        }))
                                    }
                                    Some(None) => layer.offer_shared(None),
                                    None => {}
                                }
                                if let Some(reason) = host.take_viewer_share_failure() {
                                    layer.refuse_shared(reason);
                                }
                                layer.note_consumer_copy(host.take_viewer_share_copied());
                                layer.take_shared_frame().map(|frame| {
                                    v.viewer_layer_generation = frame.generation;
                                    host.set_viewer_shared_frame(Box::new(super::SharedViewer(frame)));
                                })
                            };
                            if shared.is_some() {
                                if let Some(shell) = v.shell.as_ref().and_then(|s| s.upgrade()) {
                                    shell.update(cx, |_, cx| cx.notify());
                                }
                                cx.notify();
                            }
                        }
                        if let Some(layer) = v.viewer_layer.clone() {
                            let generation = layer.generation();
                            if generation != v.viewer_layer_generation
                                && let Some(presented) = layer.take_frame()
                            {
                                v.viewer_layer_generation = presented.generation;
                                let (width, height) = (presented.width, presented.height);
                                // The slot's bytes move into the raster: no copy.
                                v.host.borrow().set_viewer_raster(
                                    width,
                                    height,
                                    presented.into_bytes(),
                                );
                                if let Some(shell) = v.shell.as_ref().and_then(|s| s.upgrade()) {
                                    shell.update(cx, |_, cx| cx.notify());
                                }
                                cx.notify();
                            }
                        }
                        let (status, viewer_stamp) =
                            viewer.tick_and_status(Some((target, 1. / hz)));
                        if status.frame.as_ref().is_some_and(|f| {
                            v.published
                                .as_ref()
                                .is_some_and(|p| f.stamp.doc_id == p.snapshot.doc_id)
                                && f.gpu_ok
                                && f.completion_host_seconds.is_some()
                        }) {
                            v.pro_media.first_frame_ready();
                        }
                        if status.frame.as_ref().is_some_and(|frame| {
                            frame.gpu_ok
                                && !frame.stand_ins
                                && viewer_stamp.is_some_and(|stamp| {
                                    frame.stamp.generation == stamp.generation
                                        && frame.stamp.revision == stamp.revision
                                        && frame.stamp.doc_id == stamp.doc_id
                                })
                        }) {
                            v.host.borrow_mut().reveal_viewer_raster();
                        }
                        v.tell_presented(status.frame.as_ref());
                        v.settle_gizmos(status.frame.as_ref());
                        v.watch_still(status.frame.as_ref(), cx);
                        if status.frame.as_ref().is_some_and(|f| {
                            v.published
                                .as_ref()
                                .is_some_and(|p| p.snapshot.doc_id == f.stamp.doc_id)
                        }) {
                            v.release_front();
                        }
                        if !status.layer_failures.is_empty() {
                            let contributions = v
                                .extensions
                                .host
                                .as_ref()
                                .and_then(|host| host.contributions());
                            record_layer_failures(
                                &mut v.errors.borrow_mut(),
                                &status.layer_failures,
                                |failure| {
                                    layer_failure_source(
                                        failure,
                                        v.published.as_deref(),
                                        contributions.as_deref(),
                                    )
                                },
                            );
                        }
                        let line = status
                            .error
                            .as_ref()
                            .map(|e| {
                                let (first, rest) = e.split_once('\n').unwrap_or((e, ""));
                                if rest.trim().is_empty() {
                                    format!("Viewer: {first}")
                                } else {
                                    crate::error_log::shared(cx).borrow_mut().push("Viewer", e);
                                    format!("Viewer: {first} Details are in Window ▸ Error Log.")
                                }
                            })
                            .or_else(|| failures_line(&status, v.published.as_deref()))
                            .or_else(|| status.notice());
                        if line != shown {
                            v.update_builtins(cx);
                            match &line {
                                Some(text) => {
                                    v.message = text.clone();
                                    cx.notify();
                                }
                                None if shown.as_ref() == Some(&v.message) => {
                                    v.message.clear();
                                    cx.notify();
                                }
                                None => {}
                            }
                            shown = line;
                        }
                        v.tick_builtins(cx);
                        if let Some(clock) = status.clock {
                            v.watch_run(&clock);
                            v.sync_popout(&clock);
                            v.sync_studio_pane_clock(&clock);
                        }
                        v.sync_studio_panes(cx);
                        if let Some(clock) = status.clock {
                            let playing = status.wants_display
                                && clock.state != pm_protocol::clock::TransportState::Stopped;
                            let playing_now = v.playing();
                            if last_playing_event != Some(playing_now) {
                                last_playing_event = Some(playing_now);
                                if let Some(runtime) = &v.builtins.runtime {
                                    let seconds = clock.media_time.get() as f64
                                        / pm_protocol::common::TICKS_PER_SECOND as f64;
                                    runtime.emit_event("playback", &serde_json::json!({
                                    "playing": playing_now,
                                    "time": seconds,
                                    "rate": clock.rate.num as f64 / clock.rate.den.max(1) as f64,
                                }));
                                }
                            }
                            let clock = scrub_shown(
                                clock,
                                playing,
                                v.builtins
                                    .scrubbing
                                    .then_some(v.builtins.scrub_time)
                                    .flatten(),
                            );
                            let at = shown_at(&clock, Some(target), playing);
                            let head_time = clock.media_time_at(at);
                            let seconds = head_time.get() as f64
                                / pm_protocol::common::TICKS_PER_SECOND as f64;
                            if playing && let Some(t) = &v.builtins.timeline {
                                t.update(cx, |t, cx| t.follow_playhead(seconds, cx));
                            }
                            // Linux's playhead is GPUI-painted. Repaint only while
                            // transport is moving; paused updates are event-driven.
                            if playing || tick_number == 1 {
                                cx.notify();
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux_impl::*;

/// An engine frame in exported video memory, handed to the shell's viewer.
#[cfg(target_os = "linux")]
struct SharedViewer(pm_engine_service::SharedFrame);

#[cfg(target_os = "linux")]
impl pm_shell::viewer_share::SharedViewerFrame for SharedViewer {
    fn width(&self) -> u32 {
        self.0.width
    }
    fn height(&self) -> u32 {
        self.0.height
    }
    fn row_bytes(&self) -> u32 {
        self.0.row_bytes
    }
    fn buffer_id(&self) -> u64 {
        self.0.buffer_id()
    }
    fn size(&self) -> u64 {
        self.0.size()
    }
    fn allocation_size(&self) -> u64 {
        self.0.allocation_size()
    }
    fn export_fd(&self) -> Result<std::os::fd::OwnedFd, String> {
        self.0.export_fd()
    }
}
