//! Blender discovery and platform render-device policy. Discovery never uses a
//! shell: an explicit executable path is returned for packaged, PATH, system,
//! Snap and Flatpak installations.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        return meta.permissions().mode() & 0o111 != 0;
    }
    #[cfg(not(unix))]
    true
}
fn push_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.contains(&path) {
        out.push(path);
    }
}
/// Candidate Blender executables in precedence order. `BLENDER_PATH` wins;
/// then PATH, then the platform's usual installation locations.
pub fn executable_candidates(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut out = vec![];
    if let Some(path) = env("BLENDER_PATH").filter(|p| !p.is_empty()) {
        push_path(&mut out, PathBuf::from(path));
    }
    if let Some(path) = env("PATH") {
        for dir in std::env::split_paths(&path) {
            push_path(
                &mut out,
                dir.join(if cfg!(windows) {
                    "blender.exe"
                } else {
                    "blender"
                }),
            );
        }
    }
    #[cfg(target_os = "macos")]
    push_path(
        &mut out,
        PathBuf::from("/Applications/Blender.app/Contents/MacOS/Blender"),
    );
    #[cfg(target_os = "linux")]
    {
        for path in [
            "/usr/bin/blender",
            "/usr/local/bin/blender",
            "/snap/bin/blender",
        ] {
            push_path(&mut out, PathBuf::from(path));
        }
        if let Some(home) = env("HOME").filter(|p| !p.is_empty()).map(PathBuf::from) {
            push_path(
                &mut out,
                home.join(".local/share/flatpak/exports/bin/org.blender.Blender"),
            );
        }
        push_path(
            &mut out,
            PathBuf::from("/var/lib/flatpak/exports/bin/org.blender.Blender"),
        );
    }
    out
}
/// The first executable Blender installation, if one is installed.
pub fn executable() -> Option<PathBuf> {
    executable_candidates(|name| std::env::var_os(name))
        .into_iter()
        .find(|path| is_executable(path))
}
/// A Blender child process with no stdin. Callers choose stdout/stderr and the
/// background/headless arguments appropriate to their job.
pub fn command(blender: &Path) -> Command {
    let mut command = Command::new(blender);
    command.stdin(std::process::Stdio::null());
    command
}

/// Cycles devices Powermove can ask Blender for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CyclesDevice {
    Metal,
    Optix,
    Cuda,
    Hip,
    OneApi,
    Cpu,
}
impl CyclesDevice {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metal => "METAL",
            Self::Optix => "OPTIX",
            Self::Cuda => "CUDA",
            Self::Hip => "HIP",
            Self::OneApi => "ONEAPI",
            Self::Cpu => "CPU",
        }
    }
}
/// Choose the best device reported by Blender. Metal remains the macOS GPU
/// path; Linux uses Blender's CUDA/OptiX/HIP/oneAPI backends. CPU is always a
/// valid fallback even when Blender omits it from a device list.
pub fn cycles_device(available: &[&str]) -> CyclesDevice {
    let has = |name: &str| available.iter().any(|d| d.eq_ignore_ascii_case(name));
    #[cfg(target_os = "macos")]
    let order = [CyclesDevice::Metal];
    #[cfg(target_os = "linux")]
    let order = [
        CyclesDevice::Optix,
        CyclesDevice::Cuda,
        CyclesDevice::Hip,
        CyclesDevice::OneApi,
    ];
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let order: [CyclesDevice; 0] = [];
    for device in order {
        if has(device.as_str()) {
            return device;
        }
    }
    CyclesDevice::Cpu
}

/// The platform cache folder for Blender intermediates.
pub fn cache_dir_from(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = env("HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)?
        .join("Library/Caches");
    #[cfg(target_os = "linux")]
    let base = env("XDG_CACHE_HOME")
        .filter(|p| !p.is_empty() && Path::new(p).is_absolute())
        .map(PathBuf::from)
        .or_else(|| {
            env("HOME")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .map(|home| home.join(".cache"))
        })?;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let base = std::env::temp_dir();
    Some(base.join("powermove/scene3d"))
}
/// This process and user's Blender cache folder.
pub fn cache_dir() -> Option<PathBuf> {
    cache_dir_from(|name| std::env::var_os(name))
}
/// Process-safe temporary root for short-lived Blender inputs and outputs.
pub fn temp_root() -> PathBuf {
    std::env::temp_dir().join("pm-scene3d")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_device_choice_prefers_gpu_backends_and_always_has_cpu() {
        assert_eq!(cycles_device(&[]), CyclesDevice::Cpu);
        #[cfg(target_os = "linux")]
        {
            assert_eq!(cycles_device(&["CPU", "CUDA"]), CyclesDevice::Cuda);
            assert_eq!(cycles_device(&["cuda", "optix"]), CyclesDevice::Optix);
            assert_eq!(cycles_device(&["HIP"]), CyclesDevice::Hip);
            assert_eq!(cycles_device(&["ONEAPI"]), CyclesDevice::OneApi);
        }
        #[cfg(target_os = "macos")]
        assert_eq!(cycles_device(&["METAL", "CUDA"]), CyclesDevice::Metal);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_candidates_include_path_system_snap_and_flatpak_locations() {
        let home = PathBuf::from("/home/tester");
        let dirs = executable_candidates(|name| match name {
            "PATH" => Some(OsString::from("/bin:/custom/bin")),
            "HOME" => Some(home.clone().into_os_string()),
            _ => None,
        });
        for expected in [
            "/bin/blender",
            "/custom/bin/blender",
            "/usr/bin/blender",
            "/usr/local/bin/blender",
            "/snap/bin/blender",
            "/home/tester/.local/share/flatpak/exports/bin/org.blender.Blender",
            "/var/lib/flatpak/exports/bin/org.blender.Blender",
        ] {
            assert!(
                dirs.iter().any(|d| d == Path::new(expected)),
                "{expected}: {dirs:?}"
            );
        }
        assert_eq!(
            cache_dir_from(|name| (name == "HOME").then(|| OsString::from("/home/tester"))),
            Some(PathBuf::from("/home/tester/.cache/powermove/scene3d"))
        );
    }
    #[test]
    fn explicit_candidates_precede_path_candidates() {
        let dirs = executable_candidates(|name| match name {
            "BLENDER_PATH" => Some(OsString::from("/explicit/blender")),
            "PATH" => Some(OsString::from("/bin")),
            _ => None,
        });
        assert_eq!(dirs[0], PathBuf::from("/explicit/blender"));
    }
}
