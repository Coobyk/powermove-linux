//! Desktop notifications. macOS uses UNUserNotificationCenter; Linux uses the
//! desktop notification command (`notify-send`), with clicks left to the
//! desktop shell (which does not expose a portable activation token).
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
    use std::{collections::HashMap, process::Stdio, sync::{Arc, OnceLock}};

    static NOTICES: OnceLock<async_channel::Sender<(u64, Notice)>> = OnceLock::new();
    static CLICKS: OnceLock<async_channel::Sender<String>> = OnceLock::new();

    pub fn status() -> Authorization {
        if command_exists("notify-send") { Authorization::Authorized } else { Authorization::Unavailable }
    }

    fn command_exists(name: &str) -> bool {
        std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| dir.join(name).is_file())
        })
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
            frontmost: frontmost(),
            agent_visible: agent_visible(window, cx),
            stopped_by_user: stopped,
        };
        let state = cx.global_mut::<State>();
        if let Ok(Delivery::Sent) = state.policy.complete(&mut host, &notice, context) {
            state.delivered.insert(notice.identifier().to_owned(), notice);
        }
    }

    fn frontmost() -> bool { true }
    fn controller(window: u64, cx: &App) -> Option<Entity<Controller>> { crate::entry::editor(window, cx) }
    fn agent_visible(window: u64, cx: &App) -> bool {
        controller(window, cx).is_some_and(|c| c.read(cx).builtins.windows.contains_key("agent"))
    }

    /// A click brings the thread's window forward with the Agent open. Linux
    /// notification daemons do not provide a portable click token here, but
    /// keep the same behavior for internally injected clicks.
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
        fn activate_thread(&mut self, _: &str, _: &str) -> ServiceResult<()> { Ok(()) }
    }

    fn deliver(notice: &CompletionNotice) {
        if !command_exists("notify-send") { return; }
        let _ = std::process::Command::new("notify-send")
            .arg("--app-name=Powermove")
            .arg(&notice.title)
            .arg(&notice.body)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn();
    }

    /// Export notices share desktop notifications and only appear in the background.
    pub fn export_finished(success: bool, body: &str, cx: &mut App) {
        if frontmost() { return; }
        let mut notice = CompletionNotice::finished(
            "export".into(), "export".into(), "export".into(), String::new());
        notice.title = if success { "Export complete" } else { "Export failed" }.into();
        notice.body = body.into();
        let _ = cx;
        deliver(&notice);
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux::*;
