#!/usr/bin/env bash
# Builds the native libraries pm-media links statically: dav1d (AV1 decode
# straight into Metal-shared memory, plan section 26 amendment 6), OpenEXRCore
# (OpenEXR's C library, plan section 13 "Images"), and libjpeg-turbo (JPEG
# decoded as today's viewer decodes it: the same library, accurate integer
# IDCT, fancy upsampling).
#
#   engine/crates/pm-media/native/build.sh
#
# Sources are pinned and checksummed in sources.lock. FFmpeg's own build
# (engine/third_party/ffmpeg) links dav1d into libavcodec with hidden symbols,
# so pm-media cannot call it there and builds the same pinned dav1d itself.
#
# Output (outside the repository):
#   $PM_MEDIA_NATIVE_DIR (default ~/Library/Caches/powermove-engine/media-native/out)
#     lib/libdav1d.a, lib/libOpenEXRCore*.a (plus OpenEXR's vendored deflate,
#     zstd, and OpenJPH objects), lib/libturbojpeg.a, include/, stamp (the
#     sources.lock checksum)
#
# Environment: PM_MEDIA_NATIVE_DIR, PM_MEDIA_NATIVE_WORK, PM_MEDIA_NATIVE_DOWNLOADS,
# PM_MEDIA_NATIVE_JOBS (default 4), PM_MEDIA_NATIVE_PYTHON (python >= 3.10 for meson).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOCK="$HERE/sources.lock"
OS="$(uname -s)"
HOST_ARCH="$(uname -m)"
case "$OS" in
  Darwin) CACHE="$HOME/Library/Caches/powermove-engine/media-native" ;;
  Linux) CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/powermove-engine/media-native" ;;
  *) echo "Unsupported build OS: $OS" >&2; exit 1 ;;
esac
OUT="${PM_MEDIA_NATIVE_DIR:-$CACHE/out}"
WORK="${PM_MEDIA_NATIVE_WORK:-$CACHE/work}"
DOWNLOADS="${PM_MEDIA_NATIVE_DOWNLOADS:-$CACHE/downloads}"
JOBS="${PM_MEDIA_NATIVE_JOBS:-4}"
if [[ -z "${PM_MEDIA_NATIVE_ARCH:-}" ]]; then
  case "$OS-$HOST_ARCH" in
    Darwin-arm64) ARCH=arm64 ;;
    Darwin-x86_64) ARCH=x86_64 ;;
    Linux-x86_64) ARCH=x86_64 ;;
    Linux-aarch64) ARCH=aarch64 ;;
    *) echo "Unsupported media host: $OS/$HOST_ARCH" >&2; exit 1 ;;
  esac
else
  ARCH="$PM_MEDIA_NATIVE_ARCH"
fi
# build.rs uses aarch64 for Linux targets and arm64 for Darwin targets; accept
# either spelling here, canonicalized into the stamp both sides compute.
[[ "$OS-$ARCH" == "Linux-arm64" ]] && ARCH=aarch64
[[ "$OS-$ARCH" == "Darwin-aarch64" ]] && ARCH=arm64
case "$ARCH" in arm64|x86_64|aarch64) ;; *) echo "Unsupported media architecture: $ARCH" >&2; exit 1 ;; esac
DEPLOYMENT_TARGET="13.0"

log() { printf '\n==> %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

if [[ "$OS" == Darwin ]]; then
  TOOLS=(clang clang++ cmake ninja python3 curl tar xz shasum xcrun lipo)
else
  TOOLS=(cc c++ cmake ninja python3 curl tar xz sha256sum objdump)
fi
for tool in "${TOOLS[@]}"; do
  command -v "$tool" >/dev/null 2>&1 || die "missing build tool: $tool"
done
sha256() {
  if [[ "$OS" == Darwin ]]; then shasum -a 256 "$@"; else sha256sum "$@"; fi
}
PYTHON="${PM_MEDIA_NATIVE_PYTHON:-$(command -v python3)}"
"$PYTHON" -c 'import sys; sys.exit(0 if sys.version_info >= (3, 10) else 1)' \
  || die "meson needs python3 >= 3.10; set PM_MEDIA_NATIVE_PYTHON"
NINJA="$(command -v ninja)"
CMAKE="$(command -v cmake)"
if [[ "$OS" == Darwin ]]; then CC_BIN=clang; else CC_BIN=cc; fi

unset CFLAGS CXXFLAGS CPPFLAGS LDFLAGS LIBS CPATH C_INCLUDE_PATH CPLUS_INCLUDE_PATH \
  LIBRARY_PATH PKG_CONFIG_PATH CMAKE_PREFIX_PATH SDKROOT MAKEFLAGS
# pkg-config must not find Homebrew libraries (it found libzstd before this).
export PKG_CONFIG_LIBDIR="/nonexistent" PKG_CONFIG_PATH=""
export LC_ALL=C TZ=UTC ZERO_AR_DATE=1
export PATH="/usr/bin:/bin:/usr/sbin:/sbin:$(dirname "$NINJA"):$(dirname "$CMAKE")"
if [[ "$OS" == Darwin ]]; then
  export MACOSX_DEPLOYMENT_TARGET="$DEPLOYMENT_TARGET"
  BASE_FLAGS="-arch $ARCH -mmacosx-version-min=$DEPLOYMENT_TARGET -ffile-prefix-map=$WORK=/pm-media-native"
  LD_ARCH_FLAGS="-arch $ARCH -mmacosx-version-min=$DEPLOYMENT_TARGET"
  CMAKE_PLATFORM_FLAGS=(-DCMAKE_OSX_ARCHITECTURES="$ARCH" -DCMAKE_SYSTEM_NAME=Darwin -DCMAKE_SYSTEM_PROCESSOR="$ARCH" -DCMAKE_OSX_DEPLOYMENT_TARGET="$DEPLOYMENT_TARGET" -DCMAKE_FIND_FRAMEWORK=LAST)
else
  # Native Linux builds (x86_64 or aarch64). A different target needs a real
  # cross toolchain rather than an architecture flag passed to the host clang.
  host_canonical="$HOST_ARCH"
  [[ "$host_canonical" == arm64 ]] && host_canonical=aarch64
  [[ "$ARCH" == "$host_canonical" ]] || die "Linux cross-builds are not supported by this script (host $host_canonical, target $ARCH)"
  BASE_FLAGS="-fPIC -ffile-prefix-map=$WORK=/pm-media-native"
  LD_ARCH_FLAGS=""
  CMAKE_PLATFORM_FLAGS=()
fi

NAMES=(); VERSIONS=(); SHAS=(); DIRS=(); URLS=()
while read -r name version sha dir license url rest; do
  [[ -z "$name" || "$name" == \#* ]] && continue
  [[ -n "$url" && -z "$rest" ]] || die "malformed line in sources.lock for $name"
  [[ "$sha" =~ ^[0-9a-f]{64}$ ]] || die "bad sha256 for $name"
  NAMES+=("$name"); VERSIONS+=("$version"); SHAS+=("$sha"); DIRS+=("$dir"); URLS+=("$url")
done < "$LOCK"

idx() { local i; for i in "${!NAMES[@]}"; do [[ "${NAMES[$i]}" == "$1" ]] && { echo "$i"; return 0; }; done; die "unknown source $1"; }
archive() { local i; i="$(idx "$1")"; printf '%s/%s' "$DOWNLOADS" "${URLS[$i]##*/}"; }
src_of() { echo "$WORK/src/${DIRS[$(idx "$1")]}"; }

fetch() {
  local i file actual; i="$(idx "$1")"; file="$(archive "$1")"
  if [[ -f "$file" && "$(sha256 "$file" | cut -d' ' -f1)" == "${SHAS[$i]}" ]]; then return 0; fi
  log "fetch $1 ${VERSIONS[$i]}"
  mkdir -p "$DOWNLOADS"; rm -f "$file.partial"
  curl -fL --retry 3 --connect-timeout 30 --proto '=https' --tlsv1.2 -o "$file.partial" "${URLS[$i]}" \
    || die "download failed: ${URLS[$i]}"
  actual="$(sha256 "$file.partial" | cut -d' ' -f1)"
  [[ "$actual" == "${SHAS[$i]}" ]] || { rm -f "$file.partial"; die "checksum mismatch for $1: got $actual"; }
  mv "$file.partial" "$file"
}

extract() {
  local i file; i="$(idx "$1")"; file="$(archive "$1")"
  [[ "$(sha256 "$file" | cut -d' ' -f1)" == "${SHAS[$i]}" ]] || die "cached archive for $1 changed"
  tar -xf "$file" -C "$WORK/src" --no-same-owner
  [[ -d "$WORK/src/${DIRS[$i]}" ]] || die "archive for $1 did not contain ${DIRS[$i]}/"
}

# Content only (no paths), so every worktree computes the same stamp; build.rs
# compares it to decide whether to run this script.
STAMP="$( { cat "$LOCK" "$HERE/build.sh"; printf '%s' "$ARCH"; } | sha256 | cut -d' ' -f1)"
if [[ -f "$OUT/stamp" && "$(cat "$OUT/stamp")" == "$STAMP" ]]; then
  log "up to date: $OUT"
  exit 0
fi

log "workspace $WORK"
rm -rf "$WORK"
mkdir -p "$WORK/src" "$WORK/prefix"
for n in "${NAMES[@]}"; do fetch "$n"; extract "$n"; done
PREFIX="$WORK/prefix"

MESON_CROSS=()
if [[ "$OS" == Darwin && "$ARCH" != "$HOST_ARCH" ]]; then
  cat > "$WORK/cross.ini" <<EOF
[binaries]
c = ['clang', '-arch', '$ARCH']
cpp = ['clang++', '-arch', '$ARCH']
ar = 'ar'
strip = 'strip'
pkg-config = 'pkg-config'
[host_machine]
system = 'darwin'
cpu_family = '$ARCH'
cpu = '$ARCH'
endian = 'little'
[properties]
needs_exe_wrapper = false
EOF
  MESON_CROSS+=(--cross-file="$WORK/cross.ini")
fi
log "build dav1d"
CFLAGS="$BASE_FLAGS" LDFLAGS="$LD_ARCH_FLAGS" \
  "$PYTHON" -I "$(src_of meson)/meson.py" setup "$WORK/build/dav1d" "$(src_of dav1d)" \
  --prefix="$PREFIX" --libdir=lib --buildtype=release --default-library=static \
  ${MESON_CROSS[@]+"${MESON_CROSS[@]}"} --wrap-mode=nofallback -Db_ndebug=true -Db_staticpic=true \
  -Denable_tools=false -Denable_tests=false -Denable_examples=false -Denable_docs=false -Denable_asm=true
"$PYTHON" -I "$(src_of meson)/meson.py" compile -C "$WORK/build/dav1d" -j "$JOBS"
"$PYTHON" -I "$(src_of meson)/meson.py" install -C "$WORK/build/dav1d"

log "build OpenEXRCore"
# Only the C library is built. Imath comes from the pinned archive through
# FetchContent's source override (no network); deflate, zstd, and OpenJPH are
# OpenEXR's vendored copies.
CFLAGS="-O2 $BASE_FLAGS" CXXFLAGS="-O2 $BASE_FLAGS" "$CMAKE" -S "$(src_of openexr)" -B "$WORK/build/openexr" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release "${CMAKE_PLATFORM_FLAGS[@]}" \
  -DCMAKE_IGNORE_PREFIX_PATH="/opt/homebrew;/usr/local" \
  -DCMAKE_POSITION_INDEPENDENT_CODE=ON -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTING=OFF \
  -DOPENEXR_BUILD_TOOLS=OFF -DOPENEXR_BUILD_EXAMPLES=OFF -DOPENEXR_BUILD_PYTHON=OFF -DOPENEXR_INSTALL=OFF \
  -DOPENEXR_FORCE_INTERNAL_DEFLATE=ON -DOPENEXR_FORCE_INTERNAL_ZSTD=ON -DOPENEXR_FORCE_INTERNAL_OPENJPH=ON -DOPENEXR_FORCE_INTERNAL_IMATH=ON \
  -DFETCHCONTENT_FULLY_DISCONNECTED=ON -DFETCHCONTENT_SOURCE_DIR_IMATH="$(src_of imath)" \
  -DOPENEXR_ENABLE_THREADING=ON
"$CMAKE" --build "$WORK/build/openexr" --target OpenEXRCore -j "$JOBS"

log "build libjpeg-turbo"
# Static TurboJPEG API with SIMD extensions; no tools or Java.
CFLAGS="-O2 $BASE_FLAGS" "$CMAKE" -S "$(src_of libjpeg-turbo)" -B "$WORK/build/libjpeg-turbo" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release "${CMAKE_PLATFORM_FLAGS[@]}" \
  -DCMAKE_IGNORE_PREFIX_PATH="/opt/homebrew;/usr/local" -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
  -DCMAKE_INSTALL_PREFIX="$PREFIX" -DENABLE_SHARED=OFF -DENABLE_STATIC=ON -DWITH_TURBOJPEG=ON \
  -DWITH_JAVA=OFF -DWITH_TOOLS=OFF -DWITH_TESTS=OFF -DWITH_SIMD=ON
"$CMAKE" --build "$WORK/build/libjpeg-turbo" --target turbojpeg-static -j "$JOBS"

log "stage $OUT"
rm -rf "$OUT.partial"
mkdir -p "$OUT.partial/lib" "$OUT.partial/include/openexr"
cp "$PREFIX/lib/libdav1d.a" "$OUT.partial/lib/"
cp -R "$PREFIX/include/dav1d" "$OUT.partial/include/"
cp "$WORK/build/libjpeg-turbo/libturbojpeg.a" "$OUT.partial/lib/"
mkdir -p "$OUT.partial/include/turbojpeg"
cp "$(src_of libjpeg-turbo)/src/turbojpeg.h" "$OUT.partial/include/turbojpeg/"
# OpenEXRCore and every static library it was built with (vendored deflate, zstd, OpenJPH).
while IFS= read -r lib; do cp "$lib" "$OUT.partial/lib/"; done < <(find "$WORK/build/openexr" -name '*.a' -not -path '*Imath*')
cp "$(src_of openexr)"/src/lib/OpenEXRCore/openexr*.h "$OUT.partial/include/openexr/"
cp "$WORK/build/openexr/cmake/OpenEXRCore/openexr_version.h" "$OUT.partial/include/openexr/"
for h in OpenEXRConfig.h IlmThreadConfig.h IexConfig.h; do cp "$WORK/build/openexr/cmake/$h" "$OUT.partial/include/openexr/"; done
mkdir -p "$OUT.partial/include/openexr/Imath"
cp "$WORK/build/openexr/_deps/imath-build/config/ImathConfig.h" "$OUT.partial/include/openexr/Imath/"
# The public C headers must compile on their own (bindgen parses them).
"$CC_BIN" -fsyntax-only -x c -I"$OUT.partial/include/openexr" - <<<'#include "openexr.h"' || die "staged OpenEXR headers do not compile"
"$CC_BIN" -fsyntax-only -x c -I"$OUT.partial/include" - <<<'#include <dav1d/dav1d.h>' || die "staged dav1d headers do not compile"
"$CC_BIN" -fsyntax-only -x c -I"$OUT.partial/include" - <<<'#include <stddef.h>
#include <turbojpeg/turbojpeg.h>' || die "staged TurboJPEG header does not compile"
[[ -f "$OUT.partial/include/openexr/openexr_config.h" ]] || die "openexr_config.h missing"
# Nothing may link outside the archives except libc++ and the system.
DEFINED="$(nm "$OUT.partial/lib/libdav1d.a" "$OUT.partial/lib/libturbojpeg.a" "$OUT.partial/lib/libOpenEXRCore-3_5.a" 2>/dev/null | awk '$2 == "T" { print $3 }' | sort -u)"
prefix=""
[[ "$OS" == Darwin ]] && prefix="_"
for sym in "${prefix}ZSTD_createDCtx" "${prefix}libdeflate_alloc_decompressor" "${prefix}dav1d_open" "${prefix}exr_start_read" "${prefix}tj3Init" "${prefix}tj3Decompress8" "${prefix}tj3Decompress12"; do
  grep -qx "$sym" <<<"$DEFINED" || die "$sym is not defined in the staged archives"
done
for n in dav1d openexr libjpeg-turbo; do
  mkdir -p "$OUT.partial/share/licenses/$n"
done
cp "$(src_of dav1d)/COPYING" "$OUT.partial/share/licenses/dav1d/"
cp "$(src_of openexr)/LICENSE.md" "$OUT.partial/share/licenses/openexr/"
cp "$(src_of libjpeg-turbo)/LICENSE.md" "$(src_of libjpeg-turbo)/README.ijg" "$OUT.partial/share/licenses/libjpeg-turbo/"
cp "$(src_of libjpeg-turbo)/src/spng/LICENSE" "$OUT.partial/share/licenses/libjpeg-turbo/spng-LICENSE"
cp "$(src_of libjpeg-turbo)/src/spng/zlib/LICENSE" "$OUT.partial/share/licenses/libjpeg-turbo/zlib-LICENSE"
for archive in "$OUT.partial/lib/"*.a; do
  if [[ "$OS" == Darwin ]]; then
    [[ "$(lipo -archs "$archive")" == "$ARCH" ]] || die "wrong architecture: $archive"
  else
    case "$ARCH" in x86_64) want='i386:x86-64' ;; aarch64) want='aarch64' ;; esac
    # grep -q can close the pipe before objdump finishes; with pipefail that
    # SIGPIPE would look like an architecture mismatch.
    archinfo="$(objdump -f "$archive" 2>/dev/null || true)"
    grep -q "architecture: $want" <<<"$archinfo" || die "wrong architecture: $archive"
  fi
done
ls "$OUT.partial/lib" > "$OUT.partial/libs.txt"
echo "$STAMP" > "$OUT.partial/stamp"
rm -rf "$OUT"
mv "$OUT.partial" "$OUT"
rm -rf "$WORK"
log "done: $OUT"
cat "$OUT/libs.txt"
