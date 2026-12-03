// Links Open Image Denoise when the `oidn` feature is on.
fn main() {
    println!("cargo:rerun-if-env-changed=OIDN_DIR");
    if std::env::var_os("CARGO_FEATURE_METALFX").is_some() && std::env::var("CARGO_CFG_TARGET_OS").as_deref()==Ok("macos") {
        let out=std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        println!("cargo:rerun-if-changed=native/metalfx.mm");
        println!("cargo:rerun-if-changed=native/surface-message.h");
        assert!(std::process::Command::new("xcrun").args(["clang++","-std=c++17","-fobjc-arc","-mmacosx-version-min=13.0","-O2","-c","native/metalfx.mm","-o"]).arg(out.join("metalfx.o")).status().unwrap().success(),"MetalFX bridge compile failed");
        assert!(std::process::Command::new("ar").arg("rcs").arg(out.join("libstudio_metalfx.a")).arg(out.join("metalfx.o")).status().unwrap().success());
        println!("cargo:rustc-link-search=native={}",out.display());println!("cargo:rustc-link-lib=static=studio_metalfx");
        for framework in ["Foundation","Metal","MetalFX","IOSurface"] {println!("cargo:rustc-link-lib=framework={framework}");}
        println!("cargo:rustc-link-lib=c++");
        // `@available(macOS 26.0, *)` references `___isPlatformVersionAtLeast` from clang_rt.osx;
        // LTO / stripped builds don't always inherit it transitively from other crates.
        if let Ok(out) = std::process::Command::new("xcrun").args(["clang","--print-resource-dir"]).output()
            && out.status.success()
        {
            let rt = std::path::PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()).join("lib/darwin");
            if rt.join("libclang_rt.osx.a").is_file() {
                println!("cargo:rustc-link-search=native={}", rt.display());
                println!("cargo:rustc-link-lib=static=clang_rt.osx");
            }
        }
    }
    if std::env::var_os("CARGO_FEATURE_OIDN").is_none() {
        return;
    }
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let dir = std::env::var("OIDN_DIR").unwrap_or_else(|_| {
        if target_os == "macos" {
            "/opt/homebrew/opt/open-image-denoise".into()
        } else if std::path::Path::new("/usr/local/lib/libOpenImageDenoise.so").is_file()
            || std::path::Path::new("/usr/local/lib64/libOpenImageDenoise.so").is_file()
        {
            "/usr/local".into()
        } else {
            "/usr".into()
        }
    });
    let root = std::path::Path::new(&dir);
    let arch_lib = root.join("lib").join(format!("{}-linux-gnu", std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default()));
    let libdir = if target_os == "linux" && arch_lib.join("libOpenImageDenoise.so").is_file() {
        arch_lib
    } else if target_os == "linux" && root.join("lib64/libOpenImageDenoise.so").is_file() {
        root.join("lib64")
    } else {
        root.join("lib")
    };
    println!("cargo:rustc-link-search=native={}", libdir.display());
    println!("cargo:rustc-link-lib=dylib=OpenImageDenoise");
    // Find the library at run time without platform-specific loader environments.
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", libdir.display());
}
