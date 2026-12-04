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
        seeded: BTreeMap<String, String>,
        pub actions: async_channel::Receiver<String>,
        key: u64,
    }
    impl OpenSheet {
        pub fn present((sheet, _descriptions): SheetParts, _owner: &crate::platform::NSWindow, first: Option<&str>) -> Self {
            let (tx, actions) = async_channel::unbounded();
            let seeded = sheet.values.lock().unwrap().clone();
            let key = presenter::present(sheet.clone(), first, tx);
            Self { sheet, seeded, actions, key }
        }
        pub fn use_sheet_keys(&self) {}
        pub fn describe(&self, _id: &str, _text: &str, _rgb: u32) {}
        pub fn mark(&self, _id: &str, _offset: Option<usize>, _rgb: u32) {}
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

    pub use presenter::{install, refresh};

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

    /// Build the portable sheet model from a surface description.
    pub fn from_surface(surface: &Surface, tokens: &pm_design::Tokens) -> SheetParts {
        use crate::dialogs::NativePiece;
        let mut sheet = Sheet::new(&surface.title, tokens, surface.expression_editor, ());
        if let Some(line) = &surface.line {
            sheet.line(line, tokens.typography.body.into(), tokens.colors.secondary);
        }
        for field in &surface.fields {
            let value = field.values.first().map_or("", String::as_str);
            match field.piece {
                NativePiece::NumberField if field.values.len() == 2 => {
                    let (a, b) = (format!("{}.0", field.id), format!("{}.1", field.id));
                    sheet.pair(&field.label, [(&a, "Width", &field.values[0]), (&b, "Height", &field.values[1])], &field.unit, field.enabled);
                }
                NativePiece::NumberField => sheet.number(&field.id, &field.label, value, &field.unit, field.enabled),
                NativePiece::Checkbox => sheet.toggle(&field.id, &field.label, value == "true", field.enabled),
                _ if surface.expression_editor => sheet.editor(&field.id, &field.label, value, 7),
                _ => sheet.text(&field.id, &field.label, value, field.secure, field.enabled),
            }
        }
        for button in &surface.buttons {
            sheet.button(button.id, button.label, button.enabled, button.default, button.id == "cancel");
            if button.destructive {
                sheet.mark_destructive(button.id);
            }
        }
        sheet.footer(&[], None);
        (sheet, BTreeMap::new())
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux::*;
#[cfg(not(target_os = "macos"))]
#[path = "sheets_linux.rs"]
mod presenter;
