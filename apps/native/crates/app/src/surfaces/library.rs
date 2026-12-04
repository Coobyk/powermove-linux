//! S005/S017/S018/S019. Native host boundary for the Opus library specification.
//!
//! Decisions (2026-11-01):
//! * N3/design ownership: copy is literal; review answers and host tokens are
//!   authoritative. All rendering is provisional.
//! * N4: no delete or direct library writer exists in this module. Archive
//!   deletion remains unavailable until the kernel supplies ArchiveReason.
//! * N7/N8: requests and responses carry IDs; IO/filtering runs on a worker;
//!   the UI polls completions and never waits on the kernel or on JavaScript.
//! * N1/N3: unsupported kernel operations refuse explicitly, never succeed.
//! * Prune rule/N6: no existing UI, extension or storage path is removed.
//!
//! `crate::project_library` hosts this controller: File ▸ Projects…, File ▸ New
//! Project and the library's alerts and sheets all reach the kernel through it.

pub use crate::surfaces::sheet_layout;

#[cfg(not(target_os = "macos"))]
pub mod appkit {
    //! Portable New Project sheet state for Linux. GPUI renders these values;
    //! the controller uses exactly the AppKit sheet's control IDs.
    use super::form::*;
    use super::sheet_layout::native::{NSControl, Sheet};
    use std::sync::Arc;

    pub fn show_link(_link: &super::sheet_layout::native::NSButton, _form: &NewProjectForm) {}

    pub fn new_project_sheet(form: &NewProjectForm, tokens: &pm_design::Tokens, mtm: ()) -> Sheet {
        let errors = form.validation();
        let mut sheet = Sheet::new(SHEET_TITLE, tokens, false, mtm);
        sheet.text("name", "Name", &form.name, false, !form.submitting);
        if let Some(error) = errors.name {
            sheet.note(error, error, tokens.colors.danger);
        }
        let resolution = form.preset.unwrap_or(pm_builtins::RESOLUTIONS.len() + 1);
        let presets = pm_builtins::RESOLUTIONS
            .iter()
            .map(|(label, _, _)| (*label).to_owned())
            .chain([String::new(), CUSTOM_PRESET.to_owned()]);
        sheet.control(
            "resolution",
            "Resolution",
            Arc::new(NSControl::popup_with(presets, resolution, !form.submitting)),
        );
        sheet.pair(
            "Size",
            [
                ("width", "Width", &form.width),
                ("height", "Height", &form.height),
            ],
            "",
            !form.submitting,
        );
        sheet.button("link", "", !form.submitting, false, false);
        if let Some(error) = errors.size {
            sheet.note(error, error, tokens.colors.danger);
        }
        sheet.number("fps", "Frame Rate", &form.fps, "fps", !form.submitting);
        if let Some(error) = errors.fps {
            sheet.note(error, error, tokens.colors.danger);
        }
        sheet.number(
            "duration",
            "Duration",
            &form.duration,
            "s",
            !form.submitting,
        );
        if let Some(error) = errors.duration {
            sheet.note(error, error, tokens.colors.danger);
        }
        sheet.swatch("background", "Background", Arc::new(NSControl::default()));
        sheet.set_enabled("background", !form.submitting);
        sheet
            .values
            .lock()
            .unwrap()
            .insert("background".into(), form.background.clone());
        let output = ProjectOutput::ALL
            .iter()
            .position(|o| *o == form.output)
            .unwrap_or_default();
        let outputs = ProjectOutput::ALL.iter().map(|o| o.label().to_owned());
        sheet.control(
            "output",
            "Output",
            Arc::new(NSControl::popup_with(outputs, output, !form.submitting)),
        );
        let peak = pm_builtins::MASTERING_PEAKS
            .iter()
            .position(|p| *p == form.mastering_peak)
            .unwrap_or_default();
        sheet.control(
            "masteringPeak",
            "Mastering Peak",
            Arc::new(NSControl::popup_with(
                pm_builtins::MASTERING_PEAKS.iter().map(|p| format!("{p} nits")),
                peak,
                !form.submitting,
            )),
        );
        sheet.show_row("masteringPeak", form.output.hdr());
        let (label, create, cancel) = form.buttons();
        sheet.button("cancel", "Cancel", cancel, false, true);
        sheet.button("create", label, create, true, false);
        sheet.footer(&["cancel", "create"], None);
        sheet
    }
}

#[cfg(target_os = "macos")]
#[path = "library_appkit.rs"]
pub mod appkit;
#[path = "library_controller.rs"]
pub mod controller;
#[path = "library_form.rs"]
pub mod form;
#[path = "library_kernel.rs"]
pub mod kernel;
#[path = "library_model.rs"]
pub mod model;

#[cfg(test)]
#[path = "library_tests.rs"]
mod tests;
