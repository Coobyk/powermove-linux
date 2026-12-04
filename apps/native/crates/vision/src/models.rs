//! Where the models are, and fetching them when they aren't there.
//!
//! Looked for, in order, as `<dir>/<file>` with a matching SHA-256:
//!
//!   $PM_VISION_MODELS                    a folder of models (development, packagers)
//!   <exe>/../Resources/vision            the Linux bundle (`usr/Resources`, like Contents/Resources)
//!   <exe>/../share/powermove/vision      an installed prefix
//!   $XDG_CACHE_HOME/powermove/vision     the user's cache (else ~/.cache/powermove/vision)
//!
//! When none has it, the system curl (no configuration, no credentials)
//! fetches it from a pinned URL into the cache, checked before it's renamed
//! into place. `PM_VISION_DOWNLOAD=0` turns fetching off (offline builds,
//! sandboxes): the detector is then unavailable, and finds nothing.
use crate::Error;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// One model file and where it comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Model {
    pub file: &'static str,
    pub sha256: &'static str,
    pub size: u64,
    /// Tried in turn; pinned to a commit where the host allows it.
    pub urls: &'static [&'static str],
    pub licence: &'static str,
}

pub const YUNET: Model = Model {
    file: "face_detection_yunet_2023mar.onnx",
    sha256: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
    size: 232_589,
    urls: &[
        "https://github.com/opencv/opencv_zoo/raw/48b10fa505aeb51fbd127fc60a5c660040e823b7/models/face_detection_yunet/face_detection_yunet_2023mar.onnx",
        "https://huggingface.co/opencv/face_detection_yunet/resolve/main/face_detection_yunet_2023mar.onnx",
    ],
    licence: "MIT (YuNet, Shiqi Yu and OpenCV Zoo contributors)",
};

pub const NANODET: Model = Model {
    file: "object_detection_nanodet_2022nov.onnx",
    sha256: "4b82da9944b88577175ee23a459dce2e26e6e4be573def65b1055dc2d9720186",
    size: 3_800_954,
    urls: &[
        "https://github.com/opencv/opencv_zoo/raw/48b10fa505aeb51fbd127fc60a5c660040e823b7/models/object_detection_nanodet/object_detection_nanodet_2022nov.onnx",
        "https://huggingface.co/opencv/object_detection_nanodet/resolve/main/object_detection_nanodet_2022nov.onnx",
    ],
    licence: "Apache-2.0 (NanoDet-Plus, RangiLyu and OpenCV Zoo contributors)",
};

pub const ALL: [Model; 2] = [YUNET, NANODET];

/// The folders searched, most local first (see the module doc).
pub fn dirs() -> Vec<PathBuf> {
    dirs_from(
        std::env::var_os("PM_VISION_MODELS").map(PathBuf::from),
        std::env::current_exe().ok(),
        cache_dir(),
    )
}

pub fn dirs_from(
    env: Option<PathBuf>,
    exe: Option<PathBuf>,
    cache: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = vec![];
    out.extend(env.filter(|p| !p.as_os_str().is_empty()));
    if let Some(prefix) = exe.as_deref().and_then(Path::parent).and_then(Path::parent) {
        out.push(prefix.join("Resources").join("vision"));
        out.push(prefix.join("share").join("powermove").join("vision"));
    }
    out.extend(cache);
    out.dedup();
    out
}

/// The user's cache folder for models.
pub fn cache_dir() -> Option<PathBuf> {
    cache_dir_from(
        std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

pub fn cache_dir_from(xdg: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    let base = xdg
        .filter(|p| p.is_absolute())
        .or_else(|| home.filter(|p| p.is_absolute()).map(|h| h.join(".cache")))?;
    Some(base.join("powermove").join("vision"))
}

/// Whether `path` is `model` (its size, then its SHA-256).
pub fn verify(path: &Path, model: &Model) -> bool {
    if std::fs::metadata(path).map(|m| m.len()).ok() != Some(model.size) {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    if std::io::copy(&mut file, &mut hasher).is_err() {
        return false;
    }
    hex(&hasher.finalize()) == model.sha256
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The model on disk in one of `dirs`, if any.
pub fn find_in(model: &Model, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|d| d.join(model.file))
        .find(|p| verify(p, model))
}

pub fn find(model: &Model) -> Option<PathBuf> {
    find_in(model, &dirs())
}

fn downloads_allowed() -> bool {
    !matches!(
        std::env::var("PM_VISION_DOWNLOAD")
            .as_deref()
            .map(str::trim),
        Ok("0" | "off" | "false" | "no")
    )
}

/// The model's path: found, else fetched into the cache.
pub fn locate(model: &Model) -> Result<PathBuf, Error> {
    if let Some(path) = find(model) {
        return Ok(path);
    }
    if !downloads_allowed() {
        return Err(Error::Unavailable(format!(
            "{} not found in {} and PM_VISION_DOWNLOAD is off",
            model.file,
            list(&dirs())
        )));
    }
    let cache =
        cache_dir().ok_or_else(|| Error::Unavailable("no cache folder (HOME unset)".into()))?;
    fetch(model, &cache)
}

fn list(dirs: &[PathBuf]) -> String {
    dirs.iter()
        .map(|d| d.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn curl() -> PathBuf {
    let system = Path::new("/usr/bin/curl");
    if system.is_file() {
        system.to_path_buf()
    } else {
        PathBuf::from("curl")
    }
}

/// Fetches `model` into `dir` from its URLs in turn, checked before it's
/// renamed into place (a partial or wrong file is never seen as the model).
pub fn fetch(model: &Model, dir: &Path) -> Result<PathBuf, Error> {
    std::fs::create_dir_all(dir)
        .map_err(|e| Error::Unavailable(format!("{}: {e}", dir.display())))?;
    let target = dir.join(model.file);
    let part = dir.join(format!("{}.part-{}", model.file, std::process::id()));
    let mut why = vec![];
    for url in model.urls {
        let _ = std::fs::remove_file(&part);
        let out = Command::new(curl())
            .args([
                "-q",
                "--silent",
                "--show-error",
                "--fail",
                "--location",
                "--proto",
                "=https,file",
            ])
            .args(["--connect-timeout", "20", "--max-time", "300", "--output"])
            .arg(&part)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output();
        match out {
            Ok(o) if o.status.success() => {
                if verify(&part, model) {
                    std::fs::rename(&part, &target)
                        .map_err(|e| Error::Unavailable(format!("{}: {e}", target.display())))?;
                    return Ok(target);
                }
                why.push(format!("{url}: not the expected file (SHA-256 mismatch)"));
            }
            Ok(o) => why.push(format!(
                "{url}: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => why.push(format!("curl couldn’t start: {e}")),
        }
    }
    let _ = std::fs::remove_file(&part);
    Err(Error::Unavailable(format!(
        "couldn’t fetch {}: {}",
        model.file,
        why.join("; ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_searched_env_bundle_prefix_then_cache() {
        let d = dirs_from(
            Some("/m".into()),
            Some("/opt/pm/usr/bin/powermove-native".into()),
            Some("/home/u/.cache/powermove/vision".into()),
        );
        let want: Vec<PathBuf> = [
            "/m",
            "/opt/pm/usr/Resources/vision",
            "/opt/pm/usr/share/powermove/vision",
            "/home/u/.cache/powermove/vision",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(d, want);
        assert_eq!(
            dirs_from(Some("".into()), None, None),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn the_cache_follows_xdg_and_ignores_relative_paths() {
        assert_eq!(
            cache_dir_from(Some("/x".into()), Some("/h".into())),
            Some("/x/powermove/vision".into())
        );
        assert_eq!(
            cache_dir_from(Some("rel".into()), Some("/h".into())),
            Some("/h/.cache/powermove/vision".into())
        );
        assert_eq!(cache_dir_from(None, None), None);
    }

    fn fake(url: &'static str) -> Model {
        // SHA-256 of "hello".
        Model {
            file: "fake.onnx",
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
            size: 5,
            urls: Box::leak(Box::new([url])),
            licence: "test",
        }
    }

    #[test]
    fn a_fetch_is_checked_before_it_is_the_model() {
        let src = tempfile::tempdir().unwrap();
        let good = src.path().join("good");
        std::fs::write(&good, b"hello").unwrap();
        let bad = src.path().join("bad");
        std::fs::write(&bad, b"hellO").unwrap();
        let to_url = |p: &Path| -> &'static str {
            Box::leak(format!("file://{}", p.display()).into_boxed_str())
        };
        let dir = tempfile::tempdir().unwrap();
        let wrong = fake(to_url(&bad));
        let e = fetch(&wrong, dir.path()).unwrap_err();
        assert!(
            matches!(&e, Error::Unavailable(w) if w.contains("SHA-256")),
            "{e}"
        );
        assert!(
            std::fs::read_dir(dir.path()).unwrap().next().is_none(),
            "nothing left behind"
        );
        let right = fake(to_url(&good));
        let path = fetch(&right, dir.path()).unwrap();
        assert_eq!(path, dir.path().join("fake.onnx"));
        assert_eq!(
            find_in(&right, &[src.path().into(), dir.path().into()]),
            Some(path)
        );
        // A missing source is an error naming it, not a panic.
        let gone = fake(to_url(&src.path().join("missing")));
        assert!(fetch(&gone, tempfile::tempdir().unwrap().path()).is_err());
    }
}
