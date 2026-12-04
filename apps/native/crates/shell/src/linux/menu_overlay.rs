//! Linux menus: context menus, the main menu, pickers and the command
//! palette are AppKit menus and panels on macOS. Here they are one GPUI
//! overlay in the editor window, with a model that owns keyboard and pointer
//! behaviour so it can be tested without a window.
use std::{cell::RefCell, rc::Rc};

use gpui::{prelude::*, *};

use super::native::{Host, MenuEntry, MenuState};
use crate::{menu, transient::Choice};

pub const WIDTH: f32 = 264.;
const ROW: f32 = 26.;
const SEPARATOR: f32 = 9.;
const HEADER: f32 = 22.;
const PAD: f32 = 4.;
const SEARCH: f32 = 32.;
/// The most rows a level shows before it scrolls.
const MAX_HEIGHT: f32 = 480.;

#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    pub items: Vec<MenuEntry>,
    pub x: f32,
    pub y: f32,
    pub active: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The menu changed (or swallowed the input) and stays open.
    Changed,
    /// Run this command; `stays` keeps the menu open for its next rows.
    Run {
        command: String,
        stays: bool,
    },
    Close,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overlay {
    pub levels: Vec<Level>,
    /// Sent once when the menu closes, whatever closed it.
    pub completion: Option<String>,
    /// Sent when the menu closes without a choice.
    pub dismiss: Option<String>,
    /// `Some`: typing filters the rows.
    pub query: Option<String>,
    pub placeholder: String,
    /// Every row of a searchable menu, before the filter.
    all: Vec<MenuEntry>,
    /// Rows shown only for a search.
    search_only: Vec<MenuEntry>,
    /// Commands that keep the menu open.
    stays: Vec<String>,
}

fn selectable(entry: &MenuEntry) -> bool {
    entry.enabled && !entry.header && !entry.label.is_empty()
}
fn row_height(entry: &MenuEntry) -> f32 {
    if entry.label.is_empty() {
        SEPARATOR
    } else if entry.header {
        HEADER
    } else {
        ROW
    }
}
fn height(items: &[MenuEntry]) -> f32 {
    items.iter().map(row_height).sum::<f32>() + PAD * 2.
}

impl Overlay {
    /// A context menu (or the main menu) at a point.
    pub fn at(items: Vec<MenuEntry>, x: f32, y: f32, completion: Option<String>) -> Self {
        Self {
            levels: vec![Level {
                items,
                x,
                y,
                active: None,
            }],
            completion,
            ..Default::default()
        }
    }
    /// A searchable list of choices: a picker below its control, or the
    /// palette (no anchor) near the top of the window.
    pub fn choices(
        choices: &[Choice],
        anchor: Option<(f32, f32)>,
        dismiss: Option<String>,
        placeholder: &str,
    ) -> Self {
        let mut all = vec![];
        let mut search_only = vec![];
        let mut stays = vec![];
        let mut category = String::new();
        for c in choices {
            if c.stays {
                stays.push(c.command.clone());
            }
            let entry = MenuEntry {
                label: c.label.clone(),
                command: c.command.clone(),
                checked: c.checked == Some(true),
                enabled: !c.informational,
                header: c.informational,
                children: vec![],
                shortcut: menu::chord_for(menu::split_palette_command(&c.command).0)
                    .map(|chord| super::keys::label(&chord)),
            };
            if c.search_only {
                search_only.push(entry);
                continue;
            }
            if c.category != category {
                category = c.category.clone();
                if !category.is_empty() {
                    all.push(MenuEntry::header(category.clone()));
                }
            }
            all.push(entry);
        }
        let (x, y) = anchor.unwrap_or((f32::NAN, 72.));
        let mut overlay = Self {
            levels: vec![Level {
                items: vec![],
                x,
                y,
                active: None,
            }],
            dismiss,
            query: Some(String::new()),
            placeholder: placeholder.into(),
            all,
            search_only,
            stays,
            ..Default::default()
        };
        overlay.filter();
        overlay
    }
    /// Replaces a searchable menu's rows, keeping what was typed.
    pub fn set_choices(&mut self, choices: &[Choice]) {
        let next = Self::choices(choices, None, None, "");
        (self.all, self.search_only, self.stays) = (next.all, next.search_only, next.stays);
        self.filter();
    }
    fn filter(&mut self) {
        let query = self.query.clone().unwrap_or_default().to_lowercase();
        let items: Vec<MenuEntry> = if query.trim().is_empty() {
            self.all.clone()
        } else {
            let words: Vec<&str> = query.split_whitespace().collect();
            self.all
                .iter()
                .chain(&self.search_only)
                .filter(|e| selectable(e))
                .filter(|e| {
                    let label = e.label.to_lowercase();
                    words.iter().all(|w| label.contains(w))
                })
                .cloned()
                .collect()
        };
        self.levels.truncate(1);
        let level = &mut self.levels[0];
        level.active = items.iter().position(selectable);
        level.items = items;
    }
    fn step(&mut self, by: isize) {
        let Some(level) = self.levels.last_mut() else {
            return;
        };
        let n = level.items.len() as isize;
        if n == 0 {
            return;
        }
        let mut i = level
            .active
            .map_or(if by > 0 { -1 } else { n }, |i| i as isize);
        for _ in 0..n {
            i = (i + by).rem_euclid(n);
            if selectable(&level.items[i as usize]) {
                level.active = Some(i as usize);
                return;
            }
        }
    }
    /// Opens the active row's submenu. False: it has none.
    fn descend(&mut self, keyboard: bool) -> bool {
        let Some(level) = self.levels.last() else {
            return false;
        };
        let Some(i) = level.active else { return false };
        let entry = &level.items[i];
        if entry.children.is_empty() || !entry.enabled {
            return false;
        }
        let y = level.y + PAD + level.items[..i].iter().map(row_height).sum::<f32>() - PAD;
        let items = entry.children.clone();
        let active = keyboard
            .then(|| items.iter().position(selectable))
            .flatten();
        let x = level.x + WIDTH - PAD;
        self.levels.push(Level {
            items,
            x,
            y,
            active,
        });
        true
    }
    fn run(&self) -> Outcome {
        let Some(entry) = self
            .levels
            .last()
            .and_then(|l| l.active.and_then(|i| l.items.get(i)))
        else {
            return Outcome::Changed;
        };
        if !selectable(entry) || entry.command.is_empty() {
            return Outcome::Changed;
        }
        Outcome::Run {
            command: entry.command.clone(),
            stays: self.stays.contains(&entry.command),
        }
    }
    /// A key press while the menu is open: it never reaches the editor.
    pub fn key(&mut self, key: &str, typed: Option<&str>, command: bool) -> Outcome {
        match key {
            "escape" => {
                if self.levels.len() > 1 {
                    self.levels.pop();
                    return Outcome::Changed;
                }
                return Outcome::Close;
            }
            "down" => self.step(1),
            "up" => self.step(-1),
            "home" | "pageup" => {
                if let Some(l) = self.levels.last_mut() {
                    l.active = None;
                }
                self.step(1)
            }
            "end" | "pagedown" => {
                if let Some(l) = self.levels.last_mut() {
                    l.active = None;
                }
                self.step(-1)
            }
            "right" => {
                self.descend(true);
            }
            "left" => {
                if self.levels.len() > 1 {
                    self.levels.pop();
                }
            }
            "enter" | "return" => {
                if !self.descend(true) {
                    return self.run();
                }
            }
            "space" if self.query.is_none() => {
                if !self.descend(true) {
                    return self.run();
                }
            }
            "backspace" => {
                if let Some(q) = &mut self.query {
                    q.pop();
                    self.filter();
                }
            }
            _ => {
                let Some(text) = typed.filter(|_| !command) else {
                    return Outcome::Changed;
                };
                if let Some(q) = &mut self.query {
                    q.push_str(text);
                    self.filter();
                } else if let Some(level) = self.levels.last_mut() {
                    // Type-ahead: the next row starting with the letter.
                    let needle = text.to_lowercase();
                    let n = level.items.len();
                    let from = level.active.map_or(0, |i| i + 1);
                    if let Some(i) = (0..n).map(|k| (from + k) % n).find(|i| {
                        selectable(&level.items[*i])
                            && level.items[*i].label.to_lowercase().starts_with(&needle)
                    }) {
                        level.active = Some(i);
                    }
                }
            }
        }
        Outcome::Changed
    }
    /// The pointer is over row `index` of level `depth`.
    pub fn hover(&mut self, depth: usize, index: usize) -> bool {
        let Some(level) = self.levels.get(depth) else {
            return false;
        };
        if level.active == Some(index) && self.levels.len() <= depth + 2 {
            return false;
        }
        if !level.items.get(index).is_some_and(selectable) {
            return false;
        }
        self.levels.truncate(depth + 1);
        self.levels[depth].active = Some(index);
        self.descend(false);
        true
    }
    /// A click on row `index` of level `depth`.
    pub fn click(&mut self, depth: usize, index: usize) -> Outcome {
        let row = self.levels.get(depth).and_then(|l| l.items.get(index));
        if !row.is_some_and(selectable) {
            return Outcome::Changed;
        }
        self.hover(depth, index);
        if self.levels.len() > depth + 1 {
            return Outcome::Changed;
        }
        self.run()
    }
    /// Where each level is drawn: kept inside a window of `width` × `height`.
    pub fn frames(&self, width: f32, height_: f32) -> Vec<(f32, f32, f32)> {
        let mut out: Vec<(f32, f32, f32)> = vec![];
        for (depth, level) in self.levels.iter().enumerate() {
            let search = if depth == 0 && self.query.is_some() {
                SEARCH
            } else {
                0.
            };
            let h = (height(&level.items) + search).min(MAX_HEIGHT).min(height_);
            let mut x = if level.x.is_nan() {
                (width - WIDTH * 1.6) / 2.
            } else {
                level.x
            };
            let w = self.level_width(depth);
            if x + w > width {
                // A submenu that does not fit opens to the left of its parent.
                x = match out.last() {
                    Some((px, _, _)) if depth > 0 => px - w + PAD,
                    _ => width - w,
                };
            }
            let y = level.y.min(height_ - h).max(0.);
            out.push((x.max(0.), y, h));
        }
        out
    }
    pub fn level_width(&self, depth: usize) -> f32 {
        if depth == 0 && self.levels[0].x.is_nan() {
            WIDTH * 1.6
        } else {
            WIDTH
        }
    }
}

/// AppKit actions a Linux window can do itself.
pub const LINUX_ROLES: [&str; 4] = [
    menu::QUIT_ACTION,
    "performMiniaturize:",
    "performZoom:",
    "toggleFullScreen:",
];

/// The main menu, as one menu of submenus with this window's state applied.
pub fn main_menu(state: Option<&MenuState>) -> Vec<MenuEntry> {
    let entry = |item: &menu::Item| -> Option<MenuEntry> {
        if item.label.is_empty() {
            return Some(MenuEntry::separator());
        }
        // AppKit-only rows (Services, Hide, Bring All to Front) have no
        // Linux counterpart; the window's own actions do.
        if item.role.is_some() && !LINUX_ROLES.contains(&item.command.as_str()) {
            return None;
        }
        let name = item.command.as_str();
        let rows = |items: Vec<menu::Item>| -> Vec<MenuEntry> {
            items
                .iter()
                .map(|i| {
                    if i.label.is_empty() {
                        MenuEntry::separator()
                    } else {
                        row(i, state)
                    }
                })
                .collect()
        };
        let children = match name {
            "tools" => rows(menu::tools()),
            "timelineTools" => rows(menu::timeline_tools()),
            "newFile" => rows(menu::new_file()),
            "newLayers" => rows(menu::new_layers()),
            "new3d" => rows(menu::new3d()),
            "view3d" => rows(menu::view3d()),
            "workspaces" => state
                .map(|s| {
                    s.workspaces
                        .iter()
                        .map(|(id, name, _)| {
                            MenuEntry::item(name.clone(), format!("workspace:{id}"))
                                .checked(*id == s.workspace)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            "panels" => state
                .map(|s| {
                    s.panels
                        .iter()
                        .map(|(id, title)| {
                            MenuEntry::item(title.clone(), format!("panel:toggle:{id}"))
                                .checked(s.open.contains(id))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            "openRecent" => state
                .map(|s| {
                    s.recent
                        .iter()
                        .map(|(id, name)| {
                            MenuEntry::item(name.clone(), format!("openProject:{id}"))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => return Some(row(item, state)),
        };
        Some(MenuEntry::submenu(item.label.clone(), children))
    };
    menu::menus()
        .into_iter()
        .map(|(title, items)| {
            let mut children: Vec<MenuEntry> = items.iter().filter_map(entry).collect();
            // Dropped rows can leave separators at an edge or doubled.
            children.dedup_by(|a, b| a.label.is_empty() && b.label.is_empty());
            while children.first().is_some_and(|e| e.label.is_empty()) {
                children.remove(0);
            }
            while children.last().is_some_and(|e| e.label.is_empty()) {
                children.pop();
            }
            MenuEntry::submenu(title, children)
        })
        .filter(|m| !m.children.is_empty())
        .collect()
}
fn row(item: &menu::Item, state: Option<&MenuState>) -> MenuEntry {
    let mut entry = MenuEntry::item(
        item.label.clone(),
        menu::palette_command(&item.command, &item.args),
    );
    entry.shortcut = Some(super::keys::label(&item.chord)).filter(|s| !s.is_empty());
    if let Some(state) = state {
        entry.enabled = !state.disabled.contains(&item.command);
        entry.checked = state.checked.contains(&item.command);
    }
    entry
}

/// The command palette's rows for this window.
pub fn palette_choices(state: &MenuState, contributed: &[Choice]) -> Vec<Choice> {
    let mut choices: Vec<Choice> = menu::palette_rows()
        .into_iter()
        .map(|(title, command, label)| Choice::new(label, command).within(title))
        .filter(|c| {
            !state
                .disabled
                .contains(menu::split_palette_command(&c.command).0)
        })
        .collect();
    choices.push(Choice::new("Render Pending", "renderPending").within("Export"));
    for (id, title) in &state.panels {
        let open = state.open.contains(id);
        if open && !crate::layout::closable(id) {
            continue;
        }
        choices.push(
            Choice::new(
                format!("{} {title}", if open { "Hide" } else { "Show" }),
                format!("panel:toggle:{id}"),
            )
            .within("Panels"),
        );
    }
    choices.extend(contributed.iter().cloned().map(|c| {
        if c.category.is_empty() {
            c.within("Extensions")
        } else {
            c
        }
    }));
    choices.extend(state.palette_effects.iter().map(|(id, name)| {
        Choice::new(
            format!("Effect · {name}"),
            menu::palette_command("palette.addEffect", &[serde_json::json!(id)]),
        )
        .within("Effect")
        .on_search()
    }));
    choices.extend(state.palette_layers.iter().map(|(id, name)| {
        Choice::new(
            name.clone(),
            menu::palette_command("palette.selectLayer", &[serde_json::json!(id)]),
        )
        .within("Layer")
        .on_search()
    }));
    for (id, name, _) in &state.workspaces {
        choices.push(Choice::new(name.clone(), format!("workspace:{id}")).within("Workspace"));
    }
    for (label, command) in [
        ("Edit Workspace JSON…", "layout:edit"),
        ("Save Workspace…", "layout:save"),
        ("Reset Workspace", "layout:reset"),
    ] {
        choices.push(Choice::new(label, command).within("Workspace"));
    }
    choices
}

/// A menu described as JSON rows (the v4 controls' menus), as entries whose
/// command is the row's index counted in preorder: separators, headers and
/// submenu parents each take one, as the AppKit menu tags them.
pub fn json_menu(options: &[serde_json::Value]) -> Vec<MenuEntry> {
    fn build(options: &[serde_json::Value], next: &mut usize) -> Vec<MenuEntry> {
        use serde_json::Value;
        let mut entries = Vec::new();
        for option in options {
            let index = *next;
            *next += 1;
            if option.is_null() || option.get("separator") == Some(&Value::Bool(true)) {
                entries.push(MenuEntry::separator());
                continue;
            }
            let label = option
                .get("label")
                .and_then(Value::as_str)
                .or_else(|| option.as_str())
                .unwrap_or("");
            if option.get("header") == Some(&Value::Bool(true)) {
                entries.push(MenuEntry::header(label));
                continue;
            }
            let children = option
                .get("children")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            let enabled = option.get("disabled") != Some(&Value::Bool(true))
                && option.get("enabled") != Some(&Value::Bool(false));
            let mut entry = if children.is_empty() {
                MenuEntry::item(label, index.to_string())
            } else {
                MenuEntry::submenu(label, build(children, next))
            };
            entry.enabled &= enabled;
            entry.checked = option.get("checked") == Some(&Value::Bool(true));
            // The key the main menu shows for the row's command.
            entry.shortcut = option
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .and_then(menu::chord_for)
                .map(|chord| super::keys::label(&chord))
                .filter(|s| !s.is_empty());
            entries.push(entry);
        }
        entries
    }
    build(options, &mut 0)
}

fn apply(host: &Rc<RefCell<Host>>, outcome: Outcome, window: &mut Window) {
    if let Ok(host) = host.try_borrow() {
        host.menu_outcome(outcome);
    }
    window.refresh();
}

/// The open menu, drawn over the editor.
pub fn render(host: &Rc<RefCell<Host>>, window: &Window) -> Option<AnyElement> {
    let h = host.try_borrow().ok()?;
    let overlay = h.overlay.borrow().clone()?;
    let t = h.tokens.clone();
    let c = t.colors.clone();
    let viewport = window.viewport_size();
    let frames = overlay.frames(f32::from(viewport.width), f32::from(viewport.height));
    let outer = t.radius.lg;
    let inner = t.radius.nested(outer, PAD);
    let backdrop = {
        let host = host.clone();
        div()
            .id("linux-menu-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_any_mouse_down(move |_, window, cx| {
                cx.stop_propagation();
                apply(&host, Outcome::Close, window);
            })
    };
    let levels = overlay
        .levels
        .iter()
        .enumerate()
        .map(|(depth, level)| {
            let (x, y, height) = frames[depth];
            let search = (depth == 0)
                .then(|| overlay.query.clone())
                .flatten()
                .map(|query| {
                    let empty = query.is_empty();
                    div()
                        .h(px(SEARCH - PAD))
                        .mb(px(PAD))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .rounded(px(inner))
                        .bg(rgb(c.field))
                        .text_color(rgb(if empty { c.muted } else { c.text }))
                        .child(if empty {
                            overlay.placeholder.clone()
                        } else {
                            query
                        })
                });
            let rows = level.items.iter().enumerate().map(|(index, entry)| {
                if entry.label.is_empty() {
                    return div()
                        .h(px(SEPARATOR))
                        .flex()
                        .items_center()
                        .child(div().h(px(1.)).w_full().bg(rgb(c.separator)))
                        .into_any_element();
                }
                if entry.header {
                    return div()
                        .h(px(HEADER))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .text_size(px(t.typography.body - 2.))
                        .text_color(rgb(c.muted))
                        .child(entry.label.clone())
                        .into_any_element();
                }
                let active = level.active == Some(index);
                let (hover_host, click_host) = (host.clone(), host.clone());
                div()
                    .id(("linux-menu-row", depth * 10_000 + index))
                    .role(Role::MenuItem)
                    .aria_label(entry.label.clone())
                    .h(px(ROW))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(inner))
                    .when(active, |d| d.bg(rgb(c.selected_fill)))
                    .text_color(rgb(if !entry.enabled {
                        c.muted
                    } else if active {
                        c.selected_text
                    } else {
                        c.text
                    }))
                    .child(div().w(px(12.)).flex_none().child(if entry.checked {
                        "✓"
                    } else {
                        ""
                    }))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(entry.label.clone()),
                    )
                    .children(entry.shortcut.clone().map(|s| {
                        div()
                            .flex_none()
                            .text_color(rgb(if active { c.selected_text } else { c.secondary }))
                            .child(s)
                    }))
                    .when(!entry.children.is_empty(), |d| {
                        d.child(div().flex_none().child("›"))
                    })
                    .on_mouse_move(move |_, window, _| {
                        let changed = hover_host
                            .try_borrow()
                            .is_ok_and(|h| h.menu_hover(depth, index));
                        if changed {
                            window.refresh();
                        }
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let outcome = click_host
                            .try_borrow()
                            .ok()
                            .and_then(|h| h.menu_click(depth, index));
                        if let Some(outcome) = outcome {
                            apply(&click_host, outcome, window);
                        }
                    })
                    .into_any_element()
            });
            div()
                .id(("linux-menu", depth))
                .role(Role::Menu)
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(overlay.level_width(depth)))
                .h(px(height))
                .p(px(PAD))
                .occlude()
                .overflow_y_scroll()
                .rounded(px(outer))
                .border_1()
                .border_color(rgb(c.hairline))
                .bg(rgb(c.floating))
                .shadow_lg()
                .text_size(px(t.typography.body))
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                .children(search)
                .children(rows)
        })
        .collect::<Vec<_>>();
    Some(backdrop.children(levels).into_any_element())
}

#[cfg(test)]
mod tests {
    use super::{Choice, MenuEntry, MenuState, Outcome, Overlay, WIDTH, main_menu, menu};

    fn menu() -> Overlay {
        Overlay::at(
            vec![
                MenuEntry::header("Layer"),
                MenuEntry::item("Rename", "rename"),
                MenuEntry::separator(),
                MenuEntry {
                    enabled: false,
                    ..MenuEntry::item("Paste", "paste")
                },
                MenuEntry::submenu(
                    "Blend",
                    vec![
                        MenuEntry::item("Normal", "blend:normal"),
                        MenuEntry::item("Add", "blend:add"),
                    ],
                ),
                MenuEntry::item("Delete", "delete"),
            ],
            10.,
            20.,
            Some("menuClosed".into()),
        )
    }
    fn run(command: &str) -> Outcome {
        Outcome::Run {
            command: command.into(),
            stays: false,
        }
    }

    #[test]
    fn arrows_skip_headers_separators_and_disabled_rows() {
        let mut m = menu();
        m.key("down", None, false);
        assert_eq!(m.levels[0].active, Some(1));
        m.key("down", None, false);
        assert_eq!(m.levels[0].active, Some(4));
        m.key("down", None, false);
        m.key("down", None, false);
        assert_eq!(m.levels[0].active, Some(1), "wraps");
        m.key("up", None, false);
        assert_eq!(m.levels[0].active, Some(5));
        assert_eq!(m.key("enter", None, false), run("delete"));
    }

    #[test]
    fn submenus_open_with_right_and_close_with_left_or_escape() {
        let mut m = menu();
        m.key("b", Some("b"), false);
        assert_eq!(m.levels[0].active, Some(4), "type-ahead");
        m.key("right", None, false);
        assert_eq!(m.levels.len(), 2);
        assert_eq!(m.levels[1].active, Some(0));
        assert!(m.levels[1].x > m.levels[0].x && m.levels[1].y > m.levels[0].y);
        m.key("down", None, false);
        assert_eq!(m.key("enter", None, false), run("blend:add"));
        m.key("left", None, false);
        assert_eq!(m.levels.len(), 1);
        m.key("enter", None, false);
        assert_eq!(m.levels.len(), 2);
        assert_eq!(m.key("escape", None, false), Outcome::Changed);
        assert_eq!(m.key("escape", None, false), Outcome::Close);
    }

    #[test]
    fn the_pointer_opens_submenus_and_clicks_run_rows() {
        let mut m = menu();
        assert!(!m.hover(0, 0), "a header is not a row");
        assert!(m.hover(0, 4));
        assert_eq!(m.levels.len(), 2);
        assert_eq!(m.levels[1].active, None);
        assert_eq!(m.click(0, 4), Outcome::Changed, "a parent stays open");
        assert_eq!(m.click(1, 0), run("blend:normal"));
        assert!(m.hover(0, 1));
        assert_eq!(m.levels.len(), 1, "leaving the parent closes its submenu");
        assert_eq!(m.click(0, 3), Outcome::Changed, "disabled");
        assert_eq!(m.click(0, 1), run("rename"));
    }

    #[test]
    fn typing_filters_a_searchable_menu() {
        let choices = [
            Choice::new("Save", "save").within("File"),
            Choice::new("Save As…", "saveAs").within("File"),
            Choice::new("Undo", "undo").within("Edit"),
            Choice::new("Effect · Blur", "fx")
                .within("Effect")
                .on_search(),
        ];
        let mut m = Overlay::choices(&choices, None, Some("gone".into()), "Search");
        let labels = |m: &Overlay| -> Vec<String> {
            m.levels[0].items.iter().map(|e| e.label.clone()).collect()
        };
        assert_eq!(labels(&m), ["File", "Save", "Save As…", "Edit", "Undo"]);
        assert_eq!(m.levels[0].active, Some(1));
        for ch in ["s", "a", "v"] {
            m.key(ch, Some(ch), false);
        }
        assert_eq!(labels(&m), ["Save", "Save As…"]);
        m.key("down", None, false);
        assert_eq!(m.key("enter", None, false), run("saveAs"));
        for _ in 0..3 {
            m.key("backspace", None, false);
        }
        m.key("b", Some("b"), false);
        assert_eq!(labels(&m), ["Effect · Blur"], "search-only rows appear");
        // A chord is not typing.
        m.key("z", Some("z"), true);
        assert_eq!(m.query.as_deref(), Some("b"));
    }

    #[test]
    fn menus_stay_inside_the_window() {
        let mut m = menu();
        m.levels[0].x = 700.;
        m.levels[0].y = 590.;
        m.hover(0, 4);
        let frames = m.frames(800., 600.);
        assert!(frames[0].0 + WIDTH <= 800. && frames[0].1 + frames[0].2 <= 600.);
        assert!(frames[1].0 < frames[0].0, "the submenu flips left");
        assert!(frames[1].1 + frames[1].2 <= 600.);
    }

    #[test]
    fn the_main_menu_carries_every_runnable_row() {
        let menus = main_menu(None);
        let titles: Vec<_> = menus.iter().map(|m| m.label.as_str()).collect();
        for title in ["File", "Edit", "View", "Window", "Help"] {
            assert!(titles.contains(&title), "{title} in {titles:?}");
        }
        fn commands(entries: &[MenuEntry], out: &mut Vec<String>) {
            for e in entries {
                if !e.command.is_empty() {
                    out.push(menu::split_palette_command(&e.command).0.to_owned());
                }
                commands(&e.children, out);
            }
        }
        let mut all = vec![];
        commands(&menus, &mut all);
        for command in [
            "save",
            "contextUndo",
            menu::QUIT_ACTION,
            "closeTab",
            "settings",
            "performZoom:",
        ] {
            assert!(all.iter().any(|c| c == command), "{command}");
        }
        let save = menus
            .iter()
            .flat_map(|m| &m.children)
            .find(|e| e.command == "save")
            .unwrap();
        assert_eq!(save.shortcut.as_deref(), Some("Ctrl+S"));
        assert!(!all.iter().any(|c| c == "hide:" || c == "services"));
        // State dims and checks rows.
        let state = MenuState {
            disabled: ["save".to_owned()].into(),
            ..Default::default()
        };
        let menus = main_menu(Some(&state));
        let save = menus
            .iter()
            .flat_map(|m| &m.children)
            .find(|e| e.command == "save")
            .unwrap();
        assert!(!save.enabled);
    }

    #[test]
    fn json_rows_are_numbered_in_preorder_like_appkit_tags() {
        use serde_json::json;
        let rows = [
            json!({"header": true, "label": "Clip"}),
            json!({"label": "Split", "id": "split"}),
            json!(null),
            json!({"label": "Speed", "children": [
                {"label": "Half", "checked": true},
                {"separator": true},
                {"label": "Double", "disabled": true},
            ]}),
            json!({"label": "Delete", "enabled": false}),
            json!("Plain"),
        ];
        let m = super::json_menu(&rows);
        assert!(m[0].header && !m[0].enabled);
        assert_eq!((m[1].label.as_str(), m[1].command.as_str()), ("Split", "1"));
        assert_eq!(m[2], MenuEntry::separator());
        let speed = &m[3];
        assert!(speed.enabled && speed.command.is_empty());
        assert_eq!(speed.children[0].command, "4");
        assert!(speed.children[0].checked);
        assert_eq!(speed.children[1], MenuEntry::separator());
        assert_eq!(speed.children[2].command, "6");
        assert!(!speed.children[2].enabled);
        assert_eq!(m[4].command, "7");
        assert!(!m[4].enabled);
        assert_eq!((m[5].label.as_str(), m[5].command.as_str()), ("Plain", "8"));
    }
}
