//! Linux application host. Uses GPUI's Linux platform and portable shell chrome.
use crate::{integration, native, session, theme, view};
use gpui::{prelude::*, *};
use pm_design::{Scheme, Tokens};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    process::Command as ProcessCommand,
    rc::{Rc, Weak},
};

pub(crate) mod colour_sample;
pub(crate) mod keys;
pub(crate) mod quick_look;
pub(crate) mod menu_overlay;

/// The key context a text field holds while it edits: its keys are typing.
pub(crate) const FIELD_CONTEXT: &str = "PmTextField";

struct OpenWindow {
    handle: AnyWindowHandle,
    host: Weak<RefCell<native::Host>>,
}
thread_local! {
    /// Editor windows, the one used last at the end.
    static WINDOWS: RefCell<Vec<OpenWindow>> = const { RefCell::new(Vec::new()) };
    /// A key the resolver let go is being delivered: it is not read again.
    static REPLAYING: Cell<bool> = const { Cell::new(false) };
    static QUIT_HOOK: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}
fn register_window(handle: AnyWindowHandle, host: &Rc<RefCell<native::Host>>) {
    WINDOWS.with(|w| {
        w.borrow_mut().push(OpenWindow {
            handle,
            host: Rc::downgrade(host),
        })
    });
}
fn window_became_front(handle: AnyWindowHandle) {
    WINDOWS.with(|w| {
        let mut w = w.borrow_mut();
        if let Some(i) = w.iter().position(|e| e.handle == handle) {
            let entry = w.remove(i);
            w.push(entry);
        }
    });
}
/// The hosts of the open editor windows, the one used last at the end.
pub(crate) fn hosts() -> Vec<Rc<RefCell<native::Host>>> {
    WINDOWS.with(|w| {
        let mut w = w.borrow_mut();
        w.retain(|e| e.host.strong_count() > 0);
        w.iter().filter_map(|e| e.host.upgrade()).collect()
    })
}
pub use menu_overlay::json_menu;
/// The shell host of an editor window.
pub fn host_of(handle: AnyWindowHandle) -> Option<Rc<RefCell<native::Host>>> {
    WINDOWS.with(|w| {
        w.borrow()
            .iter()
            .find(|e| e.handle == handle)
            .and_then(|e| e.host.upgrade())
    })
}
/// From now on Quit (its key, the main menu's row, the last window closing)
/// calls `hook`, the app's quit coordinator.
pub(crate) fn set_quit_hook(hook: impl Fn() + 'static) {
    QUIT_HOOK.with(|h| *h.borrow_mut() = Some(Rc::new(hook)));
}
/// Quits as the Quit item does: through the app's coordinator once it is up.
pub(crate) fn quit(cx: &mut App) {
    match QUIT_HOOK.with(|h| h.borrow().clone()) {
        Some(hook) => hook(),
        None => cx.quit(),
    }
}
/// Every key press in an editor window goes through the shell's ordered
/// resolver before GPUI dispatches it, as the AppKit key monitor does.
fn intercept_keys(cx: &mut App) {
    cx.intercept_keystrokes(|event, window, cx| {
        if REPLAYING.with(|r| r.get()) {
            return;
        }
        let Some(host) = host_of(window.window_handle()) else {
            return;
        };
        crate::input::noted();
        let field = event
            .context_stack
            .iter()
            .any(|c| c.contains(FIELD_CONTEXT));
        let key = KeyDownEvent {
            keystroke: event.keystroke.clone(),
            is_held: event.is_held,
            prefer_character_input: false,
        };
        // An open menu reads the keyboard first.
        let menu = host
            .try_borrow_mut()
            .is_ok_and(|mut h| h.menu_key(&key.keystroke));
        if menu {
            window.refresh();
            cx.stop_propagation();
            return;
        }
        let Ok(mut h) = host.try_borrow_mut() else {
            return;
        };
        // F10 opens the main menu, the desktop's key for a menu bar.
        let m = key.keystroke.modifiers;
        if key.keystroke.key == "f10" && !(m.control || m.platform || m.alt || m.shift) {
            h.open_main_menu();
            cx.stop_propagation();
            return;
        }
        if h.key_down(&key, field) {
            cx.stop_propagation();
        }
    })
    .detach();
}
/// Delivers the keys the resolver let go, in order, to the focused view.
fn deliver_replays(host: &Rc<RefCell<native::Host>>, window: &mut Window, cx: &mut App) {
    // Bounded: a key handed over can queue no more than it was.
    for _ in 0..4096 {
        let Some((token, event)) = host.try_borrow().ok().and_then(|h| h.take_replay()) else {
            return;
        };
        REPLAYING.with(|r| r.set(true));
        window.dispatch_event(PlatformInput::KeyDown(event), cx);
        REPLAYING.with(|r| r.set(false));
        if let Ok(mut h) = host.try_borrow_mut() {
            h.replayed(token);
        }
    }
}

pub(crate) mod accessibility;
#[cfg(test)]
mod a11y_tests;

pub fn run() -> anyhow::Result<()> {
    launch(false, None, None, None, None)
}
pub fn smoke() -> anyhow::Result<()> {
    launch(true, None, None, None, None)
}
pub fn run_integrated(factory: integration::Factory) -> anyhow::Result<()> {
    launch(false, Some(factory), None, None, None)
}
pub type Finish = Rc<dyn Fn(&mut App)>;
pub type Gate = Box<dyn FnOnce(Finish, &mut App)>;
pub type OpenUrls = Rc<dyn Fn(Vec<String>, &mut App)>;
pub fn run_gated(
    factory: integration::Factory,
    gate: Gate,
    open_urls: OpenUrls,
    drop_directory: PathBuf,
) -> anyhow::Result<()> {
    let _ = drop_directory;
    launch(false, Some(factory), Some(gate), Some(open_urls), None)
}
fn launch(
    smoke: bool,
    factory: Option<integration::Factory>,
    gate: Option<Gate>,
    open_urls: Option<OpenUrls>,
    _: Option<PathBuf>,
) -> anyhow::Result<()> {
    if let Some(e) = theme::load_from_env() {
        eprintln!("{e}");
    }
    let app =
        Application::with_platform(gpui_linux::current_platform(smoke)).with_accessibility_forced();
    let (urls_tx, urls_rx) = async_channel::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = urls_tx.try_send(urls);
    });
    let ready = Rc::new(std::cell::Cell::new(false));
    if !smoke {
        let ready = ready.clone();
        app.on_reopen(move |cx| {
            if ready.get() {
                reopen_editor(cx)
            }
        });
    }
    app.run(move |cx| {
        if let Some(open_urls) = open_urls {
            cx.spawn(async move |cx| {
                while let Ok(urls) = urls_rx.recv().await {
                    cx.update(|cx| open_urls(urls, cx));
                }
            })
            .detach();
        }
        if let Some(factory) = factory {
            cx.set_global(integration::AppIntegration(factory));
        }
        native::install_menus();
        intercept_keys(cx);
        if !smoke {
            // Linux has no Dock to keep an app without windows: the last
            // editor window closing quits, through the quit coordinator.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    quit(cx);
                }
            })
            .detach();
        }
        if smoke {
            open_editor_window(cx, false, None, None);
        } else if let Some(gate) = gate {
            gate(
                Rc::new(move |cx| {
                    restore_session(cx);
                    ready.set(true);
                }),
                cx,
            );
        } else {
            restore_session(cx);
            ready.set(true);
        }
        if smoke {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });
    Ok(())
}
/// Whether the left mouse button is down: a drag whose release went
/// elsewhere ends when it is not.
pub fn left_button_held() -> bool {
    gpui::left_mouse_button_held()
}
pub fn tokens() -> Tokens {
    let scheme = scheme_override().unwrap_or(match system_dark_mode() {
        true => Scheme::Dark,
        false => Scheme::Light,
    });
    let accessibility = native::settings();
    theme::tokens(scheme, accessibility)
}
/// Settings › General › Appearance's Light or Dark (`None`: Match System),
/// the app's own in place of macOS's NSApp appearance.
static SCHEME_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// An override set and not yet taken by the open windows.
static APPEARANCE_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_scheme_override(scheme: Option<Scheme>) {
    use std::sync::atomic::Ordering;
    let v = match scheme {
        None => 0,
        Some(Scheme::Light) => 1,
        Some(_) => 2,
    };
    if SCHEME_OVERRIDE.swap(v, Ordering::Relaxed) != v {
        APPEARANCE_PENDING.store(true, Ordering::Relaxed);
    }
}
/// The forced scheme: `PM_NATIVE_APPEARANCE` (development), else the
/// profile's Appearance.
pub fn scheme_override() -> Option<Scheme> {
    match std::env::var("PM_NATIVE_APPEARANCE").as_deref() {
        Ok("light") => return Some(Scheme::Light),
        Ok("dark") => return Some(Scheme::Dark),
        _ => {}
    }
    match SCHEME_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Some(Scheme::Light),
        2 => Some(Scheme::Dark),
        _ => None,
    }
}
/// Every window takes a newly set Appearance, as each does when the
/// desktop's colour scheme changes: editors rebuild their tokens, the rest
/// redraw.
pub fn refresh_appearance(cx: &mut App) {
    if !APPEARANCE_PENDING.swap(false, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    for handle in cx.windows() {
        if let Some(editor) = handle.downcast::<view::Editor>() {
            let _ = editor.update(cx, |v, window, cx| v.follow_appearance(window, cx));
        }
        let _ = handle.update(cx, |_, window, _| window.refresh());
    }
}
/// XDG/GTK dark-mode detection; Powermove defaults to dark when the portal is unavailable.
pub fn system_dark_mode() -> bool {
    if let Ok(out) = ProcessCommand::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout);
        return s.contains("dark") || s.contains("prefer-dark");
    }
    true
}
pub fn open_with_system(path: &std::path::Path) {
    let _ = ProcessCommand::new("xdg-open").arg(path).spawn();
}
fn reopen_editor(cx: &mut App) {
    if cx
        .windows()
        .into_iter()
        .all(|h| h.downcast::<view::Editor>().is_none())
    {
        open_editor(cx);
    }
}
pub fn open_editor(cx: &mut App) {
    open_editor_window(cx, true, None, None)
}
pub fn open_editor_tab(cx: &mut App, leader: u64) {
    let leader = (crate::tabs_mode() && leader != 0).then_some(leader);
    open_editor_window(cx, true, None, leader)
}
fn next_window_id() -> u64 {
    thread_local! {static NEXT:std::cell::Cell<u64>=const{std::cell::Cell::new(0)};}
    let saved = view::session_path()
        .filter(|p| p.exists())
        .and_then(|p| session::Session::load(&p).ok())
        .map_or(1, |s| s.next_id());
    NEXT.with(|n| {
        let id = n.get().max(saved);
        n.set(id + 1);
        id
    })
}
fn open_editor_window(
    cx: &mut App,
    visible: bool,
    restore: Option<session::WindowState>,
    tab_leader: Option<u64>,
) {
    let t = tokens();
    let m = t.metrics;
    let focus = visible && restore.is_none();
    let screens = cx
        .displays()
        .iter()
        .map(|d| frame_of(d.visible_bounds()))
        .collect::<Vec<_>>();
    let default_frame = [
        m.toolbar as f64,
        m.toolbar as f64,
        m.window_width as f64,
        m.window_height as f64,
    ];
    let bounds = initial_bounds(
        restore.as_ref().map(|s| (s.frame, s.fullscreen)),
        default_frame,
        &screens,
    );
    let result = cx.open_window(
        WindowOptions::new()
            .show(visible)
            .focus(focus)
            .window_bounds(Some(bounds)),
        move |window, cx| {
            window.set_window_title("Untitled");
            let (host, rx) = native::Host::install(window, t.clone());
            let window_id = if visible {
                restore.as_ref().map_or_else(next_window_id, |s| s.id)
            } else {
                0
            };
            register_window(window.window_handle(), &host);
            if let Some(s) = restore.as_ref().filter(|_| visible) {
                let mut h = host.borrow_mut();
                h.restored_project = Some((s.project.clone(), keeps_windows()));
                h.restored_front = native::front_restoring() == Some(s.id);
                h.restored_pages = s.pages.clone();
                h.restored_name = s.name.clone();
                // Its title says which project it is from the first frame.
                if let Some(name) = &s.name {
                    window.set_window_title(name);
                }
            }
            if visible {
                let h = host.borrow();
                h.set_window_id(window_id);
                if let Some(s) = restore.as_ref() {
                    h.apply_frame(s.frame, s.fullscreen);
                }
                if let Some(leader) = tab_leader {
                    h.join_tabs(leader);
                }
            }
            window.bounds_changed(cx);
            if visible {
                sync_window_state(&host.borrow(), window);
            }
            let integration = cx
                .try_global::<integration::AppIntegration>()
                .map(|g| g.0.clone())
                .map(|f| f(host.clone(), window, cx));
            let integrated = integration.is_some();
            let editor = cx.new(|cx| {
                let mut e = view::Editor::new(t, Some(host), cx);
                if let Some(i) = &integration {
                    i.observe(cx);
                }
                e.integration = integration;
                if let Some(s) = &restore {
                    e.restore(s);
                } else {
                    e.window_id = window_id;
                }
                e
            });
            editor.update(cx, |v, cx| {
                cx.observe_window_appearance(window, |v, w, cx| v.follow_appearance(w, cx))
                    .detach();
                // The desktop sends no notification this host can observe for
                // contrast and motion settings, so they are re-read in the
                // background; a change restyles the window (macOS: the
                // workspace's display-options notification).
                let window_handle = window.window_handle();
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_secs(3))
                            .await;
                        let changed = cx
                            .background_executor()
                            .spawn(async { accessibility::refresh() })
                            .await;
                        if this.upgrade().is_none() {
                            break;
                        }
                        if changed {
                            let _ = window_handle.update(cx, |_, window, cx| {
                                let _ = this.update(cx, |v, cx| v.follow_appearance(window, cx));
                            });
                        }
                    }
                })
                .detach();
                cx.observe_window_bounds(window, |v, w, cx| {
                    if let Some(h) = &v.host {
                        sync_window_state(&h.borrow(), w);
                    }
                    v.schedule_session(cx)
                })
                .detach();
                cx.observe_window_activation(window, |v, w, cx| {
                    if let Some(h) = &v.host {
                        let h = h.borrow();
                        h.window.set_key(w.is_window_active());
                        if w.is_window_active() {
                            window_became_front(w.window_handle());
                        } else {
                            h.release_held_keys();
                            h.close_menu();
                        }
                    }
                    v.schedule_session(cx);
                    if !w.is_window_active() {
                        v.cancel_gesture(cx);
                    }
                })
                .detach();
                v.persist_session();
            });
            let shown_title = Rc::new(std::cell::RefCell::new(String::from("Untitled")));
            window
                .observe(&editor, cx, move |editor, window, cx| {
                    let Some(title) = editor
                        .read(cx)
                        .host
                        .as_ref()
                        .map(|h| window_title(&h.borrow().document_title().0))
                    else {
                        return;
                    };
                    if *shown_title.borrow() != title {
                        window.set_window_title(&title);
                        *shown_title.borrow_mut() = title;
                    }
                })
                .detach();
            if !integrated {
                let closing = editor.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    let _ = closing.update(cx, |v, _| v.forget_session());
                    true
                });
            }
            let weak = editor.downgrade();
            let handle = window.window_handle();
            // Keys go to the editor until something else takes the keyboard.
            if focus {
                let editor_focus = editor.read(cx).shell_focus();
                window.focus(&editor_focus, cx);
            }
            let loop_host = editor.read(cx).host.clone();
            cx.spawn(async move |cx| {
                while let Ok(cmd) = rx.recv().await {
                    let r = handle.update(cx, |_, window, cx| {
                        let shell = match cmd.name.as_str() {
                            native::REPLAY_KEYS => true,
                            native::WINDOW_OPS => {
                                let ops = loop_host
                                    .as_ref()
                                    .map(|h| h.borrow().take_window_ops())
                                    .unwrap_or_default();
                                let picks = loop_host
                                    .as_ref()
                                    .map(|h| h.borrow().take_menu_picks())
                                    .unwrap_or_default();
                                for (choose, index) in picks {
                                    choose(index, cx);
                                }
                                for op in ops {
                                    match op {
                                        native::WindowOp::Activate => window.activate(),
                                        native::WindowOp::Close => window.perform_close(cx),
                                        native::WindowOp::Refresh => window.refresh(),
                                        native::WindowOp::Minimize => window.minimize_window(),
                                        native::WindowOp::Zoom => window.zoom_window(),
                                        native::WindowOp::FullScreen => window.toggle_fullscreen(),
                                    }
                                }
                                true
                            }
                            "quit" => {
                                if let (Some(token), Some(h)) = (cmd.token, &loop_host) {
                                    h.borrow_mut().resolve(token, true);
                                }
                                quit(cx);
                                true
                            }
                            _ => false,
                        };
                        let r = if shell {
                            Ok(())
                        } else {
                            weak.update(cx, |v, cx| v.command(cmd, window, cx))
                        };
                        if let Some(h) = &loop_host {
                            deliver_replays(h, window, cx);
                        }
                        r
                    });
                    if r.is_err() {
                        break;
                    }
                }
            })
            .detach();
            editor
        },
    );
    if let Err(e) = result {
        eprintln!("Could not open editor: {e}");
    }
}
fn frame_of(b: Bounds<Pixels>) -> [f64; 4] {
    [
        b.origin.x.into(),
        b.origin.y.into(),
        b.size.width.into(),
        b.size.height.into(),
    ]
}
fn bounds_of(f: [f64; 4]) -> Bounds<Pixels> {
    Bounds::new(
        point(px(f[0] as f32), px(f[1] as f32)),
        size(px(f[2] as f32), px(f[3] as f32)),
    )
}
/// The bounds a window opens with: a restored frame (top-left origin, GPUI
/// global pixels on Linux) is enlarged if tiny and moved onto a screen, and a
/// window saved full screen reopens full screen over that frame.
fn initial_bounds(
    restore: Option<([f64; 4], bool)>,
    default: [f64; 4],
    screens: &[[f64; 4]],
) -> WindowBounds {
    match restore {
        Some((frame, fullscreen)) => {
            let frame = session::constrain_to_screens(session::sane_frame(frame), screens);
            if fullscreen {
                WindowBounds::Fullscreen(bounds_of(frame))
            } else {
                WindowBounds::Windowed(bounds_of(frame))
            }
        }
        None => WindowBounds::Windowed(bounds_of(session::constrain_to_screens(default, screens))),
    }
}
/// Mirrors the platform window's frame and full-screen state into the host,
/// which the session reads; the frame kept while full screen is the restore frame.
fn sync_window_state(host: &native::Host, window: &Window) {
    let (b, fullscreen) = match window.window_bounds() {
        WindowBounds::Windowed(b) | WindowBounds::Maximized(b) => (b, false),
        WindowBounds::Fullscreen(b) => (b, true),
    };
    host.apply_frame(frame_of(b), fullscreen || window.is_fullscreen());
}
fn window_title(document: &str) -> String {
    let document = document.trim();
    if document.is_empty() {
        "Powermove".into()
    } else {
        document.into()
    }
}
/// The windows a launch reopens from `s` and the one in front, as on macOS:
/// the bounded launch plan (every window unless `PM_NATIVE_RESTORE=one`),
/// with the saved key window in front when it is reopened, else the first.
fn restore_choice(s: &session::Session, tabs: bool, all: bool) -> (Vec<session::WindowState>, Option<u64>) {
    let plan = s.launch_plan(tabs, all);
    let front = s
        .key
        .filter(|k| plan.iter().any(|w| w.id == *k))
        .or_else(|| plan.first().map(|w| w.id));
    (plan, front)
}
/// Every window and tab comes back on relaunch with its project, as on
/// macOS. `PM_NATIVE_RESTORE=one` brings back the front window alone.
fn keeps_windows() -> bool {
    std::env::var("PM_NATIVE_RESTORE").as_deref() != Ok("one")
}
/// Reopens the saved windows, with the one that was in front opened last
/// so it lies over the others. With no session, one new window.
fn restore_session(cx: &mut App) {
    let path = view::session_path().filter(|p| p.exists());
    let (plan, front) = path
        .as_ref()
        .and_then(|p| match session::Session::load(p) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("Window session could not be restored: {e}");
                None
            }
        })
        .map(|s| restore_choice(&s, crate::tabs_mode(), keeps_windows()))
        .unwrap_or_default();
    // The file holds what this launch reopens and nothing older (PM-392),
    // queued before any window writes its own state.
    if let Some(path) = &path
        && !plan.is_empty()
    {
        session::write(
            path,
            session::Change::Replace(session::Session {
                version: 1,
                windows: plan.clone(),
                key: front,
                complete: true,
            }),
        );
    }
    if plan.is_empty() {
        open_editor_window(cx, true, None, None);
        return;
    }
    if plan.len() > 1 {
        native::set_front_restoring(front);
        native::set_restore_arranging(true);
    }
    for state in session::front_first(plan, front) {
        let id = state.id;
        let leader = state.tab_group;
        open_editor_window(cx, true, Some(state), None);
        if let Some(leader) = leader {
            native::join_restored_tab(leader, id);
        }
    }
    if let Some(id) = front {
        native::bring_session_window(id);
    }
    native::set_restore_arranging(false);
}
struct Settings {
    motion: crate::motion::Motion<u64>,
    tokens: Tokens,
    selected: usize,
    focus: FocusHandle,
}
const SECTIONS: [&str; 5] = [
    "Project",
    "General",
    "Accounts",
    "Transcription",
    "Extensions",
];
impl Settings {
    fn motion(&mut self) -> &mut crate::motion::Motion<u64> {
        &mut self.motion
    }
}
impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.motion.frame(window);
        let t = self.tokens.clone();
        let kit = crate::kit::Kit::new(&t, &self.motion, Self::motion, window, cx);
        let mut sidebar = kit.utility_sidebar();
        for (i, section) in SECTIONS.iter().enumerate() {
            let symbol = [
                "folder",
                "gearshape",
                "person.crop.circle",
                "waveform",
                "puzzlepiece.extension",
            ][i];
            sidebar = sidebar.child(
                kit.nav_row(
                    format!("settings-{i}"),
                    symbol,
                    (*section).into(),
                    None,
                    i == self.selected,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.selected = i;
                    cx.notify();
                })),
            );
        }
        // The full publication-backed Settings surface is mounted by the app
        // integration; this shell fallback keeps Settings usable headlessly.
        let body = div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(kit.empty_state(
                "gearshape",
                SECTIONS[self.selected],
                "Open a project to change its settings.",
            ));
        kit.utility_window(
            "Settings",
            Some(sidebar.into_any_element()),
            vec![],
            body.into_any_element(),
            vec![],
        )
        .track_focus(&self.focus)
        .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
            match e.keystroke.key.as_str() {
                "up" => v.selected = v.selected.saturating_sub(1),
                "down" => v.selected = (v.selected + 1).min(SECTIONS.len() - 1),
                "home" => v.selected = 0,
                "end" => v.selected = SECTIONS.len() - 1,
                "escape" => w.remove_window(),
                _ => {}
            }
            cx.notify();
        }))
    }
}
pub(crate) fn open_settings(cx: &mut App) {
    let existing = cx
        .windows()
        .into_iter()
        .find(|w| w.downcast::<Settings>().is_some());
    if let Some(w) = existing {
        let _ = w.update(cx, |_, w, _| w.activate());
        return;
    }
    let t = tokens();
    let m = t.metrics;
    let _ = cx.open_window(
        WindowOptions::new()
            .titlebar(Some(TitlebarOptions {
                title: Some("Settings".into()),
                ..Default::default()
            }))
            .window_bounds(Some(WindowBounds::Windowed(Bounds::new(
                point(px(m.toolbar), px(m.toolbar)),
                size(px(m.settings_width), px(m.settings_height)),
            )))),
        |w, cx| {
            let entity = cx.new(|cx| Settings {
                motion: crate::motion::Motion::default(),
                tokens: t,
                selected: 0,
                focus: cx.focus_handle(),
            });
            let f = entity.read(cx).focus.clone();
            w.focus(&f, cx);
            entity
        },
    );
}

#[cfg(test)]
mod window_state_tests {
    use super::{bounds_of, frame_of, initial_bounds, restore_choice, window_title};
    use crate::session::{MAX_RESTORED, NO_PROJECT, Session, WindowState};
    use gpui::{WindowBounds, px};

    fn w(id: u64, project: &str) -> WindowState {
        WindowState {
            id,
            frame: [10., 10., 800., 600.],
            project: project.into(),
            workspace: "edit".into(),
            tab_group: None,
            tab_index: 0,
            pages: vec![],
            fullscreen: false,
            name: None,
        }
    }

    #[test]
    fn a_relaunch_reopens_every_window_with_the_key_one_in_front() {
        let s = Session {
            version: 1,
            windows: vec![w(1, "a"), w(2, "b"), w(3, "c")],
            key: Some(2),
            complete: true,
        };
        let (plan, front) = restore_choice(&s, false, true);
        assert_eq!(plan.iter().map(|w| w.id).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(front, Some(2));
        let order: Vec<u64> = crate::session::front_first(plan, front)
            .iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(order.last(), Some(&2), "the front window opens last, over the others");
    }

    #[test]
    fn restore_one_brings_back_only_the_key_window() {
        let s = Session {
            version: 1,
            windows: vec![w(1, "a"), w(2, "b"), w(3, "c")],
            key: Some(3),
            complete: true,
        };
        let (plan, front) = restore_choice(&s, false, false);
        assert_eq!(plan.iter().map(|w| w.id).collect::<Vec<_>>(), [3]);
        assert_eq!(front, Some(3));
    }

    #[test]
    fn a_huge_session_is_bounded_and_drops_home_windows() {
        let mut windows: Vec<WindowState> = (1..=40).map(|id| w(id, NO_PROJECT)).collect();
        windows.extend((41..=80).map(|id| w(id, &format!("p{id}"))));
        let s = Session { version: 1, windows, key: Some(5), complete: true };
        let (plan, front) = restore_choice(&s, false, true);
        assert!(plan.len() <= MAX_RESTORED);
        assert!(plan.iter().all(|w| w.project != NO_PROJECT));
        // The key window was a Home window that did not come back.
        assert_eq!(front, plan.first().map(|w| w.id));
    }

    #[test]
    fn an_earlier_builds_session_reopens_its_key_window_only() {
        let s = Session {
            version: 1,
            windows: vec![w(1, "a"), w(2, "b")],
            key: Some(1),
            complete: false,
        };
        let (plan, _) = restore_choice(&s, false, true);
        assert_eq!(plan.iter().map(|w| w.id).collect::<Vec<_>>(), [1]);
    }

    const SCREEN: [f64; 4] = [0., 0., 1920., 1080.];

    #[test]
    fn restored_frames_land_on_a_screen_and_keep_full_screen() {
        let WindowBounds::Windowed(b) =
            initial_bounds(Some(([3000., 50., 800., 600.], false)), SCREEN, &[SCREEN])
        else {
            panic!("windowed frame reopened in another state")
        };
        assert_eq!(frame_of(b), [1120., 50., 800., 600.]);
        let WindowBounds::Fullscreen(b) =
            initial_bounds(Some(([10., 20., 1., 1.], true)), SCREEN, &[SCREEN])
        else {
            panic!("full-screen window reopened windowed")
        };
        assert_eq!(&frame_of(b)[..2], &[10., 20.]);
        assert!(b.size.width > px(1.) && b.size.height > px(1.));
    }

    #[test]
    fn a_first_window_uses_the_default_frame() {
        let default = [40., 40., 1440., 900.];
        assert_eq!(
            initial_bounds(None, default, &[SCREEN]),
            WindowBounds::Windowed(bounds_of(default))
        );
        assert_eq!(
            initial_bounds(None, default, &[]),
            WindowBounds::Windowed(bounds_of(default))
        );
    }

    #[test]
    fn titles_name_the_document() {
        assert_eq!(window_title("Trip Edit"), "Trip Edit");
        assert_eq!(window_title("  "), "Powermove");
    }
}
