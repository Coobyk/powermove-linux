#!/usr/bin/env bash
# Stages Powermove's FFmpeg build for the desktop app.
#
#   engine/third_party/ffmpeg/package.sh [build-out-dir] [stage-dir]
#
# build-out-dir defaults to $PM_FFMPEG_DIR, then build.sh's shared default
# (~/Library/Caches/powermove-engine/ffmpeg/out on macOS,
# ${XDG_CACHE_HOME:-~/.cache}/powermove-engine/ffmpeg/out on Linux). stage-dir
# defaults to apps/desktop/vendor/ffmpeg in the v1 checkout, which
# electron-builder copies to Contents/Resources/ffmpeg.
#
# Steps:
#   1. verify.sh on the build (license, linkage, required components, checksums);
#      PM_FFMPEG_SKIP_VERIFY=1 skips it
#   2. stage only what ships: bin/ffmpeg, bin/ffprobe, each shared library once
#      under its install name/SONAME (regular files, no symlinks, no headers or
#      pkg-config files), share/licenses/, manifest.json, and NOTICE.txt
#   3. check the stage: checksums equal manifest.json, library dependencies
#      resolve inside lib/ or the OS, ffmpeg and ffprobe run with no library-path
#      help and report the LGPL, platform encoders are present as applicable, and
#      libx264 and prores_aw are absent; prores_ks is absent on macOS and present on Linux
#   4. replace stage-dir atomically
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
HOST_OS="$(uname -s)"
case "$HOST_OS" in Darwin) PLATFORM=macos ;; Linux) PLATFORM=linux ;; *) echo "package.sh: unsupported host $HOST_OS" >&2; exit 1 ;; esac
if [[ "$PLATFORM" == macos ]]; then
  DEFAULT_SRC="$HOME/Library/Caches/powermove-engine/ffmpeg/out"
else
  DEFAULT_SRC="${XDG_CACHE_HOME:-$HOME/.cache}/powermove-engine/ffmpeg/out"
fi
SRC="${1:-${PM_FFMPEG_DIR:-$DEFAULT_SRC}}"
# The Electron app ships from main, not this branch. Pass the destination
# explicitly, or set PM_V1_REF to a v1 checkout (default /tmp/pm-ref-v1.2.0).
DEST="${2:-${PM_V1_REF:-/tmp/pm-ref-v1.2.0}/apps/desktop/vendor/ffmpeg}"

die() { echo "package.sh: $*" >&2; exit 1; }
[[ -x "$SRC/bin/ffmpeg" && -x "$SRC/bin/ffprobe" && -f "$SRC/manifest.json" ]] \
  || die "no FFmpeg build at $SRC (run engine/third_party/ffmpeg/build.sh, or pass its output directory)"
SRC="$(cd "$SRC" && pwd)"

if [[ "${PM_FFMPEG_SKIP_VERIFY:-0}" != 1 ]]; then
  log="$(mktemp)"
  if ! "$HERE/verify.sh" "$SRC" >"$log" 2>&1; then
    cat "$log" >&2; rm -f "$log"
    die "verify.sh failed for $SRC"
  fi
  echo "verify.sh: $(grep -c '^PASS' "$log") checks passed"
  rm -f "$log"
fi

mkdir -p "$(dirname "$DEST")"
STAGE="$(mktemp -d "$(dirname "$DEST")/.ffmpeg-stage.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT
chmod 755 "$STAGE"
mkdir -p "$STAGE/bin" "$STAGE/lib" "$STAGE/share"

# Stage from the manifest, so exactly the recorded outputs ship. Prints one
# "<staged path> <sha256>" line per file for the checksum pass below.
python3 -I - "$SRC" "$STAGE" >"$STAGE.sums" <<'PY'
import json, os, shutil, sys
src, stage = sys.argv[1], sys.argv[2]
manifest = json.load(open(os.path.join(src, "manifest.json")))
linux = manifest.get("target", "").endswith("-linux-gnu")
for out in manifest["outputs"]:
    rel = out["path"]
    if rel.startswith("bin/"):
        target = rel
    elif rel.startswith("lib/") and (rel.endswith(".dylib") or (linux and (rel.endswith(".so") or ".so." in rel))):
        name = out.get("install_name") or ""
        if linux:
            if not name or "/" in name:
                sys.exit(f"{rel}: ELF SONAME {name!r} is not a plain library filename")
            target = "lib/" + name
        else:
            if not name.startswith("@rpath/"):
                sys.exit(f"{rel}: install name {name!r} is not @rpath/")
            target = "lib/" + name[len("@rpath/"):]
    else:
        continue
    shutil.copy2(os.path.join(src, rel), os.path.join(stage, target))
    print(target, out["sha256"])
shutil.copytree(os.path.join(src, "share", "licenses"), os.path.join(stage, "share", "licenses"))
shutil.copy2(os.path.join(src, "manifest.json"), os.path.join(stage, "manifest.json"))

shipped = [s for s in manifest["sources"] if s.get("role") == "shipped"]
ff = next(s for s in shipped if s["name"] == "ffmpeg")
lines = [
    f"Powermove uses FFmpeg {ff['version']} (https://ffmpeg.org) under the GNU Lesser General",
    "Public License, version 2.1 or later. The FFmpeg libraries in lib/ are dynamically",
    "linked and can be replaced.",
    "",
    f"FFmpeg source: {ff['url']}",
    f"SHA-256: {ff['sha256']}",
    "Build script and configuration:",
    "https://github.com/iterative-computer/powermove/tree/main/engine/third_party/ffmpeg",
    "",
    "Components built into these libraries (license texts and patent grants in",
    "share/licenses/):",
    "",
]
for s in shipped:
    lines.append(f"  {s['name']} {s['version']}  {s['license']}")
    lines.append(f"    {s['url']}")
    lines.append(f"    SHA-256 {s['sha256']}")
open(os.path.join(stage, "NOTICE.txt"), "w").write("\n".join(lines) + "\n")
PY

failures=0
fail() { echo "FAIL  $*" >&2; failures=$((failures + 1)); }

sha256_file() {
  if [[ "$PLATFORM" == macos ]]; then shasum -a 256 "$1" | cut -d' ' -f1; else sha256sum "$1" | cut -d' ' -f1; fi
}
while read -r rel sum; do
  got="$(sha256_file "$STAGE/$rel")"
  [[ "$got" == "$sum" ]] || fail "$rel checksum $got, manifest $sum"
done <"$STAGE.sums"
rm -f "$STAGE.sums"

if [[ "$PLATFORM" == macos ]]; then
  for bin in "$STAGE"/bin/* "$STAGE"/lib/*; do
    rel="${bin#"$STAGE"/}"
    [[ -L "$bin" ]] && fail "$rel is a symlink"
    while read -r dep; do
      case "$dep" in
        @rpath/*) [[ -f "$STAGE/lib/${dep#@rpath/}" ]] || fail "$rel links $dep, missing from lib/" ;;
        /usr/lib/*|/System/Library/*) ;;
        *) fail "$rel links $dep" ;;
      esac
    done < <(otool -L "$bin" | tail -n +2 | awk '{print $1}' | grep -v "^@rpath/$(basename "$bin")$" || true)
  done
else
  elf_needed() { readelf -d "$1" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\].*/\1/p'; }
  elf_rpaths() {
    readelf -d "$1" 2>/dev/null | awk '/\((RUNPATH|RPATH)\)/ {
      if (match($0, /\[[^]]*\]/)) print substr($0, RSTART + 1, RLENGTH - 2)
    }' | tr ':' '\n'
  }
  for bin in "$STAGE"/bin/* "$STAGE"/lib/*; do
    rel="${bin#"$STAGE"/}"
    [[ -L "$bin" ]] && fail "$rel is a symlink"
    if [[ "$bin" == "$STAGE"/bin/* ]]; then want_rpath='$ORIGIN/../lib'; else want_rpath='$ORIGIN'; fi
    elf_rpaths "$bin" | grep -qxF -- "$want_rpath" || fail "$rel runpath lacks $want_rpath"
    while read -r dep; do
      case "$dep" in
        libav*.so*|libsw*.so*) [[ -f "$STAGE/lib/$dep" ]] || fail "$rel links $dep, missing from lib/" ;;
        libz.so*) fail "$rel links the system libz instead of the pinned static zlib" ;;
      esac
    done < <(elf_needed "$bin")
    while read -r dep arrow dest rest; do
      [[ -z "${dep:-}" || "$dep" == linux-vdso* || "$dep" == /* ]] && continue
      if [[ "$arrow" != "=>" || "$dest" == "not" ]]; then fail "$rel dependency $dep is unresolved in ldd"; continue; fi
      # ldd prints the runpath as written ($ORIGIN/../lib -> bin/../lib).
      dest="$(realpath -m -- "$dest")"
      case "$dep" in
        libav*.so*|libsw*.so*) [[ "$dest" == "$(realpath -m -- "$STAGE")/lib/"* ]] || fail "$rel dependency $dep resolves outside lib/: $dest" ;;
      esac
    done < <(ldd "$bin" 2>/dev/null)
  done
fi

for tool in ffmpeg ffprobe; do
  license="$(env -u DYLD_LIBRARY_PATH -u DYLD_FALLBACK_LIBRARY_PATH -u LD_LIBRARY_PATH "$STAGE/bin/$tool" -hide_banner -L 2>&1 || true)"
  grep -q "GNU Lesser General Public" <<<"$license" || fail "staged $tool does not run or is not LGPL"
done
encoders="$("$STAGE/bin/ffmpeg" -hide_banner -encoders 2>/dev/null || true)"
for name in aac pcm_s24le; do
  grep -qE "^ [A-Z.]{6} $name " <<<"$encoders" || fail "encoder $name missing"
done
if [[ "$PLATFORM" == macos ]]; then
  for name in h264_videotoolbox prores_videotoolbox hevc_videotoolbox; do
    grep -qE "^ [A-Z.]{6} $name " <<<"$encoders" || fail "encoder $name missing"
  done
fi
for name in libx264 prores_aw; do
  grep -qE "^ [A-Z.]{6} $name " <<<"$encoders" && fail "encoder $name must not be present"
done
if [[ "$PLATFORM" == macos ]]; then
  grep -qE "^ [A-Z.]{6} prores_ks " <<<"$encoders" && fail "encoder prores_ks must not be present on macOS"
else
  grep -qE "^ [A-Z.]{6} prores_ks " <<<"$encoders" || fail "encoder prores_ks missing on Linux"
fi

[[ $failures -eq 0 ]] || die "$failures staging checks failed"

rm -rf "$DEST"
mv "$STAGE" "$DEST"
trap - EXIT
echo "Staged $(du -sh "$DEST" | cut -f1) FFmpeg $(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["ffmpeg"]["version"])' "$DEST/manifest.json") at $DEST"
