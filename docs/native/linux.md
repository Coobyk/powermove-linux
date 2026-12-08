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
- extension pages: `libwebkit2gtk-4.1-dev bubblewrap xdg-dbus-proxy`
- bundling: `patchelf`
- run time: `ffmpeg` (software H.264/HEVC export), `tesseract-ocr tesseract-ocr-eng`
  (text in frames: burned-in captions read back from an export, and text boxes
  for overlay placement, run the `tesseract` command; see "Text in frames")

Ubuntu 22.04's system FFmpeg (4.4) is too old for `pm-media`; the build uses
Powermove's pinned LGPL FFmpeg instead. Its first build takes about 10 minutes
on 8 cores.

## Helpers

The app starts two helper executables by path, from the directory of its own
executable (`std::env::current_exe()`):

- `pm-glsl-compiler` compiles effect shaders. Without it no effect draws.
  `POWERMOVE_GLSL_COMPILER=<path>` overrides the location.
- `pm-store-helper` runs Store extensions in a separate process.

Extension panels and pages render with the system WebKitGTK 4.1
(`libwebkit2gtk-4.1-0`, sandboxed with `bubblewrap` and `xdg-dbus-proxy`);
`linux-deps.sh` installs the development packages. Without a working
`bwrap --unshare-all` the pages run unsandboxed; `PM_WEBKIT_SANDBOX=0|1`
overrides the probe. The runtime contract (scale, channel, captures, input and
web process ends) is in `compat-host.md` (Linux runtime interface).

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
- In a bundle, `ffmpeg`, `ffprobe` and the libraries sit in `usr/bin` and
  `usr/lib`, and `powermove-native`'s runpath is set to `$ORIGIN/../lib`, so it
  needs neither variable.
- NVENC is compiled into this FFmpeg, but `libnvidia-encode.so.1` comes from the
  installed NVIDIA driver and is loaded at encode time; it is never bundled.
- The bundled FFmpeg is LGPL and has no libx264/libx265. Software H.264/HEVC
  export uses a system `ffmpeg` from `PATH` when it has them.

## Bundles

`apps/native/packaging/linux/package-linux.sh` assembles an AppDir from a built
`powermove-native`. Nothing in it signs, uploads, tags or publishes.

```sh
# development AppDir (runs only with --profile)
apps/native/scripts/bundle-dev.sh "$CARGO_TARGET_DIR/debug/powermove-native" build/dev
build/dev/Powermove/AppRun --profile "$HOME/Powermove Dev"

# local release artifacts in dist/
apps/native/packaging/linux/package-linux.sh \
  --native "$CARGO_TARGET_DIR/release/powermove-native" --strip --smoke [--appimage]
```

| Output | Written when |
|---|---|
| `powermove-<version>-linux-<arch>.tar.gz` | always (without `--dir`) |
| `Powermove-<version>-<arch>.AppImage` | `--appimage`; needs `appimagetool` on `PATH` or in `$APPIMAGETOOL` |
| `powermove-<version>-linux-<arch>-symbols.tar.gz` | `--strip`; the debug symbols of the stripped executables |
| `SHA256SUMS` | always; check with `sha256sum -c SHA256SUMS` |

The artifacts are unsigned local builds (`signed=no` in `build-info`). The
tarball is reproducible for the same inputs when `SOURCE_DATE_EPOCH` is set.

```
Powermove/
  AppRun                     runs usr/bin/powermove-native; --pm-* commands below
  com.trypowermove.Powermove.{desktop,png}, .DirIcon
  usr/bin/                   powermove-native, pm-store-helper, pm-glsl-compiler, ffmpeg, ffprobe
  usr/lib/                   Powermove's FFmpeg shared libraries, other bundled libraries
  usr/Info.plist             --dev only: development marker (PMRequireProfile)
  usr/Resources/             notification sound, Credits.rtf, icon licences, transcribe/,
                             vision/, claude/bin/claude and codex/ when given
  usr/libexec/powermove/     desktop-integration, doctor
  usr/share/licenses/ffmpeg/ NOTICE.txt, manifest.json, component licences
  usr/share/                 applications, metainfo, mime/packages, icons/hicolor,
                             powermove/build-info
```

- `usr/Resources` and `usr/Info.plist` mirror `Powermove.app/Contents/` because
  the app looks for them relative to its executable (`<exe>/../Resources`,
  `<exe>/../Info.plist`).
- `AppRun` sets neither `LD_LIBRARY_PATH` nor `PATH`. Executables carry the
  runpath `$ORIGIN/../lib` and libraries `$ORIGIN`, so the tree runs from any
  directory and the programs it starts (file dialogs, agents) see an unchanged
  environment. Packaging fails without `patchelf`.
- FFmpeg is staged through `engine/third_party/ffmpeg/package.sh`, which
  verifies the build (licence, linkage, checksums) first.
- The pinned speech-to-text runtime goes into `usr/Resources/transcribe` by
  default (see Speech to text below); `--no-transcribe` leaves it out.
  `--claude-runtime FILE` and `--codex-vendor DIR` pre-bundle agent runtimes; otherwise they download on
  first sign-in, as on macOS.
- App and document icons come from the macOS `icon.icns` and `document.icns`.
  The 16, 24 and 48 px sizes need Python's Pillow at packaging time.
- Every bundle is checked by `apps/native/scripts/audit-linux-bundle.py`
  (helpers, runpaths, library resolution with no `LD_LIBRARY_PATH`, desktop
  files, icons, development marker). `--smoke` also runs `AppRun --smoke` from
  the staged tree.

### Commands of a bundle

| Command | Effect |
|---|---|
| `AppRun [project.pmv]` | starts Powermove |
| `AppRun --pm-doctor` | checks this machine: libraries, glibc, Vulkan, display, encoders (NVENC, VAAPI, software), dialogs, keyring. Exits non-zero only when the app cannot start |
| `AppRun --pm-desktop-install` | adds the menu entry, the `.pmv` file type, icons and a `powermove` command for the current user (`~/.local/share`, `~/.local/bin`) |
| `AppRun --pm-desktop-uninstall` | removes them |
| `AppRun --pm-cli ...` | runs the bundled `pm-cli`, when the bundle has one |

The AppImage takes the same arguments. Run the install command again after
moving the bundle: the menu entry holds its absolute path. An AppImage needs
FUSE 2 (`libfuse2`), or `--appimage-extract-and-run`.

### What a bundle needs from the machine

A bundle carries Powermove's FFmpeg and nothing else from the build machine.
The host supplies (Ubuntu package names):

- glibc at least as new as the build machine's (`glibc_min` in
  `usr/share/powermove/build-info`). Build on the oldest distribution you support.
- a Vulkan driver: NVIDIA's proprietary driver, or `mesa-vulkan-drivers`
- linked libraries (the packaging audit prints the exact list): `libxcb1`,
  `libxcb-xkb1`, `libxkbcommon0`, `libxkbcommon-x11-0`, `libasound2`,
  `libfontconfig1`, `libfreetype6`, `libstdc++6`, `zlib1g`
- `libwebkit2gtk-4.1-0` (with GTK 3) when the app is built with WebKitGTK
  extension panels (`webview=` in `build-info`). It is required to start and is
  never bundled: WebKitGTK starts its page processes by absolute path, so a
  copy inside a bundle or AppImage cannot work. Ubuntu 22.04 and later and
  Debian 12 and later ship it.
- `bubblewrap` and `xdg-dbus-proxy`, with unprivileged user namespaces
  allowed, for WebKit's page sandbox. Without them (or with
  `PM_WEBKIT_SANDBOX=0`) extension pages run unsandboxed
- `libwayland-client0` on Wayland (loaded at run time)
- `libva2`, `libva-drm2`, `libdrm2` when the FFmpeg build had VAAPI enabled
- file dialogs: `zenity` or `kdialog`
- `xdg-utils`; `xclip` (X11) or `wl-clipboard` (Wayland); `libnotify-bin` for
  notifications; `libsecret-tools` and a Secret Service keyring to remember sign-in
- `tesseract-ocr` and `tesseract-ocr-eng` for text in frames (see below)
- optional: NVIDIA's `libnvidia-encode1` for NVENC export, system `ffmpeg` with
  libx264/libx265 for software H.264/HEVC export

`AppRun --pm-doctor` reports which of these are missing.

## Text in frames

macOS reads text in frames with Vision. Off macOS, `pm-ocr` runs Tesseract
(4.1 or newer, English data) as the `tesseract` command, found on `PATH` or at
`PM_TESSERACT`. It reads burned-in captions back from an export (the captions
check, `captions_seen.rs` and `verified.rs`) and finds text boxes that overlays
and framing keep clear of (`overlays.rs`, `faces.rs`).

Each frame is read as two black-on-white pages, its light ink and its dark ink,
keeping only shapes with a sharp edge, so outlined, shadowed, boxed and plain
captions read over moving footage and footage itself reads as nothing. A read
that takes over 30 s is stopped. Boxes are `[x0, y0, x1, y1]` top-left fractions,
as on macOS.

Without Tesseract or its English data, nothing is found, `pm-ocr` says why once
on stderr, and an export's captions are reported as not checked (`why` in the
captions result) instead of as missing. `AppRun --pm-doctor` checks both.

`cargo test -p pm-ocr` renders every caption preset over deterministic footage,
a title and a tag, blank footage, and captions burned into an encoded video
(system `ffmpeg`), and reads them back through the installed Tesseract. Tests
skip when Tesseract is missing unless `PM_OCR_REQUIRE=1`.

## Face and body detection

macOS uses Vision. Off macOS, `pm-vision` runs two ONNX models in process
through tract: YuNet for faces (MIT) and NanoDet-Plus people, cut to head and
shoulders, for upper bodies (Apache-2.0). Boxes are the same `[x0, y0, x1, y1]`
top-left fractions and go through the same merge in `faces.rs`; text boxes still
come from Tesseract. Provenance and hashes are in `apps/native/crates/vision/MODELS.md`.

Models are looked up in `PM_VISION_MODELS`, `<exe>/../Resources/vision`,
`<exe>/../share/powermove/vision` and `$XDG_CACHE_HOME/powermove/vision`
(default `~/.cache/powermove/vision`). A missing one is fetched once with curl
into the cache and checked against its SHA-256; `PM_VISION_DOWNLOAD=0` stops
that. `apps/native/scripts/linux-vision-models.sh [dir]` prefetches both, and
`package-linux.sh` stages verified cached copies into `usr/Resources/vision`.
Without a model a detector finds nothing and says why once on stderr, as
macOS does when Vision fails.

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
  lists it.

### Hardware video decode

Decode is in software unless `PM_MEDIA_HWDEC` is set: `auto` (or `1`) tries
CUDA/NVDEC, then VAAPI; `cuda`/`nvdec` or `vaapi` picks one. Decoded GPU frames
are copied back to system memory (into a reused page-locked buffer on CUDA;
`PM_MEDIA_HWDEC_PIN=0` turns that off) and enter the same frame pool as
software frames. There is no zero-copy GPU import yet.

A stream falls back to software, with no visible difference, when:

- it has alpha: the hardware decoders only produce the base layer;
- the device refuses its size or profile. NVDEC needs a coded size of at least
  144x144 for HEVC, so the 160x90 `engine/fixtures/hevc.{mp4,mov}` decode in
  software (`Video height 96 not within range from 144 to 8192`);
- no device opens. On an NVIDIA-only machine `/dev/dri/renderD128` exists but
  libva has no driver for it, so `vaapi` fails to initialise and is skipped.
  VAAPI export (`PM_EXPORT_VAAPI=0` disables its probe) is skipped the same way.

Measured on a Tesla T4 (driver 580) against software decode on the same 8-vCPU
VM, 300 frames sequential and 20 random seeks
(`engine/crates/pm-media/examples/hwdec_bench.rs`):

| Clip | Software fps | CUDA fps | Seek p50 sw / CUDA | Copy-back + convert per frame |
|---|---|---|---|---|
| H.264 1080p | 640 | 527 | 38 / 31 ms | 0.6 + 0.9 ms |
| H.264 4K | 116 | 124 | 186 / 141 ms | 2.4 + 4.1 ms |
| HEVC 1080p | 249 | 571 | 89 / 18 ms | 0.6 + 0.9 ms |
| HEVC 4K | 61 | 115 | 228 / 81 ms | 2.4 + 3.7 ms |
| HEVC 4K 10-bit | 51 | 67 | 317 / 149 ms | 4.6 + 6.9 ms |

The first CUDA session in a process pays 170–300 ms to create the device; each
later decoder takes 50–170 ms to its first frame (software: 15–190 ms).
Closing an NVDEC decoder takes about 200 ms in the driver, so it is done on a
background thread.

Hardware decode stays opt-in: it loses on 1080p H.264, the most common
source, every process pays the device warm-up, and the copy-back means the GPU
saves CPU time only on HEVC. A per-codec default (HEVC on NVDEC) is the
candidate once frames can stay on the GPU.

## Desktop integration

These are the Linux counterparts of what macOS gets from LaunchServices, the
Keychain, NSSound and UNUserNotificationCenter.

- **`powermove://` links** (Google sign-in returns as
  `powermove://auth?state=…&token=…`). The packaged `com.trypowermove.Powermove.desktop` runs
  `powermove-native %U` and lists `x-scheme-handler/powermove` in `MimeType`.
  Any other package (Flatpak, deb, AppImage integration) needs the same two
  lines in its desktop entry. If no handler is registered, a release build or
  AppImage registers itself at launch, before onboarding, so sign-in can
  return. Debug builds do this only with `PM_NATIVE_REGISTER_SCHEME=1`. It writes a hidden
  `~/.local/share/applications/com.trypowermove.Powermove-url-handler.desktop`
  and runs `xdg-mime default`. The entry starts `$APPIMAGE`, the AppDir's
  `AppRun`, or the executable, and passes `PM_NATIVE_PROFILE` when the app runs
  on an override profile. The app never replaces a handler that belongs to an
  installed package. Flatpak and Snap builds leave registration to their
  manifest.
- **Single instance per profile.** When a launch carries links (`powermove:` or
  `file://` arguments), it first connects to
  `$XDG_RUNTIME_DIR/powermove/<profile hash>.sock`. If that socket is
  owner-only and a same-UID peer is listening, the launch hands over its links
  and the desktop's activation token (`XDG_ACTIVATION_TOKEN` or
  `DESKTOP_STARTUP_ID`), then exits. The running instance opens the links
  through `entry::receive` and raises a window. A launch with no links still
  starts a separate instance, as before. When nothing is listening, the launch
  becomes the listener and opens its own links.
- **Secrets.** The account session and provider keys use the Secret Service
  through `oo7` (GNOME Keyring, KWallet, KeePassXC, or the secret portal when
  sandboxed). Items are keyed by `application`, `profile`, `service` and
  `account`. An item left by an earlier build in the profile's owner-only
  `cloud/secrets/` file moves into the keyring on first read, and the file is
  deleted. If no keyring answers, the file remains the store and the Error Log
  notes it once. Set `PM_NATIVE_SECRET_STORE=file` to use only the file, for
  example on headless hosts.
- **Notifications** use the freedesktop notification service over D-Bus
  (`notify-rust`) and play the bundled `little-victory-deep.wav`. Clicking a
  notification (its default action) raises the thread's window with the Agent
  open. A notice is shown only when no Powermove window has focus or the Agent
  is hidden, which is macOS's frontmost rule.
- **First run.** Linux has no native Metal stage yet. Onboarding opens Welcome
  with its intro film, and the onboarding chime plays through the default
  output device (pm-audio/cpal). The chime is silent when the desktop's
  `enable-animations` setting is off, Linux's closest equivalent to macOS's
  Reduce Motion. Help › Replay Intro (`--replay-onboarding 1`) opens the same
  intro, with a Done button that closes it.

## Quick Look, Sample from Screen and Appearance

These stand in for AppKit services Linux has no cross-desktop equivalent of.

- **Quick Look** (Space on the Project selection, a click on an attachment)
  opens an in-app preview window (`pm_shell::quick_look_*`) instead of
  `QLPreviewPanel`. It keeps the panel's behaviour: missing files are left
  out, items keep the selection's order and the Project's names, the pressed
  item is current, the arrow keys move between items and stop at the ends,
  Space or Escape closes it, a click on the item showing closes it and a click
  on a sibling jumps to it. Pictures and text files (the first 256 KB) draw in
  place. Video, audio, PDF and other files show their kind and size; the
  window's Open button hands any file to the desktop's default application.
  Differences from macOS: no playback, page rendering or third-party Quick
  Look generators, no full-screen or zoom, and the window is an ordinary
  top-level window, not a floating panel.
- **Sample from Screen** asks the XDG desktop portal
  (`org.freedesktop.portal.Screenshot.PickColor`) for a colour, which GNOME and
  KDE portals show as their own loupe. Without a portal it runs
  the first of `hyprpicker`, `xcolor` or `gpick` found on `PATH`. Escape (or
  no picker at all) returns no colour, as cancelling `NSColorSampler` does.
  The loupe's look and magnification are the desktop's.
- **Appearance** (Settings › General › Appearance): GPUI's Linux platform has
  no per-application appearance, so Light and Dark are held by the shell and
  override the desktop's colour scheme wherever a window's appearance becomes
  a scheme. Changing it restyles every open editor and the Settings window at
  once. Match System clears it and follows the desktop live again. Window
  decorations drawn by the desktop (server-side title bars) and native file
  dialogs keep the desktop's own scheme.
