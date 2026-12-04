//! Media quick preview. macOS uses Quick Look; Linux uses the shell's in-app
//! preview window with the media cache's posters and waveforms.
#[cfg(target_os = "macos")]
mod quick_look_macos;
#[cfg(target_os = "macos")]
pub use quick_look_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux {
    use std::path::{Path, PathBuf};
    #[cfg(not(target_os = "linux"))]
    use std::process::Stdio;
    #[cfg(target_os = "linux")]
    use std::sync::Arc;
    #[cfg(not(target_os = "linux"))]
    use std::sync::{Mutex, OnceLock};

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Items;
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct ItemData;

    #[cfg(target_os = "linux")]
    pub fn install(profile: &Path, cx: &mut gpui::App) {
        let cache = profile.join("caches").join("media-thumbnails");
        pm_shell::quick_look_install(
            Arc::new(move |path| resolve(&cache, path)),
            cx,
        );
    }

    #[cfg(target_os = "linux")]
    fn resolve(cache: &Path, path: &Path) -> pm_shell::Preview {
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let kind = match extension.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "tif" | "tiff" | "heic" | "avif" | "webp"
            | "svg" | "dpx" | "exr" => Some("image"),
            "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" => Some("video"),
            "wav" | "mp3" | "ogg" | "flac" | "aac" | "m4a" | "aiff" => Some("audio"),
            _ => None,
        };
        if let Some(kind) = kind {
            // Project thumbnails already implement the media recipes Quick
            // Look needs: video posters, still rasters, image-sequence stacks
            // and audio waveforms. Use them for the less common or compressed
            // formats; common web images can draw at their own resolution.
            let direct = kind == "image"
                && matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp");
            if direct {
                return pm_shell::Preview::Image(path.to_path_buf());
            }
            let duration = (kind == "video")
                .then(|| {
                    pm_media::probe::probe(path)
                        .ok()
                        .and_then(|p| p.probe.duration_us)
                        .map(|us| (us as f64 / 1_000_000. * 0.1).min(0.5))
                })
                .flatten();
            let ffmpeg = crate::pro_media::ffmpeg().map(|(ffmpeg, _)| ffmpeg);
            if kind == "video"
                && let Some(image) = video_preview(cache, path, duration.unwrap_or(0.), ffmpeg.as_deref())
            {
                return pm_shell::Preview::Image(image);
            }
            let item = crate::media_thumbs::Item {
                asset: path.to_string_lossy().into_owned(),
                kind: kind.into(),
                path: path.to_path_buf(),
                at: duration,
            };
            if let Some((_, image)) = crate::media_thumbs::make(cache, &item, ffmpeg.as_deref()) {
                return pm_shell::Preview::Image(image);
            }
        }
        if let Some(text) = text_preview(path) {
            return pm_shell::Preview::Text(text);
        }
        let label = if extension.is_empty() {
            kind.unwrap_or("File").to_owned()
        } else {
            format!("{} {}", extension.to_uppercase(), kind.unwrap_or("file"))
        };
        pm_shell::Preview::Info(label)
    }

    #[cfg(target_os = "linux")]
    fn video_preview(cache: &Path, path: &Path, at: f64, ffmpeg: Option<&Path>) -> Option<PathBuf> {
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let mut hash = blake3::Hasher::new_derive_key("powermove quick look video");
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(&meta.len().to_le_bytes());
        hash.update(&modified.to_le_bytes());
        hash.update(&at.to_bits().to_le_bytes());
        let digest = hash.finalize().to_hex()[..32].to_owned();
        let dir = cache.join("quicklook");
        let file = dir.join(format!("{digest}.png"));
        if file.is_file() {
            return Some(file);
        }
        let out = std::process::Command::new(ffmpeg?)
            .args(["-v", "error", "-ss", &format!("{at:.3}"), "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-vf"])
            .arg("scale=1280:720:force_original_aspect_ratio=decrease")
            .args(["-f", "image2pipe", "-vcodec", "png", "pipe:1"])
            .output()
            .ok()?;
        if !out.status.success() || out.stdout.is_empty() {
            return None;
        }
        std::fs::create_dir_all(&dir).ok()?;
        let staged = dir.join(format!(".{digest}.{}.png", std::process::id()));
        std::fs::write(&staged, out.stdout).ok()?;
        std::fs::rename(&staged, &file).ok()?;
        Some(file)
    }

    #[cfg(target_os = "linux")]
    fn text_preview(path: &Path) -> Option<String> {
        use std::io::Read;
        let mut file = std::fs::File::open(path).ok()?;
        let mut bytes = Vec::with_capacity(64 * 1024);
        file.take(64 * 1024 + 1).read_to_end(&mut bytes).ok()?;
        let truncated = bytes.len() > 64 * 1024;
        bytes.truncate(64 * 1024);
        let mut text = String::from_utf8(bytes).ok()?;
        if truncated {
            text.push('…');
        }
        (!text.trim().is_empty()).then_some(std::mem::take(&mut text))
    }

    #[cfg(not(target_os = "linux"))]
    fn open_files() -> &'static Mutex<Vec<PathBuf>> {
        static FILES: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
        FILES.get_or_init(|| Mutex::new(Vec::new()))
    }

    pub fn showing() -> bool {
        #[cfg(target_os = "linux")]
        {
            pm_shell::quick_look_showing()
        }
        #[cfg(not(target_os = "linux"))]
        {
            !open_files().lock().unwrap().is_empty()
        }
    }

    pub fn toggle(files: Vec<(PathBuf, String)>) {
        #[cfg(target_os = "linux")]
        {
            pm_shell::quick_look_toggle(files);
        }
        #[cfg(not(target_os = "linux"))]
        if showing() {
            open_files().lock().unwrap().clear();
        } else {
            show(files);
        }
    }

    pub fn show(files: Vec<(PathBuf, String)>) { show_at(files, 0); }

    /// Linux's in-app shell window keeps Quick Look's selection model. Other
    /// non-macOS desktops open the selected item with the default viewer.
    pub fn show_at(files: Vec<(PathBuf, String)>, initial_index: usize) {
        #[cfg(target_os = "linux")]
        {
            pm_shell::quick_look_show_at(files, initial_index);
        }
        #[cfg(not(target_os = "linux"))]
        {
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

    #[cfg(all(test, target_os = "linux"))]
    mod tests {
        #[test]
        fn text_files_preview_their_first_bytes() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("notes.txt");
            std::fs::write(&file, "hello quick look").unwrap();
            assert_eq!(
                super::text_preview(&file).as_deref(),
                Some("hello quick look")
            );
            std::fs::write(&file, [0xff, 0xfe, 0]).unwrap();
            assert_eq!(super::text_preview(&file), None);
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux::*;
