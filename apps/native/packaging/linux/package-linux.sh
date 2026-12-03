#!/usr/bin/env bash
# Assemble a relocatable Powermove Linux bundle: an AppDir-style directory
# packed as a .tar.gz. It carries powermove-native, pm-cli, any shared
# libraries they need (with $ORIGIN rpaths so the tree can live anywhere),
# the .desktop entry, AppStream metainfo and icons.
#
# Usage:
#   package-linux.sh --native /path/to/powermove-native [--cli /path/to/pm-cli]
#                    [--lib /path/to/libfoo.so | /dir/with/libs]...
#                    [--version X.Y.Z] [--arch x86_64|aarch64]
#                    [--icon icon.png]... [--out DIR]
#
# Shared libraries sitting next to --native/--cli are bundled automatically.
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
ICONS=()
LIBS=()

usage() { sed -n '2,14p' "$0"; exit "${1:-0}"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --native) NATIVE_BIN="$2"; shift 2 ;;
    --cli) CLI_BIN="$2"; shift 2 ;;
    --lib) LIBS+=("$2"); shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --icon) ICONS+=("$2"); shift 2 ;;
    --out) OUT_DIR="$2"; shift 2 ;;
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
        [ -e "$f" ] && printf '%s\n' "$f"
      done
    elif [ -f "$item" ]; then
      printf '%s\n' "$item"
    else
      echo "warning: library path not found: $item" >&2
    fi
  done
}

LIB_FILES="$(collect_libs "${LIBS[@]:-}" "$(dirname "$NATIVE_BIN")" \
  $( [ -n "$CLI_BIN" ] && dirname "$CLI_BIN" ))"
# Drop duplicates and the binaries' own names (a bin named lib*.so is unlikely;
# the real guard is that ELF type is not checked — keep it simple).
while IFS= read -r lib; do
  [ -n "$lib" ] || continue
  base="$(basename "$lib")"
  case "$base" in powermove-native|pm-cli) continue ;; esac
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

mkdir -p "$OUT_DIR"
ARCHIVE="$OUT_DIR/$BUNDLE.tar.gz"
tar -czf "$ARCHIVE" -C "$WORK" "$BUNDLE"

echo "wrote $ARCHIVE"
echo "contents: usr/bin/powermove-native, $(ls "$STAGE/usr/lib" | wc -l) librar(y|ies) in usr/lib, AppRun, powermove.desktop, metainfo, icons"
echo "run: tar -xzf '$ARCHIVE' && ./$BUNDLE/AppRun"
