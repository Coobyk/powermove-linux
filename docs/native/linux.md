# Linux developer build

Powermove's native app (`powermove-native`) builds and runs on Linux x86_64
(Ubuntu 22.04 and 24.04 are the tested distributions). This is a developer
build; Linux releases are not published.

## Quick start

```sh
apps/native/scripts/linux-deps.sh          # once: apt packages, bun 1.3.14, Rust 1.96.1
apps/native/scripts/linux-build.sh         # FFmpeg (first run), JS deps, app + helpers
apps/native/scripts/linux-run.sh --smoke   # opens and quits one editor window; exits 0
apps/native/scripts/linux-run.sh --profile "$HOME/Powermove Dev"
```

`linux-deps.sh --check` reports what is missing without installing anything.
`linux-build.sh --release` builds the release profile; run it with
`PM_BUILD_PROFILE=release apps/native/scripts/linux-run.sh ...`.
Debug builds refuse to start without `--profile <folder>` (or `PM_NATIVE_PROFILE`)
so they never open your real library; `--smoke` needs no profile.

## What the scripts do

| Script | Does |
|---|---|
| `apps/native/scripts/linux-deps.sh` | Installs the Ubuntu packages below, bun at the version in `package.json`, and the toolchain in `rust-toolchain.toml`. |
| `apps/native/scripts/linux-build.sh` | Sources `engine/env.sh`, builds FFmpeg into `$PM_FFMPEG_DIR` if missing, installs JS dependencies, then builds `powermove-native`, `pm-store-helper` and `pm-glsl-compiler` into one `CARGO_TARGET_DIR` (default `<repo>/target`). |
| `apps/native/scripts/linux-run.sh` | Checks all three binaries exist, puts `$PM_FFMPEG_DIR/lib` on `LD_LIBRARY_PATH`, and runs `$CARGO_TARGET_DIR/<profile>/powermove-native`. |
| `apps/native/scripts/bundle-dev.sh <binary> <out>` | On Linux, writes the development AppDir `<out>/Powermove` (below). |
| `apps/native/packaging/linux/package-linux.sh` | Assembles the relocatable AppDir, as a `.tar.gz` (default) or a directory (`--dir`). |

The equivalent manual commands:

```sh
source engine/env.sh                     # rustup and ~/.bun/bin on PATH, PM_FFMPEG_DIR
export CARGO_TARGET_DIR="$PWD/target"    # one target dir: helpers land beside the app
PM_FFMPEG_OUT="$PM_FFMPEG_DIR" engine/third_party/ffmpeg/build.sh
bun install --frozen-lockfile
for d in v4 compat remote-dom; do (cd "apps/native/js/$d" && bun install --no-save); done
(cd apps/native && cargo build --locked -p pm-native-app --bin powermove-native)
(cd apps/native && cargo build --locked -p pm-runtime-v8 --bin pm-store-helper)
(cd engine && cargo build --locked -p pm-glsl --bin pm-glsl-compiler)
LD_LIBRARY_PATH="$PM_FFMPEG_DIR/lib" "$CARGO_TARGET_DIR/debug/powermove-native" --smoke
```

`bun` must be on `PATH` for `cargo build` (build scripts bundle the built-in
panels with it); `cargo check` does not need it. On Linux `pm-store-helper` builds
without `--features macos-sandbox`: V8 comes from the upstream prebuilt archive
(`RUSTY_V8_ARCHIVE` is not needed) and `V8_FROM_SOURCE` is refused.

## Ubuntu packages

`linux-deps.sh` installs (with `apt-get install --no-install-recommends`):

- build: `build-essential clang libclang-dev pkg-config cmake ninja-build python3 git curl unzip xz-utils`
- FFmpeg build: `nasm autoconf automake libtool libva-dev`
- GPUI windowing and text: `libx11-dev libx11-xcb-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libfontconfig1-dev libfreetype-dev libzstd-dev libssl-dev`
- GPU: `libvulkan-dev mesa-vulkan-drivers vulkan-tools`
- audio: `libasound2-dev`
- bundling: `patchelf`

Ubuntu 22.04's system FFmpeg (4.4) is too old for `pm-media`; the build uses
Powermove's pinned LGPL FFmpeg instead. Its first build takes about 10 minutes
on 8 cores.

## Helpers

The app starts two helper executables by path, from the directory of its own
executable (`std::env::current_exe()`):

- `pm-glsl-compiler` compiles effect shaders. Without it no effect draws.
  `POWERMOVE_GLSL_COMPILER=<path>` overrides the location.
- `pm-store-helper` runs Store extensions in a separate process.

`linux-build.sh` builds both into the same `$CARGO_TARGET_DIR/<profile>/` as
`powermove-native` (the `apps/native` and `engine` workspaces share the target
directory), and `package-linux.sh` refuses to bundle without them.

## FFmpeg at run time

Powermove's FFmpeg build lives in `$PM_FFMPEG_DIR`
(default `${XDG_CACHE_HOME:-~/.cache}/powermove-engine/ffmpeg/out`, set by
`engine/env.sh`): `lib/libav*.so.N`, `lib/libsw*.so.N` (runpath `$ORIGIN`) and
`bin/ffmpeg`, `bin/ffprobe` (runpath `$ORIGIN/../lib`).

- `powermove-native` links the libraries but has no runpath to them, so a binary
  run from the target directory needs `LD_LIBRARY_PATH=$PM_FFMPEG_DIR/lib`
  (`linux-run.sh` sets it).
- The app runs the `ffmpeg`/`ffprobe` executables from `POWERMOVE_FFMPEG`'s
  directory, then `$PM_FFMPEG_DIR/bin`, then beside its own executable.
- In the AppDir, `ffmpeg`, `ffprobe` and the libraries sit in `usr/bin` and
  `usr/lib`, and `powermove-native`'s runpath is set to `$ORIGIN/../lib`, so it
  needs neither variable.

## Development AppDir

```sh
apps/native/scripts/bundle-dev.sh "$CARGO_TARGET_DIR/debug/powermove-native" build/dev
build/dev/Powermove/AppRun --profile "$HOME/Powermove Dev"
```

```
build/dev/Powermove/
  AppRun                     sets LD_LIBRARY_PATH and PATH, runs usr/bin/powermove-native
  usr/bin/                   powermove-native, pm-store-helper, pm-glsl-compiler, ffmpeg, ffprobe
  usr/lib/                   Powermove's FFmpeg shared libraries
  usr/Info.plist             development marker (PMRequireProfile): runs only with --profile
  usr/Resources/             notification sound, Credits.rtf, icon licences, transcribe/
  usr/share/licenses/ffmpeg/ NOTICE.txt, manifest.json, component licences
  usr/share/{applications,metainfo,icons}/, powermove.desktop, powermove.png
```

`usr/Resources` and `usr/Info.plist` mirror `Powermove.app/Contents/` because the
app looks for them relative to its executable (`<exe>/../Resources`,
`<exe>/../Info.plist`). FFmpeg is staged through
`engine/third_party/ffmpeg/package.sh`, which verifies the build (licence,
linkage, checksums) first. The speech-to-text runtime goes into
`usr/Resources/transcribe` (see Speech to text below); `--no-transcribe`
leaves it out.

Without `--dir`, `package-linux.sh --native <binary>` writes
`dist/powermove-<version>-linux-<arch>.tar.gz` with the same tree and no
development marker. It is not signed or published.

## Speech to text

Generate Captions runs transcribe.cpp 0.3.1 (header `57b1af43650f195d`, the
version `crates/transcribe/src/runtime.rs` binds) and the wav2vec2 word
aligner locally, as on macOS. The models download from Settings ›
Transcription into the same store, resumable and SHA-256 checked.

- **Runtime.** `packaging/linux/transcribe-runtime.json` pins the project's own
  Linux release archives by SHA-256: `x86_64-cpu-vulkan`, `aarch64-cpu-vulkan`
  and `x86_64-cuda`. `scripts/linux-transcribe-runtime.sh <dest> [lane]`
  downloads one, checks the digest, unpacks it and checks its
  `contract.json` against the pinned version and header. `linux-build.sh`
  fetches `cpu-vulkan` into `$PM_TRANSCRIBE_RUNTIME` (default
  `~/.cache/powermove-engine/transcribe/0.3.1-cpu-vulkan`, `--skip-transcribe`
  to skip), `linux-run.sh` passes it to the app, and `package-linux.sh` bundles
  it by default (`--transcribe DIR`, `--transcribe-lane cuda`, `--no-transcribe`).
- **Where the app looks.** `<exe>/../Resources/transcribe`, then
  `PM_TRANSCRIBE_RUNTIME`, then an installed runtime: beside the binary,
  `<prefix>/lib[/powermove]`, `LD_LIBRARY_PATH`, `~/.local/share/powermove`,
  `/usr/local/lib/powermove`, `/usr/lib/powermove`, `/opt/powermove/lib`
  (each also with a `transcribe/` subfolder).
- **CPU and GPU.** The `cpu-vulkan` runtime picks its CPU kernels at load time
  (SSE4.2 up to AVX-512/Zen 4; Armv8.0 up to Armv9.2) and uses a Vulkan GPU
  when one initialises; a missing loader or driver just leaves the CPU. The
  `cuda` lane also needs the CUDA 12 runtime (`libcudart.so.12`,
  `libcublas.so.12`, `libcublasLt.so.12`) and an NVIDIA driver; without them
  its CUDA module is skipped and it runs on Vulkan or the CPU with the generic
  (baseline x86-64) CPU kernels. `package-linux.sh --transcribe-cuda` bundles
  it in `usr/Resources/transcribe-cuda` beside the default runtime, and the
  app loads it only when the driver and those libraries load (searched in
  `PM_CUDA_LIBRARY_PATH`, the runtime folder, `/usr/local/cuda*/lib64`, then
  the loader path, and loaded globally so ggml's CUDA module resolves them);
  otherwise it takes the `cpu-vulkan` runtime and logs why.
  `PM_TRANSCRIBE_BACKEND=cpu|vulkan|cuda|cpu-accel` asks for one backend; one
  that doesn't initialise falls back to auto.
- **Aligner.** macOS multiplies with Accelerate; Linux uses the
  `matrixmultiply` packed SIMD (AVX/FMA, NEON) kernels with rows split across
  up to eight cores. Each row is summed the same way however the rows are
  split, so streamed and whole-file emissions match bit for bit. On an 8-core
  x86_64 VM, 9.9 s of speech aligns in 1.5 s (the old scalar loops took 39 s).
- **Checks.** `cargo test -p pm-transcribe --lib` is deterministic. With a
  runtime and models, `tests/speech.rs` and `tests/aligned.rs`
  (`--ignored`) speak with espeak-ng and resample with ffmpeg on Linux
  (`/usr/bin/say` on macOS).

## GPU acceleration

- The interface (GPUI) and the engine both render with wgpu on **Vulkan**; there
  is no OpenGL fallback in the engine. Check the driver with `vulkaninfo --summary`.
  NVIDIA needs the proprietary driver's Vulkan ICD; AMD and Intel use Mesa
  (`mesa-vulkan-drivers`). Without a GPU, Mesa's llvmpipe software Vulkan
  works but is slow.
- GPUI uses Wayland when `WAYLAND_DISPLAY` is set, else X11 (`DISPLAY`). Run with
  `WAYLAND_DISPLAY= ` to force X11 (XWayland).
- On hybrid systems GPUI picks the adapter the compositor renders on, then
  discrete over integrated. `ZED_DEVICE_ID=<4-hex-digit PCI device id>` (from
  `lspci -nn`) forces one.
- `GPUI_X11_SCALE_FACTOR` overrides the X11 scale factor.
- The FFmpeg build enables VAAPI when `libva-dev` is installed; `ffmpeg -hwaccels`
  lists it. The engine's decoder does not use VAAPI yet; decode is in software.
