#!/usr/bin/env bash
# Assemble a relocatable Powermove Linux bundle: an AppDir, packed as a
# .tar.gz and optionally as an AppImage. It carries powermove-native with its
# helpers (pm-store-helper, pm-glsl-compiler), pm-cli, Powermove's FFmpeg
# (ffmpeg, ffprobe and its shared libraries), any other shared libraries they
# need (with $ORIGIN runpaths so the tree can live anywhere), the bundle
# resources, the .desktop entry, the .pmv project type, AppStream metainfo and
# the app and document icons. Nothing here signs, uploads, tags or publishes.
#
# Usage:
#   package-linux.sh --native /path/to/powermove-native [--cli /path/to/pm-cli]
#                    [--helpers DIR] [--ffmpeg DIR | --no-ffmpeg]
#                    [--lib /path/to/libfoo.so | /dir/with/libs]...
#                    [--claude-runtime FILE] [--codex-vendor DIR]
#                    [--version X.Y.Z] [--arch x86_64|aarch64]
#                    [--icon icon.png]... [--out DIR | --dir APPDIR] [--dev]
#                    [--appimage] [--strip] [--smoke] [--no-audit]
#                    [--transcribe DIR | --transcribe-lane cpu-vulkan|cuda | --no-transcribe]
#
# Helpers are taken from --helpers (default: next to --native) and are required.
# --ffmpeg defaults to $PM_FFMPEG_DIR, then ~/.cache/powermove-engine/ffmpeg/out.
# --dir writes the unpacked AppDir instead of archives; --dev marks it a
# development build that runs only with --profile (apps/native/scripts/bundle-dev.sh).
# --appimage also writes Powermove-<version>-<arch>.AppImage with appimagetool
# ($APPIMAGETOOL, else PATH). --strip strips the Rust executables and keeps
# their symbols in <bundle>-symbols/. --smoke runs `AppRun --smoke` from the
# staged tree with no LD_LIBRARY_PATH. Every bundle is audited
# (apps/native/scripts/audit-linux-bundle.py) unless --no-audit.
# Shared libraries sitting next to --native/--cli are bundled automatically.
# Archives get a SHA256SUMS beside them. They are unsigned local builds.
# --transcribe defaults to $PM_TRANSCRIBE_RUNTIME, else the pinned transcribe.cpp
# runtime (packaging/linux/transcribe-runtime.json, lane cpu-vulkan) fetched
# digest-checked into ~/.cache/powermove-engine/transcribe by
# apps/native/scripts/linux-transcribe-runtime.sh.
#
# Layout (mirrors Powermove.app/Contents/{MacOS,Resources} for the app's
# exe-relative lookups):
#   AppRun, com.trypowermove.Powermove.{desktop,png}, .DirIcon
#   usr/bin/      powermove-native, pm-store-helper, pm-glsl-compiler, ffmpeg, ffprobe
#   usr/lib/      FFmpeg (libav*, libsw*) and other bundled shared libraries
#   usr/Resources/  notification sound, Credits.rtf, licences, transcribe/ (speech to text),
#                   vision/, claude/, codex/ (optional)
#   usr/libexec/powermove/  desktop-integration, doctor (AppRun --pm-*)
#   usr/share/    applications, metainfo, mime/packages, icons/hicolor,
#                 licenses/ffmpeg, powermove/build-info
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
APPIMAGE_OUT=0
STRIP=0
SMOKE=0
AUDIT=1
CLAUDE_RUNTIME=""
CODEX_VENDOR=""
APP_ID=com.trypowermove.Powermove
ICONS=()
LIBS=()
TRANSCRIBE_DIR="${PM_TRANSCRIBE_RUNTIME:-}"
TRANSCRIBE_LANE="cpu-vulkan"
WITH_TRANSCRIBE=1

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d'; exit "${1:-0}"; }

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
    --transcribe) TRANSCRIBE_DIR="$2"; shift 2 ;;
    --transcribe-lane) TRANSCRIBE_LANE="$2"; shift 2 ;;
    --no-transcribe) WITH_TRANSCRIBE=0; shift ;;
    --no-rpath) SET_RPATH=0; shift ;;
    --appimage) APPIMAGE_OUT=1; shift ;;
    --strip) STRIP=1; shift ;;
    --smoke) SMOKE=1; shift ;;
    --no-audit) AUDIT=0; shift ;;
    --claude-runtime) CLAUDE_RUNTIME="$2"; shift 2 ;;
    --codex-vendor) CODEX_VENDOR="$2"; shift 2 ;;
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
if [ "$APPIMAGE_OUT" = 1 ]; then
  [ -z "$APPDIR_OUT" ] || { echo "--appimage writes into --out; it cannot be combined with --dir" >&2; exit 1; }
  [ "$DEV" = 0 ] || { echo "--appimage is for release bundles, not --dev" >&2; exit 1; }
  APPIMAGETOOL="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
  [ -n "$APPIMAGETOOL" ] && [ -x "$APPIMAGETOOL" ] || {
    echo "error: --appimage needs appimagetool: put it on PATH or set APPIMAGETOOL=/path/to/appimagetool" >&2
    echo "  (https://github.com/AppImage/appimagetool/releases; see docs/native/linux.md)" >&2
    exit 1; }
fi

BUNDLE="powermove-$VERSION-linux-$ARCH"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
STAGE="$WORK/$BUNDLE"
mkdir -p "$STAGE/usr/bin" "$STAGE/usr/lib" \
  "$STAGE/usr/share/applications" "$STAGE/usr/share/metainfo" \
  "$STAGE/usr/share/icons/hicolor" "$STAGE/usr/share/mime/packages" \
  "$STAGE/usr/share/powermove" "$STAGE/usr/libexec/powermove"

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
FFMPEG_FILES=()
if [ "$WITH_FFMPEG" = 1 ]; then
  "$ROOT/engine/third_party/ffmpeg/package.sh" "$FFMPEG_DIR" "$WORK/ffmpeg" >&2
  install -m 0755 "$WORK/ffmpeg/bin/ffmpeg" "$WORK/ffmpeg/bin/ffprobe" "$STAGE/usr/bin/"
  FFMPEG_FILES+=("$STAGE/usr/bin/ffmpeg" "$STAGE/usr/bin/ffprobe")
  for lib in "$WORK/ffmpeg/lib"/*; do
    install -m 0755 "$lib" "$STAGE/usr/lib/"
    FFMPEG_FILES+=("$STAGE/usr/lib/$(basename "$lib")")
  done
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
# Speech to text: the transcribe.cpp runtime folder (contract.json,
# libtranscribe.so, the ggml backend modules it loads from beside itself, and
# their licences), which the app finds at <exe>/../Resources/transcribe.
if [ "$WITH_TRANSCRIBE" = 1 ]; then
  if [ -z "$TRANSCRIBE_DIR" ]; then
    TRANSCRIBE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/powermove-engine/transcribe/0.3.1-$TRANSCRIBE_LANE-$ARCH"
    PM_TRANSCRIBE_ARCH="$ARCH" "$ROOT/apps/native/scripts/linux-transcribe-runtime.sh" \
      "$TRANSCRIBE_DIR" "$TRANSCRIBE_LANE" >/dev/null
  fi
  if [ ! -f "$TRANSCRIBE_DIR/contract.json" ] || [ ! -f "$TRANSCRIBE_DIR/libtranscribe.so" ]; then
    echo "error: no transcribe.cpp runtime in $TRANSCRIBE_DIR (pass --no-transcribe to build without speech to text)" >&2
    exit 1
  fi
  mkdir -p "$STAGE/usr/Resources/transcribe"
  cp "$TRANSCRIBE_DIR/contract.json" "$STAGE/usr/Resources/transcribe/"
  for lib in "$TRANSCRIBE_DIR"/*.so "$TRANSCRIBE_DIR"/*.so.*; do
    [ -e "$lib" ] && cp "$lib" "$STAGE/usr/Resources/transcribe/"
  done
  [ -d "$TRANSCRIBE_DIR/licenses" ] && cp -R "$TRANSCRIBE_DIR/licenses" "$STAGE/usr/Resources/transcribe/"
else
  echo "note: --no-transcribe; Generate Captions will say its runtime is missing." >&2
fi
# Agent runtimes download on first sign-in; a bundle may carry them instead, in
# the layout provider discovery reads (Resources/<name>/bin/<name>), as
# packaging/package.py does for Powermove.app.
if [ -n "$CLAUDE_RUNTIME" ]; then
  [ -x "$CLAUDE_RUNTIME" ] || { echo "error: --claude-runtime $CLAUDE_RUNTIME is not an executable" >&2; exit 1; }
  mkdir -p "$STAGE/usr/Resources/claude/bin"
  install -m 0755 "$CLAUDE_RUNTIME" "$STAGE/usr/Resources/claude/bin/claude"
fi
if [ -n "$CODEX_VENDOR" ]; then
  [ -x "$CODEX_VENDOR/bin/codex" ] || { echo "error: --codex-vendor needs $CODEX_VENDOR/bin/codex" >&2; exit 1; }
  cp -a "$CODEX_VENDOR" "$STAGE/usr/Resources/codex"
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

is_elf() { [ "$(head -c 4 "$1" 2>/dev/null | od -An -c | tr -d ' ')" = '177ELF' ]; }
is_ffmpeg_file() {
  local f
  for f in "${FFMPEG_FILES[@]:-}"; do [ "$f" = "$1" ] && return 0; done
  return 1
}

# Strip the Rust executables, keeping their symbols outside the bundle (the
# macOS release keeps a .dSYM the same way). Before patchelf: strip after it
# can corrupt the rewritten headers.
SYMBOLS=""
if [ "$STRIP" = 1 ]; then
  SYMBOLS="$WORK/$BUNDLE-symbols"
  mkdir -p "$SYMBOLS"
  for name in powermove-native pm-store-helper pm-glsl-compiler pm-cli; do
    f="$STAGE/usr/bin/$name"
    [ -f "$f" ] && is_elf "$f" || continue
    objcopy --only-keep-debug "$f" "$SYMBOLS/$name.debug"
    strip --strip-unneeded "$f"
    objcopy --add-gnu-debuglink="$SYMBOLS/$name.debug" "$f"
  done
fi

# Make the bundle relocatable: binaries find usr/lib via $ORIGIN, libraries
# find each other the same way, and no build-machine path stays behind.
# FFmpeg's files already carry these runpaths and stay byte-identical to the
# checksums in usr/share/licenses/ffmpeg/manifest.json.
if [ "$SET_RPATH" = 1 ]; then
  if command -v patchelf >/dev/null 2>&1; then
    for f in "$STAGE"/usr/bin/* "$STAGE"/usr/lib/*.so "$STAGE"/usr/lib/*.so.*; do
      [ -f "$f" ] && is_elf "$f" || continue
      is_ffmpeg_file "$f" && continue
      case "$f" in */usr/bin/*) rp='$ORIGIN/../lib' ;; *) rp='$ORIGIN' ;; esac
      patchelf --set-rpath "$rp" "$f" \
        || { echo "error: patchelf failed on $f" >&2; exit 1; }
    done
  else
    echo "error: patchelf not found; install it (apps/native/scripts/linux-deps.sh) or pass --no-rpath for a bundle that needs LD_LIBRARY_PATH" >&2
    exit 1
  fi
fi

install -m 0755 "$HERE/AppRun" "$STAGE/AppRun"
install -m 0755 "$HERE/desktop-integration" "$HERE/doctor" "$STAGE/usr/libexec/powermove/"
cp "$HERE/$APP_ID.desktop" "$STAGE/$APP_ID.desktop"
cp "$HERE/$APP_ID.desktop" "$STAGE/usr/share/applications/$APP_ID.desktop"
cp "$HERE/$APP_ID.metainfo.xml" "$STAGE/usr/share/metainfo/$APP_ID.metainfo.xml"
cp "$HERE/$APP_ID.mime.xml" "$STAGE/usr/share/mime/packages/$APP_ID.xml"

# Icons: the macOS bundle's own artwork. icon.icns becomes the app icon and
# document.icns the .pmv project icon, at every size they hold. --icon adds
# or replaces app icon sizes with square PNGs.
HICOLOR="$STAGE/usr/share/icons/hicolor"
python3 "$HERE/icns-extract.py" "$BUNDLE_RES/icon.icns" "$HICOLOR" apps "$APP_ID" >/dev/null
python3 "$HERE/icns-extract.py" "$BUNDLE_RES/document.icns" "$HICOLOR" mimetypes \
  application-vnd.powermove.project >/dev/null
icon_png_size() {
  python3 - "$1" <<'PY'
import struct, sys
with open(sys.argv[1], "rb") as f:
    head = f.read(24)
if head[:8] == b"\x89PNG\r\n\x1a\n" and head[12:16] == b"IHDR":
    w, h = struct.unpack(">II", head[16:24])
    if w == h:
        print(w)
PY
}
for icon in "${ICONS[@]:-}"; do
  [ -n "$icon" ] || continue
  [ -f "$icon" ] || { echo "error: icon not found: $icon" >&2; exit 1; }
  size="$(icon_png_size "$icon")"
  [ -n "$size" ] || { echo "error: --icon $icon is not a square PNG" >&2; exit 1; }
  mkdir -p "$HICOLOR/${size}x${size}/apps"
  cp "$icon" "$HICOLOR/${size}x${size}/apps/$APP_ID.png"
done
# The AppDir's own icon (AppImage: the file the root .desktop's Icon= names,
# and .DirIcon for file managers).
for size in 256 512 128; do
  if [ -f "$HICOLOR/${size}x${size}/apps/$APP_ID.png" ]; then
    cp "$HICOLOR/${size}x${size}/apps/$APP_ID.png" "$STAGE/$APP_ID.png"
    break
  fi
done
[ -f "$STAGE/$APP_ID.png" ] || { echo "error: no app icon of 128, 256 or 512 px" >&2; exit 1; }
ln -s "$APP_ID.png" "$STAGE/.DirIcon"

# What this bundle is and needs (doctor reads it). The oldest glibc that can
# run it is the newest GLIBC_ symbol version any of its ELF files asks for.
glibc_min="$(for f in "$STAGE"/usr/bin/* "$STAGE"/usr/lib/*; do
    [ -f "$f" ] && is_elf "$f" && objdump -T "$f" 2>/dev/null | grep -o 'GLIBC_[0-9][0-9.]*' || true
  done | sed 's/GLIBC_//' | sort -Vu | tail -n1)"
{
  echo "version=$VERSION"
  echo "arch=$ARCH"
  echo "channel=$( [ "$DEV" = 1 ] && echo dev || echo local )"
  echo "commit=$(git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
  echo "glibc_min=${glibc_min:-unknown}"
  echo "ffmpeg=$( [ "$WITH_FFMPEG" = 1 ] && echo bundled || echo system )"
  # Extension pages: the system's WebKitGTK when the app links it.
  echo "webview=$(readelf -d "$STAGE/usr/bin/powermove-native" 2>/dev/null | grep -o 'libwebkit2gtk-[0-9.]*\.so\.[0-9]*' | head -n1 | grep . || echo none)"
  echo "signed=no"
} > "$STAGE/usr/share/powermove/build-info"

if [ "$AUDIT" = 1 ]; then
  audit_args=()
  [ "$DEV" = 1 ] && audit_args+=(--dev)
  [ "$WITH_FFMPEG" = 1 ] || audit_args+=(--no-ffmpeg)
  [ "$SET_RPATH" = 1 ] || audit_args+=(--no-rpath)
  python3 "$ROOT/apps/native/scripts/audit-linux-bundle.py" "$STAGE" "${audit_args[@]}" >&2
fi

# The app, started the way a person starts it: through AppRun, with no
# library path help. --smoke opens one editor window and quits.
if [ "$SMOKE" = 1 ]; then
  runtime_dir="${XDG_RUNTIME_DIR:-}"
  if [ -z "$runtime_dir" ] || [ ! -d "$runtime_dir" ]; then
    runtime_dir="$WORK/xdg-runtime"; mkdir -m 700 -p "$runtime_dir"
  fi
  echo "smoke: $STAGE/AppRun --smoke" >&2
  env -u LD_LIBRARY_PATH XDG_RUNTIME_DIR="$runtime_dir" \
    timeout "${PM_SMOKE_TIMEOUT:-180}" "$STAGE/AppRun" --smoke >&2 \
    || { echo "error: the bundle's smoke run failed (exit $?)" >&2; exit 1; }
  echo "smoke: ok" >&2
fi

if [ -n "$APPDIR_OUT" ]; then
  rm -rf "$APPDIR_OUT"
  mkdir -p "$(dirname "$APPDIR_OUT")"
  mv "$STAGE" "$APPDIR_OUT"
  if [ -n "$SYMBOLS" ]; then rm -rf "$APPDIR_OUT-symbols"; mv "$SYMBOLS" "$APPDIR_OUT-symbols"; fi
  echo "wrote $APPDIR_OUT"
  echo "run: '$APPDIR_OUT/AppRun'$( [ "$DEV" = 1 ] && echo " --profile \"\$HOME/Powermove Dev\"")"
  exit 0
fi

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"
ARTIFACTS=("$BUNDLE.tar.gz")
# Reproducible ordering and ownership: the archive depends on its contents only.
# Same inputs and SOURCE_DATE_EPOCH give the same bytes.
pack() {
  local mtime=()
  [ -n "${SOURCE_DATE_EPOCH:-}" ] && mtime=(--mtime="@$SOURCE_DATE_EPOCH")
  tar --sort=name --owner=0 --group=0 --numeric-owner "${mtime[@]}" -cf - -C "$WORK" "$1" | gzip -n > "$OUT_DIR/$1.tar.gz"
}
pack "$BUNDLE"
if [ -n "$SYMBOLS" ]; then
  pack "$BUNDLE-symbols"
  ARTIFACTS+=("$BUNDLE-symbols.tar.gz")
fi
if [ "$APPIMAGE_OUT" = 1 ]; then
  APPIMAGE_NAME="Powermove-$VERSION-$ARCH.AppImage"
  # No update information and no signature: a local, unsigned artifact.
  # appimagetool is often an AppImage itself; let it run without FUSE.
  ARCH="$ARCH" APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGETOOL" --no-appstream \
    "$STAGE" "$OUT_DIR/$APPIMAGE_NAME" >&2
  chmod 0755 "$OUT_DIR/$APPIMAGE_NAME"
  ARTIFACTS+=("$APPIMAGE_NAME")
fi
# Checksums for exactly what this run wrote; other lines in the file stay.
SUMS="$OUT_DIR/SHA256SUMS"
touch "$SUMS"
for artifact in "${ARTIFACTS[@]}"; do
  grep -v "  $artifact\$" "$SUMS" > "$SUMS.tmp" || true
  mv "$SUMS.tmp" "$SUMS"
  (cd "$OUT_DIR" && sha256sum "$artifact") >> "$SUMS"
done

for artifact in "${ARTIFACTS[@]}"; do echo "wrote $OUT_DIR/$artifact"; done
echo "wrote $SUMS (unsigned local build; nothing was published)"
echo "contents: usr/bin/{powermove-native,pm-store-helper,pm-glsl-compiler$( [ "$WITH_FFMPEG" = 1 ] && echo ",ffmpeg,ffprobe")}, $(find "$STAGE/usr/lib" -maxdepth 1 -type f | wc -l) shared libraries in usr/lib, AppRun, desktop entry, metainfo, icons"
echo "run: tar -xzf '$OUT_DIR/$BUNDLE.tar.gz' && ./$BUNDLE/AppRun"
