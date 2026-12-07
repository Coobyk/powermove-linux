#!/bin/bash
# Fetches the pinned transcribe.cpp runtime (packaging/linux/transcribe-runtime.json)
# into <dest>: contract.json, libtranscribe.so, the ggml backend modules and
# licenses/. The archive is checked against its SHA-256 before it is unpacked,
# and the unpacked contract against the binding's version and header.
#   apps/native/scripts/linux-transcribe-runtime.sh <dest> [cpu-vulkan|cuda]
# An existing <dest> holding the pinned contract is kept as it is.
# PM_TRANSCRIBE_ARCHIVE=<file> uses an archive already on disk (offline builds);
# PM_TRANSCRIBE_ARCH=x86_64|aarch64 fetches another architecture's runtime.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
pins="$here/../packaging/linux/transcribe-runtime.json"
dest=${1:?destination folder}
lane=${2:-cpu-vulkan}
arch=${PM_TRANSCRIBE_ARCH:-$(uname -m)}
case "$arch" in amd64) arch=x86_64 ;; arm64) arch=aarch64 ;; esac
pin() { python3 -c 'import json,sys; d=json.load(open(sys.argv[1]))
for k in sys.argv[2:]: d=d[k]
print(d)' "$pins" "$@"; }
key="$arch-$lane"
url=$(pin lanes "$key" url 2>/dev/null) || { echo "linux-transcribe-runtime: no $lane runtime for $arch" >&2; exit 2; }
sha=$(pin lanes "$key" sha256)
version=$(pin version)
header=$(pin header_hash)

matches() {
  [ -f "$1/contract.json" ] && [ -f "$1/libtranscribe.so" ] && python3 -c '
import json,sys; c=json.load(open(sys.argv[1]))
sys.exit(0 if c.get("version")==sys.argv[2] and c.get("header_hash")==sys.argv[3] else 1)' \
    "$1/contract.json" "$version" "$header"
}
if matches "$dest"; then echo "$dest"; exit 0; fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
archive=${PM_TRANSCRIBE_ARCHIVE:-}
if [ -z "$archive" ]; then
  archive="$work/runtime.tar.gz"
  curl -q -fsSL --proto =https --retry 3 -o "$archive" "$url"
fi
echo "$sha  $archive" | sha256sum -c --quiet - \
  || { echo "linux-transcribe-runtime: $key does not match its pinned digest" >&2; exit 1; }
mkdir "$work/unpacked"
tar -xzf "$archive" -C "$work/unpacked" --no-same-owner
top=$(find "$work/unpacked" -name contract.json -print -quit)
[ -n "$top" ] || { echo "linux-transcribe-runtime: archive has no contract.json" >&2; exit 1; }
top=$(dirname "$top")
matches "$top" || { echo "linux-transcribe-runtime: archive is not transcribe.cpp $version ($header)" >&2; exit 1; }
mkdir -p "$(dirname "$dest")"
rm -rf "$dest.partial"
cp -R "$top" "$dest.partial"
rm -rf "$dest"
mv "$dest.partial" "$dest"
echo "$dest"
