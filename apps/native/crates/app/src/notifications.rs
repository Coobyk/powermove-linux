//! Desktop notifications. macOS uses UNUserNotificationCenter; Linux uses the
//! freedesktop notification service on the session bus, whose default action
//! (a click on the notification) brings the thread's window forward with the
//! Agent open, as on macOS.
#[cfg(target_os = "macos")]
mod notifications_macos;
#[cfg(target_os = "macos")]
pub use notifications_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux {
    use crate::session::Controller;
    use gpui::*;
    use pm_panel_agentpanel::runtime::Notice;
    use pm_services::surface_backing::authorization::{
        Authorization, AuthorizationHost, AuthorizationRequest, Capability, CompletionNotice,
        Delivery, NotificationContext, NotificationHost, Notifications,
    };
    use pm_services::Result as ServiceResult;
    use std::{collections::HashMap, sync::{Arc, OnceLock}};

    /// The bundled sound macOS's notification plays.
    const SOUND: &[u8] = include_bytes!("../../../bundle/little-victory-deep.wav");

    static NOTICES: OnceLock<async_channel::Sender<(u64, Notice)>> = OnceLock::new();
    static CLICKS: OnceLock<async_channel::Sender<String>> = OnceLock::new();

    /// Authorized while a notification service answers on the session bus.
    pub fn status() -> Authorization {
        static SERVER: OnceLock<()> = OnceLock::new();
        if SERVER.get().is_some() {
            return Authorization::Authorized;
        }
        // The service is D-Bus activated and can appear after Powermove starts;
        // cache a working answer, never its earlier absence.
        if notify_rust::get_server_information().is_ok() {
            let _ = SERVER.set(());
            Authorization::Authorized
        } else {
            Authorization::Unavailable
        }
    }

    /// The sink one window's agent runtime reports to.
    pub fn sink(window_key: u64) -> Arc<pm_builtins::NoticeSink> {
        Arc::new(move |notice| {
            if let Some(tx) = NOTICES.get() {
                let _ = tx.try_send((window_key, notice));
            }
        })
    }

    struct State {
        policy: Notifications,
        delivered: HashMap<String, CompletionNotice>,
    }
    impl Global for State {}

    /// Once per app: listens for notices and notification clicks.
    pub fn install(cx: &mut App) {
        if NOTICES.get().is_some() { return; }
        let (tx, rx) = async_channel::unbounded();
        let _ = NOTICES.set(tx);
        let (clicks_tx, clicks) = async_channel::unbounded();
        let _ = CLICKS.set(clicks_tx);
        cx.set_global(State { policy: Notifications::default(), delivered: HashMap::new() });
        cx.spawn(async move |cx| {
            while let Ok((window, notice)) = rx.recv().await {
                cx.update(|cx| handle(window, notice, cx));
            }
        }).detach();
        cx.spawn(async move |cx| {
            while let Ok(thread) = clicks.recv().await {
                cx.update(|cx| clicked(&thread, cx));
            }
        }).detach();
    }

    fn handle(window: u64, notice: Notice, cx: &mut App) {
        let mut host = Host;
        let (notice, stopped) = match notice {
            Notice::Sent { .. } => {
                let _ = cx.global_mut::<State>().policy.run_sent(&mut host);
                return;
            }
            Notice::Finished { thread, run, stopped } => (
                CompletionNotice::finished(run.clone(), run, thread, window.to_string()), stopped,
            ),
            Notice::Question { thread, run, item, text } => (
                CompletionNotice::question(item, run, thread, window.to_string(), &text), false,
            ),
        };
        let context = NotificationContext {
            enabled: true,
            frontmost: frontmost(cx),
            agent_visible: agent_visible(window, cx),
            stopped_by_user: stopped,
        };
        let state = cx.global_mut::<State>();
        if let Ok(Delivery::Sent) = state.policy.complete(&mut host, &notice, context) {
            state.delivered.insert(notice.identifier().to_owned(), notice);
        }
    }

    /// One of the app's windows has the focus.
    fn frontmost(cx: &App) -> bool { cx.active_window().is_some() }
    fn controller(window: u64, cx: &App) -> Option<Entity<Controller>> { crate::entry::editor(window, cx) }
    fn agent_visible(window: u64, cx: &App) -> bool {
        controller(window, cx).is_some_and(|c| c.read(cx).builtins.windows.contains_key("agent"))
    }

    /// A click brings the thread's window forward with the Agent open.
    fn clicked(thread: &str, cx: &mut App) {
        let state = cx.global::<State>();
        let Some(notice) = state.delivered.get(thread).cloned() else { return; };
        let Some(window) = notice.window_id.parse::<u64>().ok() else { return; };
        let Some(editor) = controller(window, cx) else { return; };
        if let Some(handle) = cx.windows().into_iter().find(|w| w.window_id().as_u64() == window) {
            let _ = handle.update(cx, |_, w, cx| {
                w.activate();
                editor.update(cx, |v, cx| {
                    if !v.builtins.windows.contains_key("agent") { v.show_builtin("agent", w, cx); }
                });
            });
        }
    }

    struct Host;
    impl AuthorizationHost for Host {
        fn status(&mut self, capability: Capability, _: &str) -> ServiceResult<Authorization> {
            Ok(match capability { Capability::Notifications => status(), _ => Authorization::Unavailable })
        }
        fn request(&mut self, request: &AuthorizationRequest) -> ServiceResult<Authorization> {
            Ok(if request.capability == Capability::Notifications { status() } else { Authorization::Unavailable })
        }
    }
    impl NotificationHost for Host {
        fn deliver(&mut self, notice: &CompletionNotice) -> ServiceResult<()> {
            deliver(notice);
            Ok(())
        }
        /// The click itself is handled in `clicked`, which has the App.
        fn activate_thread(&mut self, _: &str, _: &str) -> ServiceResult<()> { Ok(()) }
    }

    /// Shows `notice` with its sound; its default action (a click) reports
    /// the notice's identifier back to `clicked`. Each notification waits for
    /// its action on a thread of its own, as the bus delivers it.
    fn deliver(notice: &CompletionNotice) {
        if status() != Authorization::Authorized { return; }
        let identifier = notice.identifier().to_owned();
        let (title, body) = (notice.title.clone(), notice.body.clone());
        let clickable = !notice.window_id.is_empty();
        let _ = std::thread::Builder::new().name("powermove-notification".into()).spawn(move || {
            let mut n = notify_rust::Notification::new();
            n.appname("Powermove")
                .summary(&title)
                .body(&body)
                .hint(notify_rust::Hint::DesktopEntry("com.trypowermove.Powermove".into()))
                .hint(notify_rust::Hint::SuppressSound(true));
            if clickable {
                n.action("default", "Open");
            }
            let Ok(handle) = n.show() else { return };
            play_sound();
            if clickable {
                handle.wait_for_action(|action| {
                    if action == "default"
                        && let Some(clicks) = CLICKS.get()
                    {
                        let _ = clicks.try_send(identifier);
                    }
                });
            }
        });
    }

    fn play_sound() {
        static PCM: OnceLock<Option<Arc<crate::sound_linux::Pcm>>> = OnceLock::new();
        if let Some(pcm) = PCM.get_or_init(|| crate::sound_linux::decode(SOUND).map(Arc::new)).clone() {
            crate::sound_linux::play(pcm, || true);
        }
    }

    /// Export notices share desktop notifications and only appear in the background.
    pub fn export_finished(success: bool, body: &str, cx: &mut App) {
        if frontmost(cx) { return; }
        let mut notice = CompletionNotice::finished(
            "export".into(), "export".into(), "export".into(), String::new());
        notice.title = if success { "Export complete" } else { "Export failed" }.into();
        notice.body = body.into();
        deliver(&notice);
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux::*;
