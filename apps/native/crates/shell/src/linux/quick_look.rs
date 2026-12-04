//! Space on the Project panel's selection and a click on an attachment: an
//! in-app preview window standing in for macOS Quick Look (there is no
//! cross-desktop Quick Look panel). It keeps Quick Look's behaviour: the
//! files in the selection's order under the names the Project shows, the
//! arrow keys moving through them, Space or Escape closing it, a click on the
//! item showing closing it and a click on a sibling jumping to it. The app
//! decides what each file previews as ([`Resolve`]); "Open" hands the file to
//! the desktop's default application, as Quick Look's "Open with" does.
use gpui::{prelude::*, *};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

/// One file to preview, under the name the Project shows.
#[derive(Clone, Debug, PartialEq)]
pub struct QuickLookItem {
    pub path: PathBuf,
    pub title: String,
}

/// What a file previews as.
#[derive(Clone, Debug, PartialEq)]
pub enum Preview {
    /// A picture GPUI draws (the file itself, or a poster/waveform made for it).
    Image(PathBuf),
    /// The start of a text file.
    Text(String),
    /// Nothing drawable: the file's kind, with Open.
    Info(String),
}

/// Runs off the main thread, once per file per preview window.
pub type Resolve = Arc<dyn Fn(&Path) -> Preview + Send + Sync>;

#[derive(Debug)]
enum Request {
    Toggle(Vec<(PathBuf, String)>),
    ShowAt(Vec<(PathBuf, String)>, usize),
}

static REQUESTS: OnceLock<async_channel::Sender<Request>> = OnceLock::new();
static SHOWING: AtomicBool = AtomicBool::new(false);

/// Whether the preview window is showing.
pub fn quick_look_showing() -> bool {
    SHOWING.load(Ordering::Acquire)
}

/// Space on the selection: the preview of `files`, or closed if showing.
pub fn quick_look_toggle(files: Vec<(PathBuf, String)>) {
    send(Request::Toggle(files));
}

/// The preview of `files` from `initial_index`; the item showing closes it.
pub fn quick_look_show_at(files: Vec<(PathBuf, String)>, initial_index: usize) {
    send(Request::ShowAt(files, initial_index));
}

fn send(request: Request) {
    if let Some(tx) = REQUESTS.get() {
        let _ = tx.try_send(request);
    }
}

/// Once per app: serves the requests above on the main thread.
pub fn quick_look_install(resolve: Resolve, cx: &mut App) {
    let (tx, rx) = async_channel::unbounded();
    if REQUESTS.set(tx).is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        let mut model = Model::default();
        while let Ok(request) = rx.recv().await {
            let exists = |p: &Path| p.is_file();
            // The window can close without a request (its close button).
            model.visible = quick_look_showing();
            let change = match request {
                Request::Toggle(files) => model.toggle(files, exists),
                Request::ShowAt(files, index) => model.show_at(files, index, exists),
            };
            let (items, index) = (model.items.clone(), model.index);
            let resolve = resolve.clone();
            cx.update(|cx| present(change, items, index, resolve, cx));
        }
    })
    .detach();
}

/// What a request did to the preview.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Change {
    Opened,
    Moved,
    Closed,
    Unchanged,
}

/// Quick Look's panel state, without a window.
#[derive(Default, Debug)]
pub(crate) struct Model {
    pub items: Vec<QuickLookItem>,
    pub index: usize,
    pub visible: bool,
}

impl Model {
    pub fn toggle(
        &mut self,
        files: Vec<(PathBuf, String)>,
        exists: impl Fn(&Path) -> bool,
    ) -> Change {
        if self.visible {
            self.visible = false;
            return Change::Closed;
        }
        self.show_at(files, 0, exists)
    }

    /// Files that are gone are left out; none left, nothing opens.
    pub fn show_at(
        &mut self,
        files: Vec<(PathBuf, String)>,
        initial: usize,
        exists: impl Fn(&Path) -> bool,
    ) -> Change {
        let mut kept = Vec::with_capacity(files.len());
        let mut index = 0;
        for (i, (path, title)) in files.into_iter().enumerate() {
            if exists(&path) {
                if i == initial {
                    index = kept.len();
                }
                kept.push(QuickLookItem { path, title });
            }
        }
        if kept.is_empty() {
            return Change::Unchanged;
        }
        let index = index.min(kept.len() - 1);
        if self.visible && self.items == kept {
            if self.index == index {
                self.visible = false;
                return Change::Closed;
            }
            self.index = index;
            return Change::Moved;
        }
        self.items = kept;
        self.index = index;
        self.visible = true;
        Change::Opened
    }

    /// The arrow keys: the neighbour, stopping at either end.
    pub fn step(&mut self, forward: bool) -> Change {
        let last = self.items.len().saturating_sub(1);
        let next = if forward {
            (self.index + 1).min(last)
        } else {
            self.index.saturating_sub(1)
        };
        if next == self.index {
            return Change::Unchanged;
        }
        self.index = next;
        Change::Moved
    }
}

fn window(cx: &App) -> Option<WindowHandle<QuickLook>> {
    cx.windows()
        .into_iter()
        .find_map(|w| w.downcast::<QuickLook>())
}

fn present(
    change: Change,
    items: Vec<QuickLookItem>,
    index: usize,
    resolve: Resolve,
    cx: &mut App,
) {
    match change {
        Change::Unchanged => {}
        Change::Closed => {
            SHOWING.store(false, Ordering::Release);
            if let Some(w) = window(cx) {
                let _ = w.update(cx, |_, window, _| window.remove_window());
            }
        }
        Change::Moved | Change::Opened => {
            if let Some(w) = window(cx) {
                let _ = w.update(cx, |v, window, cx| {
                    if change == Change::Opened {
                        v.model.items = items;
                        v.previews.clear();
                    }
                    v.model.index = index;
                    v.model.visible = true;
                    v.shown(window, cx);
                    window.activate();
                });
                SHOWING.store(true, Ordering::Release);
                return;
            }
            let size = size(px(760.), px(560.));
            let opened = cx.open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions {
                        title: Some(items[index].title.clone().into()),
                        ..Default::default()
                    }),
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
                    app_id: Some("powermove".into()),
                    ..Default::default()
                },
                move |window, cx| {
                    let view = cx.new(|cx| QuickLook {
                        model: Model {
                            items,
                            index,
                            visible: true,
                        },
                        previews: HashMap::new(),
                        resolve,
                        focus: cx.focus_handle(),
                    });
                    window.on_window_should_close(cx, |_, _| {
                        SHOWING.store(false, Ordering::Release);
                        true
                    });
                    view.update(cx, |v, cx| v.shown(window, cx));
                    view
                },
            );
            if let Ok(opened) = &opened {
                // X11 ignores raises and focus requests sent before the window
                // manager has mapped the window; ask once it is on screen.
                let opened = opened.clone();
                cx.spawn(async move |cx| {
                    // The X server rejects focus for a not-yet-viewable window
                    // without telling the caller which attempt was too early.
                    // A few attempts span the window manager's mapping latency.
                    for _ in 0..25 {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                        let activated = cx.update(|cx| {
                            opened
                                .update(cx, |_, window, _| {
                                    window.activate();
                                    window.refresh();
                                })
                                .is_ok()
                        });
                        if !activated {
                            break;
                        }
                    }
                })
                .detach();
            }
            SHOWING.store(opened.is_ok(), Ordering::Release);
        }
    }
}

/// The preview window's view.
pub struct QuickLook {
    model: Model,
    previews: HashMap<PathBuf, Preview>,
    resolve: Resolve,
    focus: FocusHandle,
}

impl QuickLook {
    fn current(&self) -> Option<&QuickLookItem> {
        self.model.items.get(self.model.index)
    }

    /// Titles the window, takes the keys and starts resolving the item shown.
    fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.current().cloned() else {
            return;
        };
        window.set_window_title(&item.title);
        window.focus(&self.focus, cx);
        if !self.previews.contains_key(&item.path) {
            let resolve = self.resolve.clone();
            let path = item.path.clone();
            cx.spawn(async move |this, cx| {
                let preview = cx
                    .background_executor()
                    .spawn(async move { resolve(&path) })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    v.previews.insert(item.path, preview);
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        match key {
            "space" | "escape" => {
                SHOWING.store(false, Ordering::Release);
                window.remove_window();
            }
            "left" | "up" | "right" | "down" => {
                if self.model.step(matches!(key, "right" | "down")) == Change::Moved {
                    self.shown(window, cx);
                }
            }
            _ => {}
        }
    }
}

impl Render for QuickLook {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = crate::linux::tokens();
        let c = &t.colors;
        let item = self.current().cloned();
        let count = self.model.items.len();
        let mut header = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .h(px(36.))
            .border_b_1()
            .border_color(rgb(c.separator))
            .text_color(rgb(c.text))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .child(item.as_ref().map(|i| i.title.clone()).unwrap_or_default()),
            );
        if count > 1 {
            header = header.child(
                div()
                    .text_color(rgb(c.secondary))
                    .child(format!("{} of {count}", self.model.index + 1)),
            );
        }
        if let Some(item) = &item {
            let path = item.path.clone();
            header = header.child(
                div()
                    .id("quick-look-open")
                    .px(px(10.))
                    .py(px(3.))
                    .rounded(px(5.))
                    .bg(rgb(c.fill))
                    .hover(|s| s.bg(rgb(c.hover)))
                    .cursor_pointer()
                    .child("Open")
                    .on_click(move |_, _, _| crate::linux::open_with_system(&path)),
            );
        }
        let preview = item
            .as_ref()
            .and_then(|i| self.previews.get(&i.path))
            .cloned();
        let body: AnyElement = match preview {
            None => div()
                .text_color(rgb(c.secondary))
                .child("Loading…")
                .into_any_element(),
            Some(Preview::Image(path)) => img(path)
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            Some(Preview::Text(text)) => div()
                .id("quick-look-text")
                .size_full()
                .overflow_y_scroll()
                .p(px(16.))
                .font_family(pm_design::MONO_FONT)
                .text_size(px(12.))
                .text_color(rgb(c.text))
                .child(text)
                .into_any_element(),
            Some(Preview::Info(kind)) => {
                let title = item.as_ref().map(|i| i.title.clone()).unwrap_or_default();
                crate::kit::empty_state(&t, "doc", &title, &kind).into_any_element()
            }
        };
        div()
            .key_context("PmQuickLook")
            .track_focus(&self.focus)
            .on_key_down(
                cx.listener(|v, e: &KeyDownEvent, w, cx| v.key(e.keystroke.key.as_str(), w, cx)),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(c.window))
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, Model};
    use std::path::{Path, PathBuf};

    fn files(names: &[&str]) -> Vec<(PathBuf, String)> {
        names
            .iter()
            .map(|n| (PathBuf::from(format!("/media/{n}")), n.to_string()))
            .collect()
    }
    fn all(_: &Path) -> bool {
        true
    }

    #[test]
    fn missing_files_are_left_out_and_the_pressed_one_stays_current() {
        let mut m = Model::default();
        let gone = |p: &Path| !p.ends_with("b.png");
        assert_eq!(
            m.show_at(files(&["a.png", "b.png", "c.mov"]), 2, gone),
            Change::Opened
        );
        assert_eq!(m.items.len(), 2);
        assert_eq!(m.items[m.index].title, "c.mov");
        let mut empty = Model::default();
        assert_eq!(empty.show_at(files(&["b.png"]), 0, gone), Change::Unchanged);
        assert!(!empty.visible);
    }

    #[test]
    fn the_shown_item_closes_and_a_sibling_jumps() {
        let mut m = Model::default();
        let set = files(&["a.png", "b.png", "c.png"]);
        assert_eq!(m.show_at(set.clone(), 0, all), Change::Opened);
        assert!(m.visible);
        assert_eq!(m.show_at(set.clone(), 2, all), Change::Moved);
        assert_eq!(m.index, 2);
        assert_eq!(m.show_at(set.clone(), 2, all), Change::Closed);
        assert!(!m.visible);
        // Closed, the same item opens it again.
        assert_eq!(m.show_at(set.clone(), 2, all), Change::Opened);
        // Another set replaces the open one.
        assert_eq!(m.show_at(files(&["d.png"]), 0, all), Change::Opened);
        assert_eq!(m.toggle(set.clone(), all), Change::Closed);
        assert_eq!(m.toggle(set, all), Change::Opened);
        assert_eq!(m.index, 0);
    }

    #[test]
    fn arrows_walk_the_selection_and_stop_at_the_ends() {
        let mut m = Model::default();
        m.show_at(files(&["a", "b", "c"]), 0, all);
        assert_eq!(m.step(false), Change::Unchanged);
        assert_eq!(m.step(true), Change::Moved);
        assert_eq!(m.step(true), Change::Moved);
        assert_eq!(m.index, 2);
        assert_eq!(m.step(true), Change::Unchanged);
        assert_eq!(m.step(false), Change::Moved);
        assert_eq!(m.index, 1);
    }
}
