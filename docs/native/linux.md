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
linkage, checksums) first. The speech-to-text runtime is copied into
`usr/Resources/transcribe` when `PM_TRANSCRIBE_RUNTIME` points at one.

Without `--dir`, `package-linux.sh --native <binary>` writes
`dist/powermove-<version>-linux-<arch>.tar.gz` with the same tree and no
development marker. It is not signed or published.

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

## Desktop integration

These are the Linux counterparts of what macOS gets from LaunchServices, the
Keychain, NSSound and UNUserNotificationCenter.

- **`powermove://` links** (Google sign-in returns as
  `powermove://auth?state=…&token=…`). The packaged `powermove.desktop` runs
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
