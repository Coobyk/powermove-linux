//! Linux sheet presenter. `OpenSheet::present` has no `App`, so requests go
//! through a main-thread channel that `install` drains into GPUI dialog
//! windows. Each window edits the sheet's shared values in place and sends
//! the same control ids an AppKit sheet's target sends.
use crate::surfaces::sheet_layout::{
    SheetLayout,
    native::{Row, Sheet},
};
use gpui::accesskit::{Live, Role, Toggled};
use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, SharedString,
    Subscription, TitlebarOptions, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions,
    div, point, px, rgb, size,
};
use pm_design::Tokens;
use pm_shell::text::{TextEvent, TextField, TextKind};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
};

enum Msg {
    Present {
        key: u64,
        sheet: Sheet,
        first: Option<String>,
        tx: async_channel::Sender<String>,
    },
    Refresh,
    Close(u64),
}

thread_local! {
    static CHANNEL: (async_channel::Sender<Msg>, async_channel::Receiver<Msg>) = async_channel::unbounded();
    static WINDOWS: RefCell<BTreeMap<u64, WindowHandle<SheetView>>> = RefCell::default();
    static NEXT: Cell<u64> = const { Cell::new(1) };
    static REFRESH_QUEUED: Cell<bool> = const { Cell::new(false) };
}

fn send(msg: Msg) {
    CHANNEL.with(|(tx, _)| {
        let _ = tx.try_send(msg);
    });
}

pub(super) fn present(sheet: Sheet, first: Option<&str>, tx: async_channel::Sender<String>) -> u64 {
    let key = NEXT.with(|next| next.replace(next.get() + 1));
    send(Msg::Present {
        key,
        sheet,
        first: first.map(str::to_owned),
        tx,
    });
    key
}

pub(super) fn close(key: u64) {
    send(Msg::Close(key));
}

/// Re-reads every open sheet's shared values (a controller wrote one).
pub fn refresh() {
    if !REFRESH_QUEUED.with(|queued| queued.replace(true)) {
        send(Msg::Refresh);
    }
}

/// Starts presenting sheets; requests made earlier are presented now.
pub fn install(cx: &mut App) {
    let rx = CHANNEL.with(|(_, rx)| rx.clone());
    cx.spawn(async move |cx| {
        while let Ok(msg) = rx.recv().await {
            cx.update(|cx| handle(msg, cx));
        }
    })
    .detach();
}

fn handle(msg: Msg, cx: &mut App) {
    match msg {
        Msg::Present {
            key,
            sheet,
            first,
            tx,
        } => open(key, sheet, first, tx, cx),
        Msg::Refresh => {
            REFRESH_QUEUED.with(|queued| queued.set(false));
            let handles: Vec<_> = WINDOWS.with(|w| w.borrow().values().copied().collect());
            for handle in handles {
                let _ = handle.update(cx, |view, _, cx| view.sync(cx));
            }
        }
        Msg::Close(key) => {
            if let Some(handle) = WINDOWS.with(|w| w.borrow_mut().remove(&key)) {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        }
    }
}

/// The window height that shows every row of `sheet` without scrolling.
pub(crate) fn sheet_height(sheet: &Sheet, t: &Tokens, layout: &SheetLayout) -> f32 {
    let body = f64::from(t.typography.body);
    let rows: f64 = sheet
        .rows
        .iter()
        .filter(|row| !row.id().is_some_and(|id| sheet.hidden(id)))
        .map(|row| match row {
            Row::Line { size, .. } => size * 1.5,
            Row::Text { lines, .. } if *lines > 1 => *lines as f64 * body * 1.3 + layout.gap,
            _ => layout.row.max(layout.field) + layout.gap,
        })
        .sum();
    let title = f64::from(t.typography.title) * 1.6;
    let footer = layout.field + 2. * layout.gap;
    (2. * layout.inset + title + rows + footer + layout.gap) as f32
}

fn open(key: u64, sheet: Sheet, first: Option<String>, tx: async_channel::Sender<String>, cx: &mut App) {
    let tokens = sheet.tokens.clone().unwrap_or_else(pm_shell::tokens);
    let layout = SheetLayout::resolve(&tokens, sheet.wide);
    let (width, height) = (layout.width as f32, sheet_height(&sheet, &tokens, &layout));
    let parent = cx.active_window();
    let owner = parent.and_then(|h| h.update(cx, |_, window, _| window.bounds()).ok());
    let origin = owner.map_or(point(px(120.), px(120.)), |b| {
        point(
            b.origin.x + (b.size.width - px(width)) / 2.,
            b.origin.y + px(tokens.metrics.toolbar),
        )
    });
    let mut options = WindowOptions::new()
        .kind(WindowKind::Dialog)
        .window_bounds(Some(WindowBounds::Windowed(Bounds::new(
            origin,
            size(px(width), px(height)),
        ))));
    options.parent = parent;
    options.is_minimizable = false;
    options.titlebar = Some(TitlebarOptions {
        title: Some(sheet.title.clone().into()),
        ..Default::default()
    });
    let cancel = tx.clone();
    let opened = cx.open_window(options, move |window, cx| {
        cx.new(|cx| SheetView::new(sheet, first, tx, tokens, layout, window, cx))
    });
    match opened {
        Ok(handle) => WINDOWS.with(|w| {
            w.borrow_mut().insert(key, handle);
        }),
        Err(error) => {
            eprintln!("sheet: could not open a window: {error:#}");
            let _ = cancel.try_send("cancel".into());
        }
    }
}

struct SheetView {
    sheet: Sheet,
    tx: async_channel::Sender<String>,
    tokens: Tokens,
    layout: SheetLayout,
    fields: BTreeMap<String, Entity<TextField>>,
    order: Vec<String>,
    open_popup: Option<String>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl SheetView {
    fn new(
        sheet: Sheet,
        first: Option<String>,
        tx: async_channel::Sender<String>,
        tokens: Tokens,
        layout: SheetLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut fields = BTreeMap::new();
        let mut order = Vec::new();
        let mut subscriptions = Vec::new();
        let values = sheet.values.lock().unwrap().clone();
        let mut add = |id: &str, label: &str, placeholder: &str, kind: TextKind, unit: &str, secure: bool, cx: &mut Context<Self>| {
            let value = values.get(id).cloned().unwrap_or_default();
            let t = tokens.clone();
            let field = cx.new(|cx| {
                let mut field = TextField::new(kind, placeholder, &value, t, window, cx);
                field.set_secure(secure);
                field.set_label(label);
                if !unit.is_empty() {
                    field.set_unit(Some(unit.to_owned().into()));
                }
                field
            });
            let id = id.to_owned();
            subscriptions.push(cx.subscribe(&field, {
                let id = id.clone();
                move |this: &mut Self, _, event: &TextEvent, cx| this.field_event(&id, event, cx)
            }));
            order.push(id.clone());
            fields.insert(id, field);
        };
        for row in &sheet.rows {
            match row {
                Row::Text { id, label, secure, lines, unit, .. } => {
                    let kind = if *lines > 1 {
                        TextKind::Multiline
                    } else if unit.is_empty() {
                        TextKind::Form
                    } else {
                        TextKind::FormNumber
                    };
                    add(id, label, label, kind, unit, *secure, cx)
                }
                Row::Pair { ids, unit, .. } => {
                    for (id, sub) in ids {
                        add(id, sub, sub, TextKind::FormNumber, unit, false, cx)
                    }
                }
                Row::Swatch { id, label } => add(id, label, "#RRGGBB", TextKind::Form, "", false, cx),
                _ => {}
            }
        }
        let tx_close = tx.clone();
        window.on_window_should_close(cx, move |_, _| {
            let _ = tx_close.try_send("cancel".into());
            true
        });
        let focus = cx.focus_handle();
        match first.and_then(|id| fields.get(&id).cloned()) {
            Some(field) => field.update(cx, |f, cx| f.begin_editing_selecting_all(cx)),
            None => window.focus(&focus, cx),
        }
        Self {
            sheet,
            tx,
            tokens,
            layout,
            fields,
            order,
            open_popup: None,
            focus,
            _subscriptions: subscriptions,
        }
    }

    fn send(&self, id: &str) {
        let _ = self.tx.try_send(id.to_owned());
    }

    fn set_value(&self, id: &str, value: &str) {
        self.sheet
            .values
            .lock()
            .unwrap()
            .insert(id.to_owned(), value.to_owned());
    }

    fn default_button(&self) -> Option<String> {
        self.sheet
            .button_specs
            .iter()
            .find(|b| b.default && self.sheet.buttons.get(&b.id).is_some_and(|s| s.isEnabled()))
            .map(|b| b.id.clone())
    }

    fn field_event(&mut self, id: &str, event: &TextEvent, cx: &mut Context<Self>) {
        match event {
            TextEvent::Changed(value) => self.set_value(id, value),
            TextEvent::Committed(value) => {
                self.set_value(id, value);
                self.send(id);
            }
            TextEvent::Submitted(_) => {
                if let Some(default) = self.default_button() {
                    self.send(&default);
                }
            }
            TextEvent::Cancelled | TextEvent::Key("escape") => self.send("cancel"),
            TextEvent::Key(key @ ("tab" | "backtab")) => {
                let Some(at) = self.order.iter().position(|o| o == id) else {
                    return;
                };
                let len = self.order.len();
                let next = if *key == "tab" { (at + 1) % len } else { (at + len - 1) % len };
                if let Some(field) = self.fields.get(&self.order[next]).cloned() {
                    if let Some(current) = self.fields.get(id).cloned() {
                        current.update(cx, |f, cx| f.blur(cx));
                    }
                    field.update(cx, |f, cx| f.begin_editing_selecting_all(cx));
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Shows values a controller wrote (an aspect lock, a preset) in fields
    /// the person is not typing in.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let values = self.sheet.values.lock().unwrap().clone();
        for (id, field) in &self.fields {
            let Some(value) = values.get(id) else { continue };
            field.update(cx, |f, cx| {
                if !f.is_editing() && f.value() != value {
                    f.set_value(value, cx)
                }
            });
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" if self.open_popup.take().is_some() => cx.notify(),
            "escape" => self.send("cancel"),
            "enter" => {
                if let Some(default) = self.default_button() {
                    self.send(&default);
                }
            }
            _ => {}
        }
    }

    fn labelled(&self, label: &str, control: impl IntoElement) -> gpui::Div {
        let t = &self.tokens;
        div()
            .flex()
            .items_center()
            .gap(px(self.layout.gap as f32))
            .min_h(px(self.layout.row as f32))
            .child(
                div()
                    .flex_1()
                    .text_color(rgb(t.colors.text))
                    .child(SharedString::from(label.to_owned())),
            )
            .child(div().w(px(self.layout.value_column as f32)).child(control))
    }

    fn popup(&self, id: &str, label: &str, cx: &mut Context<Self>) -> gpui::Div {
        let t = &self.tokens;
        let Some(control) = self.sheet.controls.get(id).cloned() else {
            return div();
        };
        let items = control.items();
        let selected = control.selected();
        let enabled = control.enabled();
        let title = items.get(selected).cloned().unwrap_or_default();
        let open = self.open_popup.as_deref() == Some(id);
        let field = px(self.layout.field as f32);
        let mut column = div().flex().flex_col().child(
            div()
                .id(SharedString::from(format!("popup-{id}")))
                .role(Role::ComboBox)
                .aria_label(SharedString::from(if label.is_empty() { title.clone() } else { label.to_owned() }))
                .aria_value(SharedString::from(title.clone()))
                .aria_expanded(open)
                .aria_disabled(!enabled)
                .h(field)
                .px(px(t.metrics.gap))
                .flex()
                .items_center()
                .justify_between()
                .rounded(px(t.metrics.control_radius))
                .bg(pm_shell::kit::ink(t.colors.text, t.translucency.hover))
                .text_color(rgb(if enabled { t.colors.text } else { t.colors.muted }))
                .child(SharedString::from(title))
                .child("▾")
                .when(enabled, |d| {
                    let id = id.to_owned();
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.open_popup = (this.open_popup.as_deref() != Some(&id)).then(|| id.clone());
                        cx.notify();
                    }))
                }),
        );
        if open {
            let mut list = div()
                .id(SharedString::from(format!("popup-{id}-list")))
                .role(Role::ListBox)
                .aria_label(SharedString::from(label.to_owned()))
                .flex()
                .flex_col()
                .rounded(px(t.metrics.control_radius))
                .bg(rgb(t.colors.floating))
                .border_1()
                .border_color(rgb(t.colors.separator));
            for (index, item) in items.into_iter().enumerate() {
                if item.is_empty() {
                    list = list.child(div().h(px(1.)).bg(rgb(t.colors.separator)));
                    continue;
                }
                let id = id.to_owned();
                let control = control.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("popup-{id}-{index}")))
                        .role(Role::ListBoxOption)
                        .aria_label(SharedString::from(item.clone()))
                        .aria_selected(index == selected)
                        .h(field)
                        .px(px(t.metrics.gap))
                        .flex()
                        .items_center()
                        .when(index == selected, |d| d.bg(pm_shell::kit::ink(t.colors.accent, 0.25)))
                        .hover_style(|d| d.bg(pm_shell::kit::ink(t.colors.text, 0.1)))
                        .child(SharedString::from(item))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            control.select(index);
                            this.open_popup = None;
                            this.send(&id);
                            cx.notify();
                        })),
                );
            }
            column = column.child(list);
        }
        column
    }

    fn row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if row.id().is_some_and(|id| self.sheet.hidden(id)) {
            return None;
        }
        let t = &self.tokens;
        let field = |id: &str| self.fields.get(id).cloned();
        Some(match row {
            Row::Line { text, size, rgb: ink } => div()
                .id(("sheet-line", index))
                .role(Role::Label)
                .aria_label(SharedString::from(text.stringValue()))
                .text_size(px(*size as f32))
                .text_color(rgb(*ink))
                .child(SharedString::from(text.stringValue()))
                .into_any_element(),
            Row::Heading(text) => div()
                .id(("sheet-heading", index))
                .role(Role::Heading)
                .aria_label(SharedString::from(text.clone()))
                .pt(px(t.metrics.gap))
                .text_color(rgb(t.colors.secondary))
                .child(SharedString::from(text.clone()))
                .into_any_element(),
            Row::Text { id, label, lines, .. } if *lines > 1 => div()
                .flex()
                .flex_col()
                .gap(px(t.metrics.gap / 2.))
                .child(SharedString::from(label.clone()))
                .children(field(id))
                .into_any_element(),
            Row::Text { id, label, .. } => self.labelled(label, div().children(field(id))).into_any_element(),
            Row::Pair { label, ids, .. } => self
                .labelled(
                    label,
                    div()
                        .flex()
                        .gap(px(t.metrics.gap))
                        .child(div().flex_1().children(field(&ids[0].0)))
                        .child(div().flex_1().children(field(&ids[1].0))),
                )
                .into_any_element(),
            Row::Swatch { id, label } => {
                let colour = self
                    .sheet
                    .values
                    .lock()
                    .unwrap()
                    .get(id)
                    .and_then(|hex| crate::sheets::hex_colour(hex));
                self.labelled(
                    label,
                    div()
                        .flex()
                        .items_center()
                        .gap(px(t.metrics.gap))
                        .child(
                            div()
                                .size(px(self.layout.field as f32))
                                .rounded(px(t.metrics.control_radius))
                                .border_1()
                                .border_color(rgb(t.colors.separator))
                                .when_some(colour, |d, c| d.bg(rgb(c))),
                        )
                        .child(div().flex_1().children(field(id))),
                )
                .into_any_element()
            }
            Row::Toggle { id, label, enabled } => {
                let on = self.sheet.values.lock().unwrap().get(id).is_some_and(|v| v == "true");
                let id = id.clone();
                let enabled = *enabled;
                self.labelled(
                    label,
                    div()
                        .id(SharedString::from(format!("toggle-{id}")))
                        .role(Role::CheckBox)
                        .aria_label(SharedString::from(label.clone()))
                        .aria_toggled(if on { Toggled::True } else { Toggled::False })
                        .aria_disabled(!enabled)
                        .size(px(self.layout.field as f32 * 0.8))
                        .rounded(px(t.metrics.control_radius))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(if on { rgb(t.colors.accent).into() } else { pm_shell::kit::ink(t.colors.text, t.translucency.hover) })
                        .text_color(rgb(t.colors.selected_text))
                        .when(on, |d| d.child("✓"))
                        .when(enabled, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                this.set_value(&id, if on { "false" } else { "true" });
                                this.send(&id);
                                cx.notify();
                            }))
                        }),
                )
                .into_any_element()
            }
            Row::Popup { id, label } => {
                let popup = self.popup(id, label, cx);
                if label.is_empty() {
                    popup.into_any_element()
                } else {
                    self.labelled(label, popup).into_any_element()
                }
            }
        })
    }

    fn buttons(&self, cx: &mut Context<Self>) -> gpui::Div {
        let t = &self.tokens;
        let order = self.sheet.footer_order.lock().unwrap().clone();
        let mut specs: Vec<_> = self.sheet.button_specs.iter().filter(|b| !b.label.is_empty()).collect();
        if !order.is_empty() {
            specs.sort_by_key(|b| order.iter().position(|o| *o == b.id).unwrap_or(usize::MAX));
        }
        let mut footer = div().flex().justify_end().gap(px(t.metrics.gap));
        for spec in specs {
            let enabled = self.sheet.buttons.get(&spec.id).is_some_and(|b| b.isEnabled());
            let (fill, ink) = if spec.default {
                (rgb(t.colors.accent).into(), t.colors.selected_text)
            } else {
                (pm_shell::kit::ink(t.colors.text, t.translucency.hover), if spec.destructive { t.colors.danger } else { t.colors.text })
            };
            let id = spec.id.clone();
            footer = footer.child(
                div()
                    .id(SharedString::from(format!("button-{id}")))
                    .role(Role::Button)
                    .aria_label(SharedString::from(spec.label.clone()))
                    .aria_disabled(!enabled)
                    .h(px(self.layout.field as f32))
                    .px(px(t.metrics.gap * 2.))
                    .flex()
                    .items_center()
                    .rounded(px(t.metrics.control_radius))
                    .bg(fill)
                    .text_color(rgb(ink))
                    .when(!enabled, |d| d.opacity(0.45))
                    .child(SharedString::from(spec.label.clone()))
                    .when(enabled, |d| {
                        d.on_click(cx.listener(move |this, _, _, _| this.send(&id)))
                    }),
            );
        }
        footer
    }
}

impl Render for SheetView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.tokens.clone();
        let rows: Vec<_> = self.sheet.rows.clone().iter().enumerate().filter_map(|(index, row)| self.row(index, row, cx)).collect();
        let (message, message_ink) = self.sheet.footer_message();
        div()
            .id("sheet")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
            }))
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(t.metrics.gap))
            .p(px(self.layout.inset as f32))
            .bg(rgb(t.colors.window))
            .text_color(rgb(t.colors.text))
            .text_size(px(t.typography.body))
            .font_family(pm_design::TEXT_FONT)
            .child(
                div()
                    .id("sheet-title")
                    .role(Role::Heading)
                    .aria_label(SharedString::from(self.sheet.title.clone()))
                    .text_size(px(t.typography.title))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(SharedString::from(self.sheet.title.clone())),
            )
            .children(rows)
            .child(div().flex_1())
            .when(!message.is_empty(), |d| {
                d.child(
                    div()
                        .id("sheet-message")
                        .role(Role::Status)
                        .aria_live(Live::Polite)
                        .aria_label(SharedString::from(message.clone()))
                        .text_color(rgb(message_ink))
                        .child(SharedString::from(message)),
                )
            })
            .child(self.buttons(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::sheet_height;
    use crate::surfaces::sheet_layout::{SheetLayout, native::Sheet};

    #[test]
    fn sheet_rows_are_recorded_and_hidden_rows_take_no_height() {
        let tokens = pm_shell::tokens();
        let layout = SheetLayout::resolve(&tokens, false);
        let mut sheet = Sheet::new("New Project", &tokens, false, ());
        sheet.text("name", "Name", "Untitled", false, true);
        sheet.number("fps", "Frame Rate", "30", "fps", true);
        sheet.button("cancel", "Cancel", false, false, true);
        sheet.button("create", "Create", true, false, false);
        assert_eq!(sheet.rows.len(), 2);
        assert_eq!(sheet.values.lock().unwrap()["fps"], "30");
        assert!(!sheet.buttons["create"].isEnabled());
        let full = sheet_height(&sheet, &tokens, &layout);
        sheet.show_row("fps", false);
        assert!(sheet_height(&sheet, &tokens, &layout) < full);
    }
}
