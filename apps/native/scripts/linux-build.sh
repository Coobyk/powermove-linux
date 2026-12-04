#!/bin/bash
# Builds a Linux developer powermove-native with both helpers beside it.
#   apps/native/scripts/linux-build.sh [--release] [--skip-ffmpeg] [--skip-js] [--skip-transcribe]
# Uses one CARGO_TARGET_DIR (default <repo>/target) for the apps/native and
# engine workspaces, so pm-store-helper and pm-glsl-compiler land next to
# powermove-native in $CARGO_TARGET_DIR/<debug|release>/ (both are started by
# path beside the app). Builds Powermove's FFmpeg into $PM_FFMPEG_DIR first if
# it is missing, fetches the pinned speech-to-text runtime into
# $PM_TRANSCRIBE_RUNTIME (linux-transcribe-runtime.sh), and installs the
# JavaScript dependencies the build bundles.
# Run apps/native/scripts/linux-deps.sh once beforehand.
set -euo pipefail
[ "$(uname -s)" = Linux ] || { echo "linux-build.sh: Linux only (see README for macOS)" >&2; exit 1; }
repo=$(cd "$(dirname "$0")/../../.." && pwd)
profile=debug cargo_profile=() skip_ffmpeg=0 skip_js=0 skip_transcribe=0
for arg in "$@"; do
  case $arg in
    --release) profile=release cargo_profile=(--release) ;;
    --skip-ffmpeg) skip_ffmpeg=1 ;;
    --skip-js) skip_js=1 ;;
    --skip-transcribe) skip_transcribe=1 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "linux-build.sh: unknown argument $arg" >&2; exit 2 ;;
  esac
done
# shellcheck source=../../../engine/env.sh
source "$repo/engine/env.sh"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo/target}"
"$repo/apps/native/scripts/linux-deps.sh" --check || {
  echo "linux-build.sh: run apps/native/scripts/linux-deps.sh first" >&2; exit 1; }

if ! compgen -G "$PM_FFMPEG_DIR/lib/libavcodec.so.*" >/dev/null; then
  [ $skip_ffmpeg = 1 ] && { echo "linux-build.sh: no FFmpeg at $PM_FFMPEG_DIR" >&2; exit 1; }
  echo "==> FFmpeg (pinned LGPL build) -> $PM_FFMPEG_DIR"
  PM_FFMPEG_OUT="$PM_FFMPEG_DIR" "$repo/engine/third_party/ffmpeg/build.sh"
fi

if [ $skip_transcribe = 0 ]; then
  echo "==> transcribe.cpp runtime -> $PM_TRANSCRIBE_RUNTIME"
  "$repo/apps/native/scripts/linux-transcribe-runtime.sh" "$PM_TRANSCRIBE_RUNTIME" >/dev/null
fi

if [ $skip_js = 0 ]; then
  echo "==> JavaScript dependencies"
  (cd "$repo" && bun install --frozen-lockfile)
  # Some js lockfiles are newer than bun 1.3.14 writes; install without rewriting them.
  for d in v4 compat remote-dom; do
    (cd "$repo/apps/native/js/$d" && { bun install --frozen-lockfile >/dev/null 2>&1 || bun install --no-save; })
  done
fi

# rusty_v8 publishes no Linux binding or archive for the V8 sandbox, so a
# Linux feature set that enables it fails in v8's build script with a 404 on
# a clean target directory (a warm one hides it). Refuse before compiling.
if (cd "$repo/apps/native" && cargo tree --locked -p pm-native-app -e features,normal,build -i v8 2>/dev/null) | grep -q 'v8_enable_sandbox'; then
  echo "linux-build.sh: a Linux dependency enables v8/v8_enable_sandbox (pm-runtime-v8 'macos-sandbox')." >&2
  echo "  Keep that feature under [target.'cfg(target_os = \"macos\")'.dependencies]:" >&2
  (cd "$repo/apps/native" && cargo tree --locked -p pm-native-app -e features,normal,build -i v8 | grep -B2 -A6 'v8_enable_sandbox' | head -20) >&2
  exit 1
fi

echo "==> powermove-native ($profile)"
(cd "$repo/apps/native" && cargo build --locked "${cargo_profile[@]}" -p pm-native-app --bin powermove-native)
# Linux V8 comes from upstream prebuilt archives; macos-sandbox is macOS-only.
echo "==> pm-store-helper ($profile)"
(cd "$repo/apps/native" && cargo build --locked "${cargo_profile[@]}" -p pm-runtime-v8 --bin pm-store-helper)
echo "==> pm-glsl-compiler ($profile)"
(cd "$repo/engine" && cargo build --locked "${cargo_profile[@]}" -p pm-glsl --bin pm-glsl-compiler)

out="$CARGO_TARGET_DIR/$profile"
for bin in powermove-native pm-store-helper pm-glsl-compiler; do
  [ -x "$out/$bin" ] || { echo "linux-build.sh: missing $out/$bin" >&2; exit 1; }
done
echo "built: $out/{powermove-native,pm-store-helper,pm-glsl-compiler}"
echo "run:   apps/native/scripts/linux-run.sh --profile \"\$HOME/Powermove Dev\"${cargo_profile:+ (PM_BUILD_PROFILE=release)}"
