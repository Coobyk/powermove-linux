#!/usr/bin/env bash
# Assemble a relocatable Powermove Linux bundle: an AppDir-style directory
# packed as a .tar.gz. It carries powermove-native with its helpers
# (pm-store-helper, pm-glsl-compiler), pm-cli, Powermove's FFmpeg (ffmpeg,
# ffprobe and its shared libraries), any other shared libraries they need
# (with $ORIGIN rpaths so the tree can live anywhere), the bundle resources,
# the .desktop entry, AppStream metainfo and icons.
#
# Usage:
#   package-linux.sh --native /path/to/powermove-native [--cli /path/to/pm-cli]
#                    [--helpers DIR] [--ffmpeg DIR | --no-ffmpeg]
#                    [--lib /path/to/libfoo.so | /dir/with/libs]...
#                    [--version X.Y.Z] [--arch x86_64|aarch64]
#                    [--icon icon.png]... [--out DIR | --dir APPDIR] [--dev]
#
# Helpers are taken from --helpers (default: next to --native) and are required.
# --ffmpeg defaults to $PM_FFMPEG_DIR, then ~/.cache/powermove-engine/ffmpeg/out.
# --dir writes the unpacked AppDir instead of a .tar.gz; --dev marks it a
# development build that runs only with --profile (apps/native/scripts/bundle-dev.sh).
# Shared libraries sitting next to --native/--cli are bundled automatically.
#
# Layout (mirrors Powermove.app/Contents/{MacOS,Resources} for the app's
# exe-relative lookups):
#   usr/bin/      powermove-native, pm-store-helper, pm-glsl-compiler, ffmpeg, ffprobe
#   usr/lib/      FFmpeg (libav*, libsw*) and other bundled shared libraries
#   usr/Resources/  notification sound, Credits.rtf, licences, transcribe/ and vision/ (optional)
#   usr/share/licenses/ffmpeg/   FFmpeg NOTICE.txt, manifest.json, component licences
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../../../.." && pwd)"
NATIVE_MANIFEST="$ROOT/apps/native/Cargo.toml"

NATIVE_BIN=""
CLI_BIN=""
VERSION=""
ARCH="$(uname -m)"
OUT_DIR="$ROOT/dist"
SET_RPATH=1
HELPERS_DIR=""
FFMPEG_DIR="${PM_FFMPEG_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/powermove-engine/ffmpeg/out}"
WITH_FFMPEG=1
APPDIR_OUT=""
DEV=0
ICONS=()
LIBS=()

usage() { sed -n '2,29p' "$0"; exit "${1:-0}"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --native) NATIVE_BIN="$2"; shift 2 ;;
    --cli) CLI_BIN="$2"; shift 2 ;;
    --lib) LIBS+=("$2"); shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --icon) ICONS+=("$2"); shift 2 ;;
    --out) OUT_DIR="$2"; shift 2 ;;
    --dir) APPDIR_OUT="$2"; shift 2 ;;
    --dev) DEV=1; shift ;;
    --helpers) HELPERS_DIR="$2"; shift 2 ;;
    --ffmpeg) FFMPEG_DIR="$2"; shift 2 ;;
    --no-ffmpeg) WITH_FFMPEG=0; shift ;;
    --no-rpath) SET_RPATH=0; shift ;;
    -h|--help) usage 0 ;;
    *) echo "unknown argument: $1" >&2; usage 1 ;;
  esac
done

[ -n "$NATIVE_BIN" ] || { echo "--native is required" >&2; usage 1; }
[ -x "$NATIVE_BIN" ] || NATIVE_BIN="$(cd "$(dirname "$NATIVE_BIN")" && pwd)/$(basename "$NATIVE_BIN")"
[ -f "$NATIVE_BIN" ] || { echo "native binary not found: $NATIVE_BIN" >&2; exit 1; }
if [ -n "$CLI_BIN" ] && [ ! -f "$CLI_BIN" ]; then
  echo "pm-cli binary not found: $CLI_BIN" >&2; exit 1
fi

if [ -z "$VERSION" ]; then
  VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' "$NATIVE_MANIFEST" \
    | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)"
fi
[ -n "$VERSION" ] || { echo "could not determine version; pass --version" >&2; exit 1; }

BUNDLE="powermove-$VERSION-linux-$ARCH"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
STAGE="$WORK/$BUNDLE"
mkdir -p "$STAGE/usr/bin" "$STAGE/usr/lib" \
  "$STAGE/usr/share/applications" "$STAGE/usr/share/metainfo" \
  "$STAGE/usr/share/icons/hicolor"

install -m 0755 "$NATIVE_BIN" "$STAGE/usr/bin/powermove-native"
# The app starts these by path beside itself; without the shader compiler no
# effect draws, without the Store helper no Store extension runs.
HELPERS_DIR="${HELPERS_DIR:-$(dirname "$NATIVE_BIN")}"
for helper in pm-store-helper pm-glsl-compiler; do
  if [ ! -x "$HELPERS_DIR/$helper" ]; then
    echo "error: $helper is missing in $HELPERS_DIR (apps/native/scripts/linux-build.sh builds it beside powermove-native)" >&2
    exit 1
  fi
  install -m 0755 "$HELPERS_DIR/$helper" "$STAGE/usr/bin/$helper"
done
if [ -n "$CLI_BIN" ]; then
  install -m 0755 "$CLI_BIN" "$STAGE/usr/bin/pm-cli"
fi

# Bundle shared libraries: explicit --lib args plus any *.so* sitting next
# to the binaries, so a `cargo build` output dir works as-is.
collect_libs() {
  local item
  for item in "$@"; do
    [ -n "$item" ] || continue
    if [ -d "$item" ]; then
      local f
      for f in "$item"/*.so "$item"/*.so.*; do
        if [ -e "$f" ]; then printf '%s\n' "$f"; fi
      done
    elif [ -f "$item" ]; then
      printf '%s\n' "$item"
    else
      echo "warning: library path not found: $item" >&2
    fi
  done
}

# Powermove's FFmpeg: staged and checked by engine/third_party/ffmpeg/package.sh
# (license, linkage, checksums), then placed as usr/bin/ff{mpeg,probe}
# (runpath $ORIGIN/../lib) and usr/lib/lib{av,sw}*.so.N (runpath $ORIGIN).
# The app finds the executables beside itself and links the libraries.
if [ "$WITH_FFMPEG" = 1 ]; then
  "$ROOT/engine/third_party/ffmpeg/package.sh" "$FFMPEG_DIR" "$WORK/ffmpeg" >&2
  install -m 0755 "$WORK/ffmpeg/bin/ffmpeg" "$WORK/ffmpeg/bin/ffprobe" "$STAGE/usr/bin/"
  for lib in "$WORK/ffmpeg/lib"/*; do install -m 0755 "$lib" "$STAGE/usr/lib/"; done
  mkdir -p "$STAGE/usr/share/licenses/ffmpeg"
  cp -R "$WORK/ffmpeg/share/licenses/." "$STAGE/usr/share/licenses/ffmpeg/"
  cp "$WORK/ffmpeg/NOTICE.txt" "$WORK/ffmpeg/manifest.json" "$STAGE/usr/share/licenses/ffmpeg/"
fi

# Bundle resources the app reads from <exe>/../Resources, like Contents/Resources.
BUNDLE_RES="$ROOT/apps/native/bundle"
mkdir -p "$STAGE/usr/Resources"
cp "$BUNDLE_RES/little-victory-deep.wav" "$BUNDLE_RES/Credits.rtf" \
  "$BUNDLE_RES/Distortion Waves License.txt" "$STAGE/usr/Resources/"
cp "$ROOT/apps/native/crates/shell/icons/pierre/LICENSE" "$STAGE/usr/Resources/Pierre Icons License.txt"
# Speech to text: the transcribe.cpp runtime folder, if PM_TRANSCRIBE_RUNTIME has one.
if [ -n "${PM_TRANSCRIBE_RUNTIME:-}" ] && [ -f "$PM_TRANSCRIBE_RUNTIME/contract.json" ]; then
  mkdir -p "$STAGE/usr/Resources/transcribe"
  cp "$PM_TRANSCRIBE_RUNTIME/contract.json" "$STAGE/usr/Resources/transcribe/"
  for lib in "$PM_TRANSCRIBE_RUNTIME"/*.so "$PM_TRANSCRIBE_RUNTIME"/*.so.*; do
    [ -e "$lib" ] && cp "$lib" "$STAGE/usr/Resources/transcribe/"
  done
else
  echo "note: PM_TRANSCRIBE_RUNTIME is unset; Generate Captions will say its runtime is missing." >&2
fi
# Face and person models (pm-vision): from PM_VISION_MODELS or the user's
# cache (scripts/linux-vision-models.sh); without them the app fetches them
# on first use.
VISION_SRC="${PM_VISION_MODELS:-${XDG_CACHE_HOME:-$HOME/.cache}/powermove/vision}"
if [ -f "$VISION_SRC/face_detection_yunet_2023mar.onnx" ] && [ -f "$VISION_SRC/object_detection_nanodet_2022nov.onnx" ]; then
  mkdir -p "$STAGE/usr/Resources/vision"
  cp "$VISION_SRC/face_detection_yunet_2023mar.onnx" "$VISION_SRC/object_detection_nanodet_2022nov.onnx" \
    "$STAGE/usr/Resources/vision/"
  cp "$ROOT/apps/native/crates/vision/MODELS.md" "$STAGE/usr/Resources/vision/"
else
  echo "note: no vision models in $VISION_SRC; the app fetches them on first use (scripts/linux-vision-models.sh)." >&2
fi
# A development bundle runs only on a profile it is given (main.rs
# `profile_refusal` reads <exe>/../Info.plist, as on macOS).
if [ "$DEV" = 1 ]; then
  sed 's|^</dict>|\t<key>PMRequireProfile</key>\n\t<true/>\n</dict>|' \
    "$BUNDLE_RES/Info.plist" > "$STAGE/usr/Info.plist"
  grep -q '<key>PMRequireProfile</key>' "$STAGE/usr/Info.plist"
fi

LIB_FILES="$(collect_libs "${LIBS[@]:-}" "$(dirname "$NATIVE_BIN")" \
  $( [ -n "$CLI_BIN" ] && dirname "$CLI_BIN" ))"
# Drop duplicates and the binaries' own names (a bin named lib*.so is unlikely;
# the real guard is that ELF type is not checked — keep it simple).
while IFS= read -r lib; do
  [ -n "$lib" ] || continue
  base="$(basename "$lib")"
  case "$base" in powermove-native|pm-cli|pm-store-helper|pm-glsl-compiler) continue ;; esac
  install -m 0755 "$lib" "$STAGE/usr/lib/$base"
done <<< "$(printf '%s\n' "$LIB_FILES" | sort -u)"

# Make the bundle relocatable: binaries find usr/lib via $ORIGIN, libraries
# find each other the same way.
if [ "$SET_RPATH" = 1 ]; then
  if command -v patchelf >/dev/null 2>&1; then
    for f in "$STAGE"/usr/bin/* "$STAGE"/usr/lib/*.so "$STAGE"/usr/lib/*.so.*; do
      [ -e "$f" ] || continue
      case "$f" in */usr/bin/*) rp='$ORIGIN/../lib' ;; *) rp='$ORIGIN' ;; esac
      patchelf --set-rpath "$rp" "$f" 2>/dev/null \
        || echo "warning: patchelf failed on $f" >&2
    done
  else
    echo "warning: patchelf not found; skipping rpath rewrite (install patchelf for a relocatable bundle)" >&2
  fi
fi

# AppRun entry point for AppImage-style runners; the checked-in .desktop file
# stays valid for a /usr install where powermove-native is on PATH.
cat > "$STAGE/AppRun" <<'EOF'
#!/bin/sh
# Powermove AppDir entry point.
APPDIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
export LD_LIBRARY_PATH="$APPDIR/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export PATH="$APPDIR/usr/bin:$PATH"
exec "$APPDIR/usr/bin/powermove-native" "$@"
EOF
chmod 0755 "$STAGE/AppRun"

cp "$HERE/powermove.desktop" "$STAGE/powermove.desktop"
cp "$HERE/powermove.desktop" "$STAGE/usr/share/applications/powermove.desktop"
cp "$HERE/com.trypowermove.Powermove.metainfo.xml" \
  "$STAGE/usr/share/metainfo/com.trypowermove.Powermove.metainfo.xml"

# Icons: PNG files named <size>x<size> are placed under hicolor; anything
# else defaults to the 1024 px brand mark slot.
icon_png_size() {
  python3 - "$1" <<'PY' 2>/dev/null || echo 1024
import struct, sys
with open(sys.argv[1], "rb") as f:
    head = f.read(24)
if head[:8] == b"\x89PNG\r\n\x1a\n" and head[12:16] == b"IHDR":
    w, h = struct.unpack(">II", head[16:24])
    if w == h:
        print(w)
PY
}

if [ "${#ICONS[@]}" -eq 0 ]; then
  default_icon="$ROOT/assets/brand/powermove-light.png"
  [ -f "$default_icon" ] && ICONS+=("$default_icon")
fi
for icon in "${ICONS[@]:-}"; do
  [ -n "$icon" ] && [ -f "$icon" ] || { [ -n "$icon" ] && echo "warning: icon not found: $icon" >&2; continue; }
  size="$(icon_png_size "$icon")"
  dest="$STAGE/usr/share/icons/hicolor/${size}x${size}/apps"
  mkdir -p "$dest"
  cp "$icon" "$dest/com.trypowermove.Powermove.png"
  cp "$icon" "$STAGE/powermove.png"
done

if [ -n "$APPDIR_OUT" ]; then
  rm -rf "$APPDIR_OUT"
  mkdir -p "$(dirname "$APPDIR_OUT")"
  mv "$STAGE" "$APPDIR_OUT"
  echo "wrote $APPDIR_OUT"
  echo "run: '$APPDIR_OUT/AppRun'$( [ "$DEV" = 1 ] && echo " --profile \"\$HOME/Powermove Dev\"")"
  exit 0
fi

mkdir -p "$OUT_DIR"
ARCHIVE="$OUT_DIR/$BUNDLE.tar.gz"
tar -czf "$ARCHIVE" -C "$WORK" "$BUNDLE"

echo "wrote $ARCHIVE"
echo "contents: usr/bin/{powermove-native,pm-store-helper,pm-glsl-compiler$( [ "$WITH_FFMPEG" = 1 ] && echo ",ffmpeg,ffprobe")}, $(ls "$STAGE/usr/lib" | wc -l) librar(y|ies) in usr/lib, AppRun, powermove.desktop, metainfo, icons"
echo "run: tar -xzf '$ARCHIVE' && ./$BUNDLE/AppRun"
