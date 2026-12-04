//! Linux application host. Uses GPUI's Linux platform and portable shell chrome.
use crate::{integration, native, session, theme, view};
use gpui::{prelude::*, *};
use pm_design::{Scheme, Tokens};
use std::{path::PathBuf, process::Command as ProcessCommand, rc::Rc};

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
pub fn left_button_held() -> bool {
    false
}
pub fn tokens() -> Tokens {
    let scheme = match system_dark_mode() {
        true => Scheme::Dark,
        false => Scheme::Light,
    };
    let accessibility = native::settings();
    theme::tokens(scheme, accessibility)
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
    let result = cx.open_window(
        WindowOptions::new()
            .show(visible)
            .focus(focus)
            .window_bounds(Some(WindowBounds::Windowed(Bounds::new(
                point(px(m.toolbar), px(m.toolbar)),
                size(px(m.window_width), px(m.window_height)),
            )))),
        move |window, cx| {
            window.set_window_title("Untitled");
            let (host, rx) = native::Host::install(window, t.clone());
            let window_id = if visible {
                restore.as_ref().map_or_else(next_window_id, |s| s.id)
            } else {
                0
            };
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
                cx.observe_window_bounds(window, |v, _, cx| v.schedule_session(cx))
                    .detach();
                cx.observe_window_activation(window, |v, w, cx| {
                    v.schedule_session(cx);
                    if !w.is_window_active() {
                        v.cancel_gesture(cx);
                    }
                })
                .detach();
                v.persist_session();
            });
            if !integrated {
                let closing = editor.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    let _ = closing.update(cx, |v, _| v.forget_session());
                    true
                });
            }
            let weak = editor.downgrade();
            let handle = window.window_handle();
            cx.spawn(async move |cx| {
                while let Ok(cmd) = rx.recv().await {
                    let r = handle.update(cx, |_, window, cx| {
                        weak.update(cx, |v, cx| v.command(cmd, window, cx))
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
fn restore_session(cx: &mut App) {
    let path = view::session_path();
    let restored = path.as_deref().and_then(|p| session::Session::load(p).ok());
    if let Some(s) = restored {
        if s.windows.is_empty() {
            open_editor(cx)
        } else {
            for w in s.windows {
                open_editor_window(cx, true, Some(w), None)
            }
        }
    } else {
        open_editor(cx)
    }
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
