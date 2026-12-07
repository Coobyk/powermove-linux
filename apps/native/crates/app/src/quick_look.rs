//! Media quick preview. macOS uses Quick Look's panel; Linux has no
//! cross-desktop equivalent, so the shell opens its own preview window with
//! the same selection order, arrows, Space/Escape and click-to-close.
#[cfg(target_os = "macos")]
mod quick_look_macos;
#[cfg(target_os = "macos")]
pub use quick_look_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux {
    //! The shell's in-app preview window: pictures and text drawn in place,
    //! other files by kind and size with Open (the desktop's default app).
    use pm_shell::Preview;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Items;
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct ItemData;

    pub fn install(cx: &mut gpui::App) {
        pm_shell::quick_look_install(Arc::new(resolve), cx);
    }

    pub fn showing() -> bool {
        pm_shell::quick_look_showing()
    }

    pub fn toggle(files: Vec<(PathBuf, String)>) {
        pm_shell::quick_look_toggle(files);
    }

    pub fn show(files: Vec<(PathBuf, String)>) {
        show_at(files, 0);
    }

    pub fn show_at(files: Vec<(PathBuf, String)>, initial_index: usize) {
        pm_shell::quick_look_show_at(files, initial_index);
    }

    /// The most of a text file the preview reads.
    const TEXT_LIMIT: usize = 256 * 1024;

    const PICTURES: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "ico", "svg",
    ];
    const TEXT: &[&str] = &[
        "txt", "md", "markdown", "json", "srt", "vtt", "ass", "csv", "tsv", "xml", "yaml", "yml",
        "toml", "log", "lrc", "cube", "html", "css", "js", "ts", "rs", "py", "sh",
    ];

    fn extension(path: &Path) -> String {
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
    }

    pub(super) fn resolve(path: &Path) -> Preview {
        let ext = extension(path);
        if PICTURES.contains(&ext.as_str()) {
            return Preview::Image(path.to_path_buf());
        }
        let size = std::fs::metadata(path).map_or(0, |m| m.len());
        if TEXT.contains(&ext.as_str()) || ext.is_empty() {
            if let Some(text) = read_text(path) {
                return Preview::Text(text);
            }
        }
        Preview::Info(describe(&ext, size))
    }

    /// The start of `path` as text, or `None` when it isn't text.
    fn read_text(path: &Path) -> Option<String> {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(TEXT_LIMIT as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        text_of(bytes)
    }

    pub(super) fn text_of(mut bytes: Vec<u8>) -> Option<String> {
        if bytes.contains(&0) {
            return None;
        }
        // A cut inside a multi-byte character keeps the whole characters.
        let valid = match std::str::from_utf8(&bytes) {
            Ok(_) => bytes.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => return None,
        };
        bytes.truncate(valid);
        String::from_utf8(bytes).ok()
    }

    pub(super) fn describe(ext: &str, size: u64) -> String {
        let kind = match ext {
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" => "Video",
            "mp3" | "m4a" | "wav" | "aif" | "aiff" | "flac" | "ogg" | "opus" | "aac" => "Audio",
            "pdf" => "PDF document",
            "" => "Document",
            _ => return format!("{} file · {}", ext.to_ascii_uppercase(), bytes(size)),
        };
        format!("{kind} · {}", bytes(size))
    }

    /// File sizes the way the desktop's file manager shows them (base 10).
    pub(super) fn bytes(size: u64) -> String {
        const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
        if size < 1000 {
            return format!("{size} bytes");
        }
        let mut value = size as f64 / 1000.;
        let mut unit = 0;
        while value >= 999.95 && unit < UNITS.len() - 1 {
            value /= 1000.;
            unit += 1;
        }
        format!("{value:.1} {}", UNITS[unit])
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn pictures_draw_in_place_and_media_shows_its_kind() {
            assert_eq!(
                resolve(Path::new("/nowhere/Shot.PNG")),
                Preview::Image(PathBuf::from("/nowhere/Shot.PNG"))
            );
            assert_eq!(
                resolve(Path::new("/nowhere/take.mov")),
                Preview::Info("Video · 0 bytes".into())
            );
            assert_eq!(describe("flac", 4_200_000), "Audio · 4.2 MB");
            assert_eq!(describe("blend", 999), "BLEND file · 999 bytes");
        }

        #[test]
        fn text_reads_whole_characters_and_binary_is_not_text() {
            assert_eq!(
                text_of(b"caf\xc3\xa9".to_vec()).as_deref(),
                Some("caf\u{e9}")
            );
            assert_eq!(text_of(b"caf\xc3".to_vec()).as_deref(), Some("caf"));
            assert_eq!(text_of(b"a\0b".to_vec()), None);
            assert_eq!(text_of(b"\xff\xfe".to_vec()), None);
        }

        #[test]
        fn sizes_round_like_the_file_manager() {
            assert_eq!(bytes(12), "12 bytes");
            assert_eq!(bytes(1_500), "1.5 KB");
            assert_eq!(bytes(999_960), "1.0 MB");
            assert_eq!(bytes(3_000_000_000), "3.0 GB");
        }

        #[test]
        fn a_real_text_file_previews_as_text() {
            let dir = std::env::temp_dir().join(format!("pm-ql-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("notes.srt");
            std::fs::write(&file, "1\n00:00:01,000 --> 00:00:02,000\nHi\n").unwrap();
            assert!(matches!(resolve(&file), Preview::Text(t) if t.ends_with("Hi\n")));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux::*;
