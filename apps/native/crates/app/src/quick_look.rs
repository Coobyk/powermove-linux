//! Media quick preview. macOS uses Quick Look; Linux opens the selected media
//! in the desktop default viewer as a pragmatic preview fallback.
#[cfg(target_os = "macos")]
mod quick_look_macos;
#[cfg(target_os = "macos")]
pub use quick_look_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux {
    use std::path::PathBuf;
    use std::process::Stdio;
    use std::sync::{Mutex, OnceLock};

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Items;
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct ItemData;

    fn open_files() -> &'static Mutex<Vec<PathBuf>> {
        static FILES: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
        FILES.get_or_init(|| Mutex::new(Vec::new()))
    }

    pub fn showing() -> bool { !open_files().lock().unwrap().is_empty() }

    pub fn toggle(files: Vec<(PathBuf, String)>) {
        if showing() {
            open_files().lock().unwrap().clear();
        } else {
            show(files);
        }
    }

    pub fn show(files: Vec<(PathBuf, String)>) { show_at(files, 0); }

    /// There is no cross-desktop Quick Look panel. Open the selected item with
    /// the default viewer; the file list is remembered so toggle can close the
    /// logical preview state.
    pub fn show_at(files: Vec<(PathBuf, String)>, initial_index: usize) {
        let kept: Vec<PathBuf> = files.into_iter().filter(|(p, _)| p.is_file()).map(|(p, _)| p).collect();
        if kept.is_empty() { return; }
        let index = initial_index.min(kept.len() - 1);
        let selected = kept[index].clone();
        *open_files().lock().unwrap() = kept;
        let _ = std::process::Command::new("xdg-open")
            .arg(selected)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn();
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux::*;
