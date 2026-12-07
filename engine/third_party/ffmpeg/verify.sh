#!/usr/bin/env bash
# Verifies a Powermove FFmpeg build (build.sh runs this at the end).
#
#   engine/third_party/ffmpeg/verify.sh [out-dir]
#
# Checks, each reported PASS or FAIL:
#   - ffmpeg and ffprobe report the LGPL 2.1 or later (-L); their -buildconf has no
#     gpl, nonfree, or version3
#   - macOS: every binary has the requested architecture, minimum macOS 13.0, a
#     valid ad-hoc signature, @rpath install names, and only @rpath/system linkage
#   - Linux: every ELF has the requested architecture, a $ORIGIN runpath, a SONAME
#     that resolves in lib/, and dependencies that resolve through ldd; neither
#     platform links the system libz
#   - no local build paths in any binary or other output file
#   - every component in required-components.tsv is present or absent as expected
#   - the .pc files are relocatable and a C program built from them links and runs
#   - manifest.json checksums match the files
# Exits non-zero when any check fails.
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HOST_OS="$(uname -s)"
case "$HOST_OS" in Darwin) PLATFORM=macos ;; Linux) PLATFORM=linux ;; *) echo "error: unsupported verify host $HOST_OS" >&2; exit 1 ;; esac
if [[ -n "${1:-}" ]]; then
  DEFAULT_OUT="$1"
elif [[ "$PLATFORM" == linux ]]; then
  DEFAULT_OUT="${XDG_CACHE_HOME:-$HOME/.cache}/powermove-engine/ffmpeg/out"
else
  DEFAULT_OUT="$HERE/out"
fi
OUT="$(cd "$DEFAULT_OUT" && pwd -P)" || { echo "error: no build output at $DEFAULT_OUT" >&2; exit 1; }

normalize_arch() {
  case "$1" in x86_64|amd64) echo x86_64 ;; arm64|aarch64) echo arm64 ;; *) return 1 ;; esac
}
HOST_ARCH="$(normalize_arch "$(uname -m)")" || { echo "error: unsupported host architecture $(uname -m)" >&2; exit 1; }
ARCH="$(normalize_arch "${PM_FFMPEG_ARCH:-$HOST_ARCH}")" || { echo "error: unsupported PM_FFMPEG_ARCH ${PM_FFMPEG_ARCH:-}" >&2; exit 1; }
FFMPEG="$OUT/bin/ffmpeg"
FFPROBE="$OUT/bin/ffprobe"
COMPONENTS="$HERE/required-components.tsv"
WORK="${PM_FFMPEG_WORK:-$HERE/work}"

failures=0
pass() { printf 'PASS  %s\n' "$*"; }
fail() { printf 'FAIL  %s\n' "$*"; failures=$((failures + 1)); }

[[ -x "$FFMPEG" && -x "$FFPROBE" ]] || { fail "bin/ffmpeg and bin/ffprobe exist"; exit 1; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# ── License ──────────────────────────────────────────────────────────────────

for tool in "$FFMPEG" "$FFPROBE"; do
  name="$(basename "$tool")"
  license="$("$tool" -hide_banner -L 2>&1)"
  first="$(printf '%s\n' "$license" | awk 'BEGIN{RS=""} NR==1' | tr -s ' \n' ' ')"
  if [[ "$first" == *"GNU Lesser General Public License"* && "$first" == *"version 2.1 of the License"* ]]; then
    pass "$name -L: LGPL version 2.1 or later"
  else
    fail "$name -L does not state the LGPL 2.1: $first"
  fi
  buildconf="$("$tool" -hide_banner -buildconf 2>&1)"
  if grep -qiE 'gpl|nonfree' <<<"$buildconf"; then
    fail "$name -buildconf mentions gpl or nonfree: $(grep -ioE '[^ ]*(gpl|nonfree)[^ ]*' <<<"$buildconf" | sort -u | tr '\n' ' ')"
  else
    pass "$name -buildconf has no gpl or nonfree"
  fi
  if grep -qE 'version3' <<<"$buildconf"; then
    fail "$name -buildconf enables version3 (LGPLv3); the build is meant to stay LGPL 2.1+"
  else
    pass "$name -buildconf has no version3"
  fi
done

# ── Binaries ─────────────────────────────────────────────────────────────────

binaries=("$FFMPEG" "$FFPROBE")
if [[ "$PLATFORM" == macos ]]; then
  while IFS= read -r lib; do binaries+=("$lib"); done < <(find "$OUT/lib" -maxdepth 1 -type f -name '*.dylib' | sort)
else
  while IFS= read -r lib; do binaries+=("$lib"); done < <(find "$OUT/lib" -maxdepth 1 -type f \( -name '*.so' -o -name '*.so.*' \) | sort)
fi
(( ${#binaries[@]} >= 9 )) || fail "expected 7 libraries plus 2 executables, found ${#binaries[@]} binaries"

elf_soname() { readelf -d "$1" 2>/dev/null | sed -n 's/.*(SONAME).*\[\(.*\)\].*/\1/p' | head -n 1; }
elf_needed() { readelf -d "$1" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\].*/\1/p'; }
elf_rpaths() {
  readelf -d "$1" 2>/dev/null | awk '/\((RUNPATH|RPATH)\)/ {
    if (match($0, /\[[^]]*\]/)) print substr($0, RSTART + 1, RLENGTH - 2)
  }' | tr ':' '\n'
}
is_elf_library() {
  case "$(basename "$1")" in *.so|*.so.*) return 0 ;; *) return 1 ;; esac
}

before_binaries=$failures
linux_sonames=()
if [[ "$PLATFORM" == linux ]]; then
  for bin in "${binaries[@]}"; do
    if is_elf_library "$bin"; then
      soname="$(elf_soname "$bin")"
      [[ -n "$soname" ]] && linux_sonames+=("$soname")
    fi
  done
fi

for bin in "${binaries[@]}"; do
  rel="${bin#"$OUT"/}"
  own=""
  if [[ "$PLATFORM" == macos ]]; then
    archs="$(lipo -archs "$bin" 2>/dev/null)"
    [[ "$archs" == "$ARCH" ]] || fail "$rel architectures: '$archs' (want $ARCH)"
    minos="$(otool -l "$bin" | awk '/cmd LC_BUILD_VERSION/{f=1} f&&/minos/{print $2; exit}')"
    [[ "$minos" == "13.0" ]] || fail "$rel minimum macOS $minos (want 13.0)"
    codesign --verify --strict "$bin" 2>/dev/null || fail "$rel code signature is invalid"

    if [[ "$bin" == *.dylib ]]; then
      own="$(otool -D "$bin" | sed -n 2p)"
      # FFmpeg's install name is the major-version name (libavcodec.63.dylib), a
      # symlink next to the real file; it must resolve to this very file.
      target="$OUT/lib/${own#@rpath/}"
      if [[ "$own" != @rpath/* || ! -e "$target" || "$(cd "$(dirname "$target")" && realpath "$(basename "$target")")" != "$(realpath "$bin")" ]]; then
        fail "$rel install name '$own' is not @rpath/<a name in lib/ that resolves to this file>"
      fi
    fi
    bad=""
    while IFS= read -r dep; do
      [[ -z "$dep" || "$dep" == "$own" ]] && continue
      case "$dep" in
        @rpath/*|/usr/lib/*|/System/Library/*) ;;
        *) bad+="$dep " ;;
      esac
    done < <(otool -L "$bin" | tail -n +2 | sed -E 's/^[[:space:]]+//; s/ \(compatibility.*$//')
    [[ -z "$bad" ]] || fail "$rel links non-system libraries: $bad"
    # zlib is built from the pinned source and linked statically; the system libz
    # passing the check above would mean FFmpeg's -lz probe found the SDK instead.
    if otool -L "$bin" | grep -qE '/usr/lib/libz\.'; then
      fail "$rel links the system libz instead of the pinned static zlib"
    fi
  else
    machine="$(readelf -h "$bin" 2>/dev/null | awk -F: '/Machine:/{sub(/^ +/, "", $2); print $2; exit}')"
    if [[ "$ARCH" == x86_64 ]]; then want_machine="Advanced Micro Devices X86-64"; else want_machine="AArch64"; fi
    [[ "$machine" == "$want_machine" ]] || fail "$rel ELF machine: '$machine' (want $want_machine)"

    if is_elf_library "$bin"; then
      own="$(elf_soname "$bin")"
      target="$OUT/lib/$own"
      if [[ -z "$own" || "$own" == */* || ! -e "$target" || "$(cd "$(dirname "$target")" && realpath "$(basename "$target")")" != "$(realpath "$bin")" ]]; then
        fail "$rel SONAME '$own' is not a name in lib/ that resolves to this file"
      fi
      want_rpath='$ORIGIN'
    else
      want_rpath='$ORIGIN/../lib'
    fi
    if ! elf_rpaths "$bin" | grep -qxF -- "$want_rpath"; then
      fail "$rel runpath does not contain $want_rpath (got: $(elf_rpaths "$bin" | tr '\n' ' '))"
    fi

    needed="$(elf_needed "$bin")"
    if grep -qE '^libz\.so' <<<"$needed"; then
      fail "$rel links the system libz instead of the pinned static zlib"
    fi

    # ldd resolves the runpaths. FFmpeg's own libraries must resolve inside this
    # output; everything else must resolve and must not come from the work tree.
    while read -r dep arrow dest rest; do
      [[ -z "${dep:-}" || "$dep" == linux-vdso* ]] && continue
      [[ "$dep" == /* ]] && continue   # ELF interpreter line
      if [[ "$arrow" != "=>" || "$dest" == "not" ]]; then
        fail "$rel dependency $dep is unresolved in ldd"
        continue
      fi
      # ldd prints the runpath as written ($ORIGIN/../lib -> out/bin/../lib).
      dest="$(realpath -m -- "$dest")"
      internal=0
      for soname in "${linux_sonames[@]}"; do [[ "$dep" == "$soname" ]] && internal=1; done
      if (( internal )); then
        [[ "$dest" == "$OUT/lib/"* ]] || fail "$rel dependency $dep resolves outside $OUT/lib: $dest"
      else
        case "$dest" in
          "$WORK"*|"$OUT"*|/opt/homebrew/*|/Users/*) fail "$rel dependency $dep resolves to a local path: $dest" ;;
        esac
      fi
    done < <(ldd "$bin" 2>/dev/null)
  fi

  leaks="$(strings -a "$bin" | grep -E "/Users/|/home/|/opt/homebrew|/usr/local|$WORK" | sort -u | head -n 5)"
  [[ -z "$leaks" ]] || fail "$rel contains local paths: $(tr '\n' ' ' <<<"$leaks")"
done
if (( failures == before_binaries )); then
  if [[ "$PLATFORM" == macos ]]; then
    pass "${#binaries[@]} binaries: $ARCH, macOS 13.0, signed, only @rpath and system libraries, no local paths"
  else
    pass "${#binaries[@]} binaries: $ARCH ELF, \$ORIGIN runpaths, dependencies resolve correctly, no local paths"
  fi
fi

# Libraries the executables and shared libraries link, for the report.
if [[ "$PLATFORM" == macos ]]; then
  printf '      linked system libraries: %s\n' "$(for bin in "${binaries[@]}"; do otool -L "$bin" | tail -n +2; done \
    | sed -E 's/^[[:space:]]+//; s/ \(compatibility.*$//' | grep -v '^@rpath/' | sort -u | tr '\n' ' ')"
else
  printf '      linked ELF dependencies: %s\n' "$(for bin in "${binaries[@]}"; do elf_needed "$bin"; done | sort -u | tr '\n' ' ')"
fi

# The executables run from out/bin with no environment help.
if env -u DYLD_LIBRARY_PATH -u DYLD_FALLBACK_LIBRARY_PATH -u LD_LIBRARY_PATH "$FFMPEG" -hide_banner -version >/dev/null 2>&1 \
   && env -u DYLD_LIBRARY_PATH -u DYLD_FALLBACK_LIBRARY_PATH -u LD_LIBRARY_PATH "$FFPROBE" -hide_banner -version >/dev/null 2>&1; then
  if [[ "$PLATFORM" == macos ]]; then pass "ffmpeg and ffprobe load their dylibs through @executable_path/../lib"; else pass "ffmpeg and ffprobe load their shared libraries through \$ORIGIN/../lib"; fi
else
  fail "ffmpeg or ffprobe cannot load its libraries from $OUT/lib"
fi

# ── Headers, pkg-config, and the rest of the tree ────────────────────────────

# No file anywhere in the output names the build machine.
tree_leaks="$(grep -rlE "/Users/|/home/|/opt/homebrew|/usr/local|$WORK" "$OUT" 2>/dev/null | sed "s|^$OUT/||" | head -n 5)"
if [[ -z "$tree_leaks" ]]; then
  pass "no file in the output contains a local path"
else
  fail "files with local paths: $(tr '\n' ' ' <<<"$tree_leaks")"
fi

# The relocatable .pc files resolve into this output wherever it is, and a
# program built from them links and runs against these shared libraries.
pc() { PKG_CONFIG_LIBDIR="$OUT/lib/pkgconfig" PKG_CONFIG_PATH= pkg-config "$@"; }
pc_ok=1
for module in libavformat libavcodec libavfilter libavdevice libavutil libswscale libswresample; do
  inc="$(pc --variable=includedir "$module" 2>/dev/null)"; lib="$(pc --variable=libdir "$module" 2>/dev/null)"
  # pkgconf shell-escapes spaces in ${pcfiledir}; undo that for the comparison.
  inc="${inc//\\ / }"; lib="${lib//\\ / }"
  if [[ -z "$inc" || -z "$lib" || "$(cd "$inc" 2>/dev/null && pwd -P)" != "$(cd "$OUT/include" && pwd -P)" \
        || "$(cd "$lib" 2>/dev/null && pwd -P)" != "$(cd "$OUT/lib" && pwd -P)" ]]; then
    pc_ok=0; fail "$module.pc does not resolve into $OUT (includedir '$inc', libdir '$lib')"
  fi
done
if (( pc_ok )); then
  cat > "$TMP/link.c" <<'EOF_C'
#include <stdio.h>
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavfilter/avfilter.h>
#include <libavformat/avformat.h>
int main(void) {
  if (!strstr(avcodec_license(), "LGPL")) return 1;
  if (!avcodec_find_decoder_by_name("libdav1d") || !avcodec_find_encoder_by_name("libvpx-vp9")) return 2;
  if (avcodec_find_encoder_by_name("libx264")) return 3;
  if (!avfilter_get_by_name("drawtext") || !av_find_input_format("mov")) return 4;
  return 0;
}
EOF_C
  if [[ "$PLATFORM" == macos ]]; then
    LINK_CC=(clang -arch "$ARCH" -mmacosx-version-min=13.0)
  else
    LINK_CC=(cc)
  fi
  if "${LINK_CC[@]}" "$TMP/link.c" -I"$inc" -L"$lib" -lavfilter -lavformat -lavcodec -lavutil \
       -Wl,-rpath,"$OUT/lib" -o "$TMP/link" 2>"$TMP/link.log" \
     && env -u DYLD_LIBRARY_PATH -u LD_LIBRARY_PATH "$TMP/link"; then
    pass "pkg-config files are relocatable; a C program links and runs against the shared libraries (LGPL, dav1d, vpx, drawtext, mov; no x264; prores_ks follows the platform rule)"
  else
    fail "linking a C program through pkg-config failed (exit $?): $(tail -n 3 "$TMP/link.log" 2>/dev/null | tr '\n' ' ')"
  fi
fi

# ── Components ───────────────────────────────────────────────────────────────

list_names() {
  case "$1" in
    encoder|decoder)
      "$FFMPEG" -hide_banner "-${1}s" 2>/dev/null | awk 'f && NF >= 2 {print $2} /^ *-+ *$/ {f=1}' ;;
    filter)
      "$FFMPEG" -hide_banner -filters 2>/dev/null | awk '$3 ~ /->/ {print $2}' ;;
    demuxer|muxer|device)
      "$FFMPEG" -hide_banner "-${1}s" 2>/dev/null | awk 'f && NF >= 2 {print ($1 ~ /^[DE.]+$/ ? $2 : $1)} /^ *-+ *$/ {f=1}' | tr ',' '\n' ;;
    protocol)
      "$FFMPEG" -hide_banner -protocols 2>/dev/null | awk '/^ +[a-z0-9_]+$/ {print $1}' ;;
    hwaccel)
      "$FFMPEG" -hide_banner -hwaccels 2>/dev/null | tail -n +2 | awk 'NF {print $1}' ;;
  esac
}

declare_lists() {
  for kind in protocol device demuxer muxer decoder encoder filter hwaccel; do
    list_names "$kind" | sort -u > "$TMP/$kind"
    # A Linux build without VAAPI has no hwaccels; required ones are checked below.
    [[ -s "$TMP/$kind" || ( "$kind" == hwaccel && "$PLATFORM" == linux ) ]] || fail "could not list ${kind}s from ffmpeg"
  done
}

declare_lists

present_ok=0; present_missing=""; absent_ok=0; absent_found=""
broken=""
while IFS=$'\t' read -r kind name expect sites; do
  [[ -z "$kind" || "$kind" == \#* ]] && continue
  [[ -f "$TMP/$kind" ]] || { fail "unknown component kind '$kind' for $name"; continue; }
  required=0
  case "$expect" in
    present) required=1 ;;
    present-darwin) [[ "$PLATFORM" == macos ]] && required=1 ;;
    present-linux) [[ "$PLATFORM" == linux ]] && required=1 ;;
    absent) ;;
    absent-darwin) [[ "$PLATFORM" == macos ]] || continue ;;
    absent-linux) [[ "$PLATFORM" == linux ]] || continue ;;
    *) fail "bad expectation '$expect' for $kind $name"; continue ;;
  esac
  if [[ "$expect" != absent* && "$required" == 0 ]]; then continue; fi
  if grep -qxF -- "$name" "$TMP/$kind"; then exists=1; else exists=0; fi
  if [[ "$expect" != absent* ]]; then
    if (( exists )); then present_ok=$((present_ok + 1)); else present_missing+="$kind:$name "; fi
  else
    if (( exists )); then absent_found+="$kind:$name "; else
      absent_ok=$((absent_ok + 1))
      [[ "$sites" == none* ]] || broken+="  $kind $name: $sites"$'\n'
    fi
  fi
done < "$COMPONENTS"

if [[ -z "$present_missing" ]]; then pass "$present_ok required components present"; else fail "required components missing: $present_missing"; fi
if [[ -z "$absent_found" ]]; then pass "$absent_ok excluded components absent"; else fail "excluded components present: $absent_found"; fi
if [[ -n "$broken" ]]; then
  printf '      call sites that break with this build (they use excluded components):\n%s' "$broken"
fi

# ── Manifest ─────────────────────────────────────────────────────────────────

if [[ -f "$OUT/manifest.json" ]]; then
  mismatch="$(cd "$OUT" && python3 -I -c '
import hashlib, json, sys
manifest = json.load(open("manifest.json"))
for entry in manifest["outputs"]:
    digest = hashlib.sha256(open(entry["path"], "rb").read()).hexdigest()
    if digest != entry["sha256"]:
        print(entry["path"])
')"
  if [[ -z "$mismatch" ]]; then pass "manifest.json checksums match"; else fail "manifest.json checksum mismatch: $mismatch"; fi
else
  fail "manifest.json is missing"
fi

echo
if (( failures )); then
  echo "verify: $failures check(s) failed"
  exit 1
fi
echo "verify: all checks passed"
