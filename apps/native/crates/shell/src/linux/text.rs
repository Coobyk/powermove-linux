//! Pure-GPUI Linux text field fallback: state-compatible editing surface without an OS text slot.
use gpui::{prelude::*, *};
use std::rc::Rc;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    Primary,
    Multiline,
    DenseText,
    DenseNumber,
    Form,
    FormNumber,
    Canvas,
    Composer,
}
#[derive(Clone, Debug, PartialEq)]
pub enum TextEvent {
    Changed(String),
    Committed(String),
    Cancelled,
    Selection { start: usize, end: usize },
    Key(&'static str),
    Blurred,
    Submitted(String),
}
pub struct TextField {
    build: Option<crate::native_control::BuildSnapshot>,
    kind: TextKind,
    value: String,
    placeholder: SharedString,
    unit: Option<SharedString>,
    tokens: pm_design::Tokens,
    submitted: Option<String>,
    composer_epoch: Option<u64>,
    host_value: u64,
    fill: bool,
    bare: bool,
    inline_name: bool,
    code: Option<String>,
    ink: Option<u32>,
    editing: bool,
    focus: FocusHandle,
    paste: Option<Rc<dyn Fn() -> bool>>,
    escape_cancels: bool,
    stepper: bool,
    /// Byte offset of the caret in `value` while editing.
    cursor: usize,
    /// Select-all is pending: the next edit replaces the whole value.
    all: bool,
    focus_pending: bool,
    focus_out: Option<Subscription>,
    secure: bool,
    /// A disabled field shows its value but takes no focus, keys or clicks.
    enabled: bool,
    /// The accessible name (the row's label); the placeholder when unset.
    label: std::cell::RefCell<Option<SharedString>>,
    /// The colour the field is ringed in while its value is not valid.
    invalid: Option<u32>,
    /// One character underlined in a colour: where a parser stopped, as a
    /// UTF-16 offset into the value.
    mark: Option<(usize, u32)>,
    /// A multi-line field is at least this many lines tall (0: one field).
    min_lines: usize,
}
impl EventEmitter<TextEvent> for TextField {}
pub fn available(_window: &Window) -> bool {
    true
}
impl TextField {
    pub fn new(
        kind: TextKind,
        label: &str,
        value: &str,
        tokens: pm_design::Tokens,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            build: None,
            kind,
            value: value.into(),
            placeholder: label.into(),
            unit: None,
            tokens,
            submitted: None,
            composer_epoch: None,
            host_value: 0,
            fill: false,
            bare: false,
            inline_name: false,
            code: None,
            ink: None,
            editing: false,
            focus: cx.focus_handle(),
            paste: None,
            escape_cancels: false,
            stepper: false,
            cursor: value.len(),
            all: false,
            focus_pending: false,
            focus_out: None,
            secure: false,
            enabled: true,
            label: Default::default(),
            invalid: None,
            mark: None,
            min_lines: 0,
        }
    }
    pub fn code_editor(&mut self, family: &str) {
        self.code = Some(family.into())
    }
    pub fn set_code(&mut self, family: &str) {
        self.code_editor(family)
    }
    pub fn set_ink(&mut self, ink: Option<u32>) {
        self.ink = ink
    }
    pub fn set_fill(&mut self, fill: bool) {
        self.fill = fill
    }
    pub fn set_escape_cancels(&mut self, cancels: bool) {
        self.escape_cancels = cancels
    }
    pub fn set_bare(&mut self, bare: bool) {
        self.bare = bare
    }
    pub fn set_inline_name(&mut self, inline: bool) {
        self.inline_name = inline
    }
    pub fn set_unit(&mut self, unit: Option<SharedString>) {
        self.unit = unit
    }
    pub fn set_stepper(&mut self, on: bool) {
        self.stepper = on
    }
    pub fn snapshot_pending(&self) -> bool {
        false
    }
    pub fn set_build_snapshot(
        &mut self,
        build: Option<crate::native_control::BuildSnapshot>,
    ) -> bool {
        if self.build == build {
            return false;
        }
        self.build = build;
        true
    }
    pub fn set_paste_handler(&mut self, handler: Rc<dyn Fn() -> bool>) {
        self.paste = Some(handler)
    }
    pub fn set_placeholder(&mut self, text: &str) {
        self.placeholder = text.into()
    }
    pub fn keep(&self, _window: &Window) {}
    pub fn accessibility_item(&self) -> Option<()> {
        None
    }
    pub fn set_label(&self, label: &str) {
        *self.label.borrow_mut() = (!label.is_empty()).then(|| label.to_owned().into());
    }
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
    /// Disabling ends an edit in progress, keeping what was typed so far.
    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        if !enabled {
            self.blur(cx);
        }
        cx.notify()
    }
    pub fn set_invalid(&mut self, rgb: Option<u32>, cx: &mut Context<Self>) {
        if self.invalid != rgb {
            self.invalid = rgb;
            cx.notify()
        }
    }
    pub fn set_mark(&mut self, mark: Option<(usize, u32)>, cx: &mut Context<Self>) {
        if self.mark != mark {
            self.mark = mark;
            cx.notify()
        }
    }
    pub fn set_min_lines(&mut self, lines: usize) {
        self.min_lines = lines
    }
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }
    pub fn set_host_navigation(&self, _enabled: bool) {}
    pub fn value(&self) -> &str {
        &self.value
    }
    pub fn is_editing(&self) -> bool {
        self.editing
    }
    pub fn editing_text(&self) -> String {
        self.value.clone()
    }
    pub fn replace_text(&mut self, value: &str, cx: &mut Context<Self>) {
        self.value = value.into();
        self.cursor = self.value.len();
        cx.emit(TextEvent::Changed(value.into()));
        cx.notify()
    }
    pub fn has_keyboard(&self) -> bool {
        self.editing
    }
    pub fn begin_editing(&mut self, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        if !self.editing {
            self.cursor = self.value.len();
        }
        self.editing = true;
        self.focus_pending = true;
        cx.notify()
    }
    pub fn blur(&mut self, cx: &mut Context<Self>) {
        if self.editing {
            self.editing = false;
            self.all = false;
            cx.emit(TextEvent::Committed(self.value.clone()));
            cx.notify()
        }
    }
    pub fn begin_editing_selecting_all(&mut self, cx: &mut Context<Self>) {
        self.begin_editing(cx);
        self.all = !self.value.is_empty();
    }
    pub fn begin_editing_selecting_to(&mut self, _end: usize, cx: &mut Context<Self>) {
        self.begin_editing(cx)
    }
    pub fn set_tokens(&mut self, tokens: pm_design::Tokens) {
        self.tokens = tokens
    }
    pub fn set_value_from_host(&mut self, value: &str, revision: u64, cx: &mut Context<Self>) {
        if revision >= self.host_value {
            self.host_value = revision;
            self.set_value(value, cx)
        }
    }
    pub fn composer_height_capped(&self, _window: &mut Window, max_lines: f32) -> f32 {
        self.composer_lines().min(max_lines as usize) as f32 * self.tokens.typography.body * 1.3
            + 14.
    }
    pub fn composer_height(&self, window: &mut Window) -> f32 {
        self.composer_height_capped(window, 6.)
    }
    fn composer_lines(&self) -> usize {
        self.value.lines().count().max(1)
    }
    pub fn composer_submission(&mut self) -> Option<String> {
        self.submitted.take()
    }
    pub fn composer_epoch(&self) -> Option<u64> {
        self.composer_epoch
    }
    pub fn set_composer_value(
        &mut self,
        value: &str,
        epoch: u64,
        sending: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.composer_epoch = Some(epoch);
        if let Some(text) = sending {
            self.submitted = Some(text.to_owned());
        }
        self.set_value(value, cx)
    }
    pub fn set_value(&mut self, value: &str, cx: &mut Context<Self>) {
        if value.is_empty() && self.submitted.take().is_some() {
            self.value.clear()
        } else {
            self.value = value.into()
        }
        self.cursor = self.cursor.min(self.value.len());
        while !self.value.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
        cx.notify()
    }
    /// Shows bullets instead of the value (a password or key field).
    pub fn set_secure(&mut self, secure: bool) {
        self.secure = secure
    }
    fn multiline(&self) -> bool {
        matches!(self.kind, TextKind::Multiline | TextKind::Composer | TextKind::Canvas)
    }
    fn edited(&mut self, cx: &mut Context<Self>) {
        cx.emit(TextEvent::Changed(self.value.clone()));
        cx.notify()
    }
    /// Types a key the host received while this field was editing but did
    /// not hold the window's focus yet (a sheet's first keys).
    pub fn type_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.key_down(event, window, cx)
    }
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing || !self.enabled {
            return;
        }
        let k = &event.keystroke;
        let m = k.modifiers;
        let command = m.control || m.platform;
        if self.multiline()
            && !command
            && !m.shift
            && let Some(at) = vertical(&self.value, self.cursor, k.key.as_str())
        {
            self.all = false;
            self.cursor = at;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let enter_inserts = match self.kind {
            TextKind::Multiline | TextKind::Canvas => true,
            TextKind::Composer => m.shift,
            _ => false,
        };
        let outcome = edit(&mut self.value, &mut self.cursor, &mut self.all, k.key.as_str(), command, m.shift, k.key_char.as_deref(), enter_inserts);
        match outcome {
            Edit::Changed => self.edited(cx),
            Edit::Moved => cx.notify(),
            Edit::Copy | Edit::Cut => {
                cx.write_to_clipboard(ClipboardItem::new_string(self.value.clone()));
                if outcome == Edit::Cut {
                    self.value.clear();
                    self.cursor = 0;
                    self.all = false;
                    self.edited(cx);
                }
            }
            Edit::Paste => {
                if self.paste.as_ref().is_some_and(|paste| paste()) {
                } else if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    let text = if self.multiline() { text } else { text.replace(['\n', '\r'], " ") };
                    insert(&mut self.value, &mut self.cursor, &mut self.all, &text);
                    self.edited(cx);
                }
            }
            Edit::Submit => {
                if self.kind == TextKind::Composer {
                    self.submitted = Some(self.value.clone());
                }
                let value = self.value.clone();
                self.editing = false;
                self.all = false;
                cx.emit(TextEvent::Committed(value.clone()));
                cx.emit(TextEvent::Submitted(value));
                window.blur(cx);
                cx.notify();
            }
            Edit::Escape => {
                if self.escape_cancels {
                    self.editing = false;
                    self.all = false;
                    cx.emit(TextEvent::Cancelled);
                    window.blur(cx);
                    cx.notify();
                } else {
                    cx.emit(TextEvent::Key("escape"));
                }
            }
            Edit::Key(key) => cx.emit(TextEvent::Key(key)),
            Edit::Ignored => return,
        }
        cx.stop_propagation();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    Changed,
    Moved,
    Copy,
    Cut,
    Paste,
    Submit,
    Escape,
    Key(&'static str),
    Ignored,
}

fn insert(value: &mut String, cursor: &mut usize, all: &mut bool, text: &str) {
    if std::mem::take(all) {
        value.clear();
        *cursor = 0;
    }
    value.insert_str(*cursor, text);
    *cursor += text.len();
}

fn previous(value: &str, cursor: usize) -> usize {
    value[..cursor].char_indices().next_back().map_or(0, |(i, _)| i)
}

fn next(value: &str, cursor: usize) -> usize {
    value[cursor..].chars().next().map_or(cursor, |c| cursor + c.len_utf8())
}

/// Where Up or Down puts a caret at byte `cursor`: the same column (in
/// characters) of the neighbouring line, or `None` at the first or last line
/// (the key is then the host's).
fn vertical(value: &str, cursor: usize, key: &str) -> Option<usize> {
    let start = value[..cursor].rfind('\n').map_or(0, |i| i + 1);
    let column = value[start..cursor].chars().count();
    let line = match key {
        "up" if start > 0 => value[..start - 1].rfind('\n').map_or(0, |i| i + 1),
        "down" => cursor + value[cursor..].find('\n')? + 1,
        _ => return None,
    };
    let text = value[line..].split('\n').next().unwrap_or("");
    Some(line + text.char_indices().nth(column).map_or(text.len(), |(i, _)| i))
}

/// A run of one drawn line: its text, whether the caret sits before it, and
/// the underline colour of a marked character.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    text: String,
    caret: bool,
    mark: Option<u32>,
}

/// Splits `value` into drawn lines of runs, cut at the caret (a byte offset)
/// and around the marked character (a UTF-16 offset). A mark at or past the
/// end underlines the last character, as a parser that ran out of input
/// reports it.
fn runs(value: &str, caret: Option<usize>, mark: Option<(usize, u32)>) -> Vec<Vec<Run>> {
    let mark = mark.filter(|_| !value.is_empty()).map(|(offset, rgb)| {
        let mut units = 0;
        let at = value
            .char_indices()
            .find(|(_, c)| {
                units += c.len_utf16();
                units > offset
            })
            .or_else(|| value.char_indices().next_back())
            .map_or(0, |(i, _)| i);
        (at, next(value, at), rgb)
    });
    let mut lines = Vec::new();
    let mut start = 0;
    for line in value.split('\n') {
        let end = start + line.len();
        let mut cuts = vec![start, end];
        cuts.extend(caret.filter(|c| (start..=end).contains(c)));
        if let Some((a, b, _)) = mark {
            cuts.extend([a, b].into_iter().filter(|c| (start..=end).contains(c)));
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut out: Vec<Run> = cuts
            .windows(2)
            .map(|w| Run {
                text: value[w[0]..w[1]].to_owned(),
                caret: caret == Some(w[0]),
                mark: mark.filter(|(a, b, _)| *a <= w[0] && w[1] <= *b).map(|m| m.2),
            })
            .collect();
        if out.is_empty() || caret == Some(end) && end > start {
            out.push(Run { text: String::new(), caret: caret == Some(end), mark: None });
        }
        lines.push(out);
        start = end + 1;
    }
    lines
}

/// Applies one key press to a single caret editor (no IME, no selection
/// ranges beyond select-all), which is all the Linux fallback field offers.
#[allow(clippy::too_many_arguments)]
fn edit(
    value: &mut String,
    cursor: &mut usize,
    all: &mut bool,
    key: &str,
    command: bool,
    shift: bool,
    key_char: Option<&str>,
    enter_inserts: bool,
) -> Edit {
    match (key, command) {
        ("a", true) => {
            *all = !value.is_empty();
            *cursor = value.len();
            Edit::Moved
        }
        ("c", true) => Edit::Copy,
        ("x", true) => Edit::Cut,
        ("v", true) => Edit::Paste,
        ("backspace" | "delete", _) if *all => {
            *all = false;
            value.clear();
            *cursor = 0;
            Edit::Changed
        }
        ("backspace", _) if *cursor > 0 => {
            let start = if command { 0 } else { previous(value, *cursor) };
            value.replace_range(start..*cursor, "");
            *cursor = start;
            Edit::Changed
        }
        ("delete", _) if *cursor < value.len() => {
            let end = next(value, *cursor);
            value.replace_range(*cursor..end, "");
            Edit::Changed
        }
        ("backspace" | "delete", _) => Edit::Moved,
        ("left", _) => {
            *all = false;
            *cursor = if command { 0 } else { previous(value, *cursor) };
            Edit::Moved
        }
        ("right", _) => {
            *all = false;
            *cursor = if command { value.len() } else { next(value, *cursor) };
            Edit::Moved
        }
        ("home", _) => {
            *all = false;
            *cursor = 0;
            Edit::Moved
        }
        ("end", _) => {
            *all = false;
            *cursor = value.len();
            Edit::Moved
        }
        ("enter", false) if enter_inserts => {
            insert(value, cursor, all, "\n");
            Edit::Changed
        }
        ("enter", _) => Edit::Submit,
        ("escape", _) => Edit::Escape,
        ("tab", _) => Edit::Key(if shift { "backtab" } else { "tab" }),
        ("up", _) => Edit::Key(if shift { "shiftUp" } else { "up" }),
        ("down", _) => Edit::Key(if shift { "shiftDown" } else { "down" }),
        (_, false) => match key_char.filter(|c| !c.is_empty() && !c.chars().any(char::is_control)) {
            Some(text) => {
                insert(value, cursor, all, text);
                Edit::Changed
            }
            None => Edit::Ignored,
        },
        _ => Edit::Ignored,
    }
}
impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_out.is_none() {
            self.focus_out = Some(cx.on_focus_out(&self.focus, window, |this, _, _, cx| this.blur(cx)));
        }
        if std::mem::take(&mut self.focus_pending) && self.editing {
            window.focus(&self.focus, cx);
        }
        let t = &self.tokens;
        let caret = || {
            div()
                .w(px(1.))
                .h(px(t.typography.body * 1.2))
                .bg(rgb(t.colors.accent))
        };
        let mask = |text: &str| -> SharedString {
            if self.secure {
                "•".repeat(text.chars().count()).into()
            } else {
                text.to_owned().into()
            }
        };
        let line_height = t.typography.body * 1.3;
        let text = if self.value.is_empty() {
            div()
                .flex()
                .items_center()
                .children(self.editing.then(caret))
                .child(self.placeholder.clone())
        } else {
            let lines = runs(&self.value, self.editing.then_some(self.cursor), self.mark);
            div()
                .flex()
                .flex_col()
                .when(self.all, |d| d.bg(crate::kit::ink(t.colors.accent, 0.3)))
                .children(lines.into_iter().map(|line| {
                    div()
                        .flex()
                        .items_center()
                        .min_h(px(line_height))
                        .children(line.into_iter().map(|run| {
                            div()
                                .flex()
                                .items_center()
                                .children(run.caret.then(caret))
                                .when_some(run.mark, |d, ink| {
                                    d.border_b_2().border_color(rgb(ink))
                                })
                                .when(!run.text.is_empty(), |d| d.child(mask(&run.text)))
                        }))
                }))
        };
        let label = self
            .label
            .borrow()
            .clone()
            .unwrap_or_else(|| self.placeholder.clone());
        let mut d = div()
            .id("linux-text")
            .track_focus(&self.focus)
            .role(if self.secure {
                Role::PasswordInput
            } else if self.multiline() {
                Role::MultilineTextInput
            } else {
                Role::TextInput
            })
            .aria_label(label)
            .aria_disabled(!self.enabled)
            .when(!self.secure, |d| d.aria_value(self.value.clone()))
            .when(self.value.is_empty(), |d| d.aria_placeholder(self.placeholder.clone()))
            .w_full()
            .flex()
            .items_center()
            .px(px(if self.bare { 0. } else { t.metrics.gap }))
            .text_color(rgb(if self.value.is_empty() || !self.enabled {
                t.colors.muted
            } else {
                self.ink.unwrap_or(t.colors.text)
            }))
            .text_size(px(t.typography.body))
            .font_family(self.code.clone().unwrap_or_else(|| pm_design::TEXT_FONT.to_owned()))
            .when(!self.enabled, |d| d.opacity(0.6))
            .child(text);
        if self.fill {
            d = d.h_full()
        } else if self.min_lines > 0 {
            let lines = self.value.split('\n').count().max(self.min_lines);
            d = d.items_start().py(px(t.metrics.gap / 2.)).h(px(lines as f32 * line_height + t.metrics.gap))
        } else {
            d = d.h(px(if self.kind == TextKind::Composer {
                self.composer_lines() as f32 * t.typography.body * 1.3 + 14.
            } else {
                t.metrics.field
            }))
        }
        if !self.bare {
            d = d
                .rounded(px(t.metrics.control_radius))
                .bg(crate::kit::ink(t.colors.text, t.translucency.hover))
                .when_some(self.invalid, |d, ink| d.border_1().border_color(rgb(ink)))
                .when(self.invalid.is_none() && self.editing, |d| {
                    d.border_1().border_color(rgb(t.colors.focus))
                })
        }
        if let Some(unit) = self.unit.clone() {
            d = d.child(div().text_color(rgb(t.colors.muted)).child(unit))
        }
        d.on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                if this.enabled {
                    this.begin_editing(cx);
                    window.focus(&this.focus, cx);
                }
            }),
        )
        .on_key_down(cx.listener(Self::key_down))
    }
}

#[cfg(test)]
mod tests {
    use super::{Edit, Run, edit, runs, vertical};

    #[test]
    fn up_and_down_keep_the_column_and_leave_the_edges_to_the_host() {
        let text = "alpha\nbe\ngamma";
        assert_eq!(vertical(text, 4, "down"), Some(8));
        assert_eq!(vertical(text, 8, "down"), Some(11));
        assert_eq!(vertical(text, 12, "up"), Some(8));
        assert_eq!(vertical(text, 7, "up"), Some(1));
        assert_eq!(vertical(text, 2, "up"), None);
        assert_eq!(vertical(text, 12, "down"), None);
        assert_eq!(vertical(text, 3, "left"), None);
    }

    #[test]
    fn runs_cut_lines_at_the_caret_and_underline_the_marked_character() {
        let run = |text: &str, caret, mark| Run { text: text.into(), caret, mark };
        assert_eq!(runs("ab", None, None), vec![vec![run("ab", false, None)]]);
        assert_eq!(
            runs("ab\ncd", Some(4), None),
            vec![vec![run("ab", false, None)], vec![run("c", false, None), run("d", true, None)]]
        );
        assert_eq!(
            runs("ab", Some(2), None),
            vec![vec![run("ab", false, None), run("", true, None)]]
        );
        // The mark is a UTF-16 offset: the emoji is two units, one character.
        assert_eq!(
            runs("😀+x", None, Some((2, 7))),
            vec![vec![run("😀", false, None), run("+", false, Some(7)), run("x", false, None)]]
        );
        // Past the end: the last character carries it.
        assert_eq!(
            runs("1+", None, Some((9, 7))),
            vec![vec![run("1", false, None), run("+", false, Some(7))]]
        );
        assert_eq!(runs("a\n", Some(2), None)[1], vec![run("", true, None)]);
    }

    fn type_keys(value: &str, keys: &[(&str, bool, Option<&str>)]) -> (String, usize) {
        let (mut value, mut all) = (value.to_owned(), false);
        let mut cursor = value.len();
        for (key, command, char) in keys {
            edit(&mut value, &mut cursor, &mut all, key, *command, false, *char, false);
        }
        (value, cursor)
    }

    #[test]
    fn typing_moves_the_caret_and_edits_at_it() {
        let (value, cursor) = type_keys(
            "1920",
            &[("left", false, None), ("left", false, None), ("backspace", false, None), ("5", false, Some("5"))],
        );
        assert_eq!((value.as_str(), cursor), ("1520", 2));
        let (value, _) = type_keys("héllo", &[("home", false, None), ("delete", false, None), ("right", false, None), ("delete", false, None)]);
        assert_eq!(value, "élo");
    }

    #[test]
    fn select_all_replaces_and_return_submits() {
        let (value, cursor) = type_keys("Untitled", &[("a", true, None), ("T", false, Some("T"))]);
        assert_eq!((value.as_str(), cursor), ("T", 1));
        let (mut value, mut cursor, mut all) = (String::from("x"), 1, false);
        assert_eq!(edit(&mut value, &mut cursor, &mut all, "enter", false, false, None, false), Edit::Submit);
        assert_eq!(edit(&mut value, &mut cursor, &mut all, "f1", false, false, None, false), Edit::Ignored);
        assert_eq!(edit(&mut value, &mut cursor, &mut all, "tab", false, true, None, false), Edit::Key("backtab"));
    }
}
