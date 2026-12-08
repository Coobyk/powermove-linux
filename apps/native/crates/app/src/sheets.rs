//! Cross-platform sheet state. macOS presents real AppKit sheets; Linux keeps
//! the same id-addressed model so surface logic can move to GPUI unchanged.
#[cfg(target_os = "macos")]
mod sheets_macos;
#[cfg(target_os = "macos")]
pub use sheets_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux {
    use super::presenter;
    use crate::dialogs::{Surface, sheet_layout::native::Sheet};
    use std::collections::BTreeMap;

    pub type SheetParts = (Sheet, BTreeMap<String, crate::surfaces::sheet_layout::native::Retained<crate::surfaces::sheet_layout::native::NSTextField>>);

    /// A presented Linux sheet: a GPUI dialog window over the active window
    /// (see `presenter`), sending the same control ids as the AppKit sheet.
    pub struct OpenSheet {
        pub sheet: Sheet,
        descriptions: BTreeMap<String, crate::surfaces::sheet_layout::native::Retained<crate::surfaces::sheet_layout::native::NSTextField>>,
        seeded: BTreeMap<String, String>,
        pub actions: async_channel::Receiver<String>,
        key: u64,
    }
    impl OpenSheet {
        pub fn present((sheet, descriptions): SheetParts, _owner: &crate::platform::NSWindow, first: Option<&str>) -> Self {
            let (tx, actions) = async_channel::unbounded();
            let seeded = sheet.values.lock().unwrap().clone();
            let key = presenter::present(sheet.clone(), first, tx, _owner.id());
            Self { sheet, descriptions, seeded, actions, key }
        }
        /// Sends the sheet's Return and Escape actions from its text fields.
        pub fn use_sheet_keys(&self) {
            self.sheet.sheet_keys.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        /// Rewrites a field's description line (its reserved height stays).
        pub fn describe(&self, id: &str, text: &str, rgb: u32) {
            if let Some(label) = self.descriptions.get(id) {
                label.setStringValue(text);
                label.set_ink(rgb);
            }
        }
        /// Underlines the character at `offset` (UTF-16 code units) of a
        /// multi-line editor in `rgb`: where a parser stopped. `None` clears it.
        pub fn mark(&self, id: &str, offset: Option<usize>, rgb: u32) {
            if let Some(editor) = self.sheet.editors.get(id) {
                editor.set_mark(offset.map(|at| (at, rgb)));
            }
        }
        pub fn text(&self, id: &str) -> String {
            self.sheet.values.lock().unwrap().get(id).cloned().unwrap_or_default()
        }
        pub fn popup(&self, id: &str) -> Option<usize> {
            self.sheet.controls.get(id).map(|c| c.selected())
        }
        pub fn select(&self, id: &str, index: usize) {
            if let Some(control) = self.sheet.controls.get(id) { control.select(index); }
            refresh();
        }
        pub fn set_text(&self, id: &str, value: &str) {
            self.sheet.values.lock().unwrap().insert(id.to_owned(), value.to_owned());
            refresh();
        }
        pub fn enable(&self, id: &str, enabled: bool) {
            if let Some(button) = self.sheet.buttons.get(id) { button.setEnabled(enabled); }
        }
        pub fn changed_colour(&self, id: &str) -> Option<String> {
            let now = self.text(id);
            (self.seeded.get(id) != Some(&now)).then_some(now)
        }
        pub fn close(&self) {
            presenter::close(self.key);
        }
    }

    pub use presenter::{install, open_sheet, raise, refresh};

    /// `#RGB` or `#RRGGBB`. Anything else leaves a well unseeded.
    pub fn hex_colour(hex: &str) -> Option<u32> {
        let digits = hex.strip_prefix('#')?;
        let value = u32::from_str_radix(digits, 16).ok()?;
        match digits.len() {
            6 => Some(value),
            3 => {
                let (r, g, b) = ((value >> 8) & 15, (value >> 4) & 15, value & 15);
                Some(r * 0x110000 + g * 0x1100 + b * 0x11)
            }
            _ => None,
        }
    }

    /// The lines an expression editor shows (AppKit's `EXPRESSION_LINES`).
    const EXPRESSION_LINES: usize = 7;

    /// Build the portable sheet model from a surface description, row for
    /// row what the AppKit `from_surface` builds.
    pub fn from_surface(surface: &Surface, tokens: &pm_design::Tokens) -> SheetParts {
        use crate::dialogs::NativePiece;
        use crate::surfaces::sheet_layout::native::NSControl;
        use std::sync::Arc;
        let mut descriptions = BTreeMap::new();
        let mut sheet = Sheet::new(&surface.title, tokens, surface.expression_editor, ());
        if let Some(line) = &surface.line {
            sheet.line(line, tokens.typography.body.into(), tokens.colors.secondary);
        }
        for field in &surface.fields {
            let value = field.values.first().map_or("", String::as_str);
            if let Some(group) = surface.groups.iter().find(|g| g.fields.first() == Some(&field.id.as_str())) {
                sheet.heading(group.title);
            }
            match field.piece {
                NativePiece::NumberField if field.values.len() == 2 => {
                    let (a, b) = (format!("{}.0", field.id), format!("{}.1", field.id));
                    sheet.pair(&field.label, [(&a, "Width", &field.values[0]), (&b, "Height", &field.values[1])], &field.unit, field.enabled);
                }
                NativePiece::NumberField => sheet.number(&field.id, &field.label, value, &field.unit, field.enabled),
                NativePiece::ColourWell => {
                    sheet.swatch(&field.id, &field.label, Arc::new(NSControl::default()));
                    sheet.values.lock().unwrap().insert(field.id.clone(), value.to_owned());
                    if !field.enabled {
                        sheet.set_enabled(&field.id, false);
                    }
                }
                NativePiece::PopUpButton => sheet.control(
                    &field.id,
                    &field.label,
                    Arc::new(NSControl::popup_with(field.values.iter().cloned(), field.selected, field.enabled)),
                ),
                NativePiece::Checkbox => sheet.toggle(&field.id, &field.label, value == "true", field.enabled),
                NativePiece::Radio => sheet.radio(&field.id, &field.label, value == "true", field.enabled),
                _ if surface.expression_editor => sheet.editor(&field.id, &field.label, value, EXPRESSION_LINES),
                _ => sheet.text(&field.id, &field.label, value, field.secure, field.enabled),
            }
            if let Some(placeholder) = field.placeholder {
                sheet.placeholder(&field.id, placeholder);
            }
            if let Some(text) = &field.description {
                // Reserve the longest thing the line says (a duration's cut-off warning).
                let reserve = if field.id == "duration" { crate::dialogs::cut_many(99) } else { text.clone() };
                let rgb = if field.warning { tokens.colors.warning } else { tokens.colors.muted };
                if surface.expression_editor {
                    let (status, bad) = crate::expression_sheet::status(value);
                    let label = sheet.line_reserving(&status, "\n", tokens.typography.label.into(), if bad { tokens.colors.danger } else { rgb });
                    descriptions.insert(field.id.clone(), label);
                    sheet.line(text, tokens.typography.minimum.into(), tokens.colors.muted);
                } else {
                    let label = sheet.note(text, &reserve, rgb);
                    descriptions.insert(field.id.clone(), label);
                }
            }
            if let Some(error) = field.error {
                sheet.note(error, error, tokens.colors.danger);
                sheet.set_invalid(&field.id, Some(tokens.colors.danger));
            }
        }
        if let Some(warning) = &surface.warning {
            sheet.line(warning, tokens.typography.minimum.into(), tokens.colors.warning);
        }
        let mut order = Vec::new();
        for button in &surface.buttons {
            sheet.button(button.id, button.label, button.enabled, button.default, button.label == "Cancel");
            if button.destructive {
                sheet.destructive(button.id);
            }
            // Return is a new line in an editor: its sheet applies on Ctrl-Return.
            if surface.expression_editor && button.default {
                sheet.command_default(button.id);
            }
            order.push(button.id);
        }
        sheet.footer(&order, None);
        (sheet, descriptions)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::dialogs::{Field, NativePiece};
        use crate::surfaces::sheet_layout::native::Row;

        fn surface(fields: Vec<Field>, editor: bool) -> Surface {
            let mut surface = Surface::sheet(
                crate::dialogs::DialogId("sheet".into()),
                crate::dialogs::WindowId("main".into()),
                "Sheet",
                fields,
                "Apply",
            );
            surface.expression_editor = editor;
            surface
        }

        #[test]
        fn hex_seeds_only_what_it_can_read() {
            assert_eq!(hex_colour("#1a1a2e"), Some(0x1a1a2e));
            assert_eq!(hex_colour("#fff"), Some(0xffffff));
            assert_eq!(hex_colour("#FFFFFF00"), None);
            assert_eq!(hex_colour("red"), None);
            assert_eq!(hex_colour(""), None);
        }

        #[test]
        fn a_surface_builds_every_piece_the_appkit_sheet_builds() {
            let tokens = pm_shell::tokens();
            let mut colour = Field::new("bg", "Background", NativePiece::ColourWell, vec!["#102030".into()]);
            colour.enabled = false;
            let mut popup = Field::new("mode", "Mode", NativePiece::PopUpButton, vec!["A".into(), "B".into()]);
            popup.selected = 1;
            let mut name = Field::new("name", "Name", NativePiece::TextField, vec![String::new()]);
            name.placeholder = Some("Untitled");
            name.description = Some("Shown in the library".into());
            name.error = Some("Enter a name");
            let (sheet, descriptions) = from_surface(&surface(vec![colour, popup, name], false), &tokens);
            assert!(matches!(&sheet.rows[0], Row::Swatch { id, .. } if id == "bg"));
            assert!(!sheet.enabled("bg"));
            assert_eq!(sheet.values.lock().unwrap()["bg"], "#102030");
            assert!(matches!(&sheet.rows[1], Row::Popup { id, label } if id == "mode" && label == "Mode"));
            assert_eq!(sheet.controls["mode"].selected(), 1);
            assert_eq!(sheet.controls["mode"].items(), ["A", "B"]);
            assert_eq!(sheet.placeholders["name"], "Untitled");
            assert_eq!(descriptions["name"].stringValue(), "Shown in the library");
            assert_eq!(sheet.invalid("name"), Some(tokens.colors.danger));
            let footer: Vec<_> = sheet.footer_buttons().iter().map(|b| (b.id.as_str(), b.default, b.cancel, b.command)).collect();
            assert_eq!(footer, [("cancel", false, true, false), ("apply", true, false, false)]);
        }

        #[test]
        fn an_expression_sheet_applies_on_command_return_and_describes_its_source() {
            let tokens = pm_shell::tokens();
            let mut source = Field::new("expression", "Expression", NativePiece::TextField, vec!["1 +".into()]);
            source.description = Some("time, value".into());
            let (sheet, descriptions) = from_surface(&surface(vec![source], true), &tokens);
            assert!(sheet.wide && sheet.editors.contains_key("expression"));
            assert!(sheet.footer_buttons().iter().any(|b| b.default && b.command));
            let (tx, actions) = async_channel::unbounded();
            drop(tx);
            let open = OpenSheet { sheet, descriptions, seeded: BTreeMap::new(), actions, key: 0 };
            open.describe("expression", "Unexpected end", tokens.colors.danger);
            open.mark("expression", Some(2), tokens.colors.danger);
            assert_eq!(open.descriptions["expression"].stringValue(), "Unexpected end");
            assert_eq!(open.descriptions["expression"].ink(), Some(tokens.colors.danger));
            assert_eq!(open.sheet.editors["expression"].mark(), Some((2, tokens.colors.danger)));
            open.mark("expression", None, 0);
            assert_eq!(open.sheet.editors["expression"].mark(), None);
            open.use_sheet_keys();
            assert!(open.sheet.sheet_keys.load(std::sync::atomic::Ordering::Relaxed));
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux::*;
#[cfg(not(target_os = "macos"))]
#[path = "sheets_linux.rs"]
mod presenter;
