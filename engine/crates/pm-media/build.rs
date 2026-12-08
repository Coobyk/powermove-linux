//! Links pm-media's native dependencies and generates their bindings.
//!
//! * **FFmpeg**: Powermove's LGPL build (`engine/third_party/ffmpeg/build.sh`)
//!   at `PM_FFMPEG_DIR` (`engine/env.sh` sets it), linked as dylibs. Bindings
//!   come from that build's headers, so struct layouts are exact for the
//!   version that ships.
//! * **dav1d, OpenEXRCore and libjpeg-turbo**: static libraries from
//!   `native/build.sh` (pinned, checksummed sources) at `PM_MEDIA_NATIVE_DIR`,
//!   by default a directory named after the stamp (the checksum of
//!   `native/sources.lock` and `native/build.sh`), so worktrees on different
//!   versions of the script never replace each other's build. When the staged
//!   build is missing, this script runs `native/build.sh` (about a minute;
//!   downloads are cached).
//! * **Apple frameworks**: VideoToolbox, CoreMedia, CoreVideo, CoreFoundation,
//!   ImageIO, CoreGraphics.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").expect("HOME"))
}

struct FfmpegConfig {
    /// Powermove's FFmpeg prefix, when that build is used. Its shared
    /// libraries are symlinked into OUT_DIR so tests and examples find them.
    prefix: Option<PathBuf>,
    include: Vec<PathBuf>,
    lib_search: Vec<PathBuf>,
}

fn powermove_ffmpeg(dir: &Path, target_os: &str) -> bool {
    let shared = match target_os {
        "macos" => "libavcodec.dylib",
        "linux" => "libavcodec.so",
        other => panic!("pm-media does not support target OS {other}"),
    };
    dir.join("include/libavcodec/avcodec.h").is_file() && dir.join("lib").join(shared).exists()
}

fn default_ffmpeg_dir(target_os: &str) -> PathBuf {
    if target_os == "linux" {
        return std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".cache"))
            .join("powermove-engine/ffmpeg/out");
    }
    home().join("Library/Caches/powermove-engine/ffmpeg/out")
}

fn pkg_config_output(args: &[&str]) -> Option<String> {
    let out = Command::new("pkg-config").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn prefixed_paths(flags: &str, prefix: char) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut parts = flags.split_whitespace().peekable();
    let prefixed = format!("-{prefix}");
    while let Some(part) = parts.next() {
        let path = if part == prefixed.as_str() {
            parts.next()
        } else {
            part.strip_prefix(prefixed.as_str())
        };
        if let Some(path) = path.filter(|p| !p.is_empty()) {
            out.push(PathBuf::from(path));
        }
    }
    out
}

/// Linux development machines can use the distribution FFmpeg. Struct layouts
/// still come from the headers bindgen reads here, so the generated FFI matches
/// the libraries being linked.
fn pkg_config_ffmpeg() -> Option<FfmpegConfig> {
    const MODULES: &[&str] = &[
        "libavcodec",
        "libavformat",
        "libavutil",
        "libswscale",
        "libswresample",
    ];
    let mut args = vec!["--exists"];
    args.extend_from_slice(MODULES);
    pkg_config_output(&args)?;
    let mut args = vec!["--cflags-only-I"];
    args.extend_from_slice(MODULES);
    let cflags = pkg_config_output(&args).unwrap_or_default();
    let mut args = vec!["--libs-only-L"];
    args.extend_from_slice(MODULES);
    let libs = pkg_config_output(&args).unwrap_or_default();
    let mut include = prefixed_paths(&cflags, 'I');
    let mut lib_search = prefixed_paths(&libs, 'L');
    // pkg-config omits system include/library directories from -I/-L output,
    // but downstream crates still use the ffmpeg_lib metadata for a concrete
    // directory. Ask for the pcfile prefixes when those flags are absent.
    if include.is_empty()
        && let Some(dir) = pkg_config_output(&["--variable=includedir", "libavcodec"])
            .filter(|dir| !dir.is_empty())
    {
        include.push(PathBuf::from(dir));
    }
    if lib_search.is_empty()
        && let Some(dir) =
            pkg_config_output(&["--variable=libdir", "libavcodec"]).filter(|dir| !dir.is_empty())
    {
        lib_search.push(PathBuf::from(dir));
    }
    Some(FfmpegConfig {
        prefix: None,
        include,
        lib_search,
    })
}

fn ffmpeg_config(target_os: &str) -> FfmpegConfig {
    let dir = std::env::var_os("PM_FFMPEG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_ffmpeg_dir(target_os));
    // Rerun once Powermove's build appears (or is rebuilt) at the same path;
    // otherwise a pkg-config fallback chosen earlier stays cached.
    println!(
        "cargo:rerun-if-changed={}",
        dir.join("include/libavcodec/version.h").display()
    );
    if powermove_ffmpeg(&dir, target_os) {
        return FfmpegConfig {
            include: vec![dir.join("include")],
            lib_search: vec![dir.join("lib")],
            prefix: Some(dir),
        };
    }
    if target_os == "linux" {
        if let Some(system) = pkg_config_ffmpeg() {
            println!(
                "cargo:warning=Powermove FFmpeg not found at {}; using system FFmpeg through pkg-config",
                dir.display()
            );
            return system;
        }
    }
    panic!(
        "pm-media needs Powermove's FFmpeg build at {} (PM_FFMPEG_DIR). Build it with \
         engine/third_party/ffmpeg/build.sh and `source engine/env.sh`{}.",
        dir.display(),
        if target_os == "linux" {
            ", or install the libavcodec/libavformat/libavutil/libswscale/libswresample development packages"
        } else {
            ""
        }
    );
}

fn native_dir(manifest: &Path) -> PathBuf {
    let native = manifest.join("native");
    let lock = native.join("sources.lock");
    let script = native.join("build.sh");
    println!("cargo:rerun-if-changed={}", lock.display());
    println!("cargo:rerun-if-changed={}", script.display());
    let mut h = Sha256::new();
    h.update(std::fs::read(&lock).expect("native/sources.lock"));
    h.update(std::fs::read(&script).expect("native/build.sh"));
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").expect("Cargo target arch");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").expect("Cargo target OS");
    let arch = if target_arch == "x86_64" {
        "x86_64"
    } else if target_arch == "aarch64" {
        if target_os == "linux" {
            "aarch64"
        } else {
            "arm64"
        }
    } else {
        panic!("unsupported pm-media target architecture: {target_arch}")
    };
    h.update(arch.as_bytes());
    let stamp: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let cache = if target_os == "linux" {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".cache"))
            .join("powermove-engine/media-native")
    } else {
        home().join("Library/Caches/powermove-engine/media-native")
    };
    let dir = std::env::var_os("PM_MEDIA_NATIVE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| cache.join(format!("out-{}", &stamp[..16])));
    let current = std::fs::read_to_string(dir.join("stamp"))
        .map(|s| s.trim() == stamp)
        .unwrap_or(false);
    if !current {
        println!(
            "cargo:warning=building pm-media native libraries (dav1d, OpenEXRCore, JPEG) into {}",
            dir.display()
        );
        let status = Command::new("bash")
            .arg(&script)
            .env("PM_MEDIA_NATIVE_DIR", &dir)
            .env("PM_MEDIA_NATIVE_ARCH", arch)
            .env(
                "PM_MEDIA_NATIVE_WORK",
                cache.join(format!("work-{}", &stamp[..16])),
            )
            .status()
            .expect("run native/build.sh");
        assert!(
            status.success(),
            "native/build.sh failed; run it by hand to see the log"
        );
        let built = std::fs::read_to_string(dir.join("stamp")).unwrap_or_default();
        assert_eq!(
            built.trim(),
            stamp,
            "native/build.sh wrote a different stamp"
        );
    }
    dir
}

fn bindings(name: &str, header: &str, include: &[&Path], allow: &[&str], out: &Path) {
    let mut b = bindgen::Builder::default()
        .header_contents(&format!("{name}.h"), header)
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .layout_tests(false)
        .derive_default(true)
        .generate_comments(false)
        .size_t_is_usize(true);
    for dir in include {
        b = b.clang_arg(format!("-I{}", dir.display()));
    }
    for pattern in allow {
        b = b
            .allowlist_function(pattern)
            .allowlist_type(pattern)
            .allowlist_var(pattern);
    }
    b.generate()
        .unwrap_or_else(|e| panic!("bindgen {name}: {e}"))
        .write_to_file(out.join(format!("{name}.rs")))
        .expect("write bindings");
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=PM_FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=PM_MEDIA_NATIVE_DIR");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_LIBDIR");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_SYSROOT_DIR");

    // FFmpeg shared libraries. Powermove's build is symlinked into OUT_DIR so
    // `cargo test` and `cargo run` put it on the dynamic library path for this
    // crate and its dependents (cargo only does that for search paths inside
    // the target directory). A system Linux FFmpeg is already in the loader's
    // search path.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").expect("Cargo target OS");
    let ff = ffmpeg_config(&target_os);
    let ff_lib = if let Some(prefix) = &ff.prefix {
        let link_dir = out.join("ffmpeg-lib");
        let _ = std::fs::remove_dir_all(&link_dir);
        std::fs::create_dir_all(&link_dir).unwrap();
        let suffix = if target_os == "macos" {
            ".dylib"
        } else {
            ".so"
        };
        for entry in std::fs::read_dir(prefix.join("lib")).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name.to_string_lossy().contains(suffix) {
                std::os::unix::fs::symlink(entry.path(), link_dir.join(&name)).unwrap();
            }
        }
        vec![link_dir]
    } else {
        ff.lib_search.clone()
    };
    for dir in &ff_lib {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    for lib in ["avformat", "avcodec", "avutil", "swscale"] {
        println!("cargo:rustc-link-lib=dylib={lib}");
    }
    if target_os == "linux" {
        println!("cargo:rustc-link-lib=dylib=swresample");
    }
    // Test and example binaries of this package find Powermove's libraries
    // without the environment too. System FFmpeg needs no rpath.
    if let Some(prefix) = &ff.prefix {
        println!(
            "cargo:rustc-link-arg=-Wl,-rpath,{}",
            prefix.join("lib").display()
        );
        println!("cargo:ffmpeg_lib={}", prefix.join("lib").display());
    } else if let Some(dir) = ff.lib_search.first() {
        println!("cargo:ffmpeg_lib={}", dir.display());
    }
    let ff_inc: Vec<&Path> = ff.include.iter().map(PathBuf::as_path).collect();
    bindings(
        "ffmpeg",
        "#include <libavformat/avformat.h>\n#include <libavcodec/avcodec.h>\n#include <libavutil/avutil.h>\n\
         #include <libavutil/pixdesc.h>\n#include <libavutil/imgutils.h>\n#include <libavutil/buffer.h>\n\
         #include <libavutil/frame.h>\n#include <libavutil/dict.h>\n#include <libavutil/opt.h>\n\
         #include <libavutil/mastering_display_metadata.h>\n#include <libavutil/display.h>\n\
         #include <libavutil/channel_layout.h>\n#include <libavutil/samplefmt.h>\n#include <libavutil/error.h>\n\
         #include <libavutil/log.h>\n#include <libavutil/timecode.h>\n#include <libswscale/swscale.h>\n",
        &ff_inc,
        &[
            "av_.*",
            "avformat_.*",
            "avcodec_.*",
            "avio_.*",
            "AV.*",
            "FF_.*",
            "LIBAV.*",
            "sws_.*",
            "Sws.*",
            "SWS_.*",
        ],
        &out,
    );

    // dav1d and OpenEXRCore, static.
    let native = native_dir(&manifest);
    println!(
        "cargo:rustc-link-search=native={}",
        native.join("lib").display()
    );
    println!("cargo:rustc-link-lib=static=dav1d");
    println!("cargo:rustc-link-lib=static=OpenEXRCore-3_5");
    println!("cargo:rustc-link-lib=static=turbojpeg");
    if target_os == "macos" {
        println!("cargo:rustc-link-lib=dylib=c++");
    } else {
        println!("cargo:rustc-link-lib=dylib=stdc++");
        println!("cargo:rustc-link-lib=dylib=pthread");
    }
    if target_os == "macos"
        && std::env::var("TARGET").is_ok_and(|target| target.starts_with("x86_64-apple-darwin"))
    {
        // OpenEXR's Intel target clones use clang's CPU dispatch helpers.
        // Rust's final link suppresses default C libraries; retain the runtime
        // explicitly rather than leaving hidden RIP-relative symbols to dyld.
        let runtime = Command::new("clang")
            .arg("--print-file-name=libclang_rt.osx.a")
            .output()
            .expect("locate clang's Darwin runtime");
        assert!(runtime.status.success(), "clang runtime lookup failed");
        let runtime = PathBuf::from(
            String::from_utf8(runtime.stdout)
                .expect("clang runtime path")
                .trim(),
        );
        assert!(runtime.is_file(), "clang's Darwin runtime is missing");
        println!(
            "cargo:rustc-link-search=native={}",
            runtime.parent().unwrap().display()
        );
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
    }

    let inc = native.join("include");
    bindings(
        "dav1d",
        "#include <dav1d/dav1d.h>\n",
        &[&inc],
        &["dav1d_.*", "Dav1d.*", "DAV1D_.*"],
        &out,
    );
    bindings(
        "openexr",
        "#include <openexr/openexr.h>\n",
        &[&inc, &inc.join("openexr")],
        &["exr_.*", "EXR_.*", "_priv_exr.*"],
        &out,
    );

    bindings(
        "turbojpeg",
        "#include <stddef.h>\n#include <turbojpeg/turbojpeg.h>\n",
        &[&inc],
        &["tj.*", "TJ.*"],
        &out,
    );

    if target_os == "macos" {
        for fw in [
            "CoreFoundation",
            "CoreMedia",
            "CoreVideo",
            "VideoToolbox",
            "ImageIO",
            "CoreGraphics",
        ] {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
    }
}
