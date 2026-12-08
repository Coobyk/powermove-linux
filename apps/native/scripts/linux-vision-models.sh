#!/usr/bin/env bash
# Fetch the face and person models pm-vision uses off macOS (YuNet, MIT;
# NanoDet-Plus, Apache-2.0; both OpenCV Zoo) into DIR, each checked by
# SHA-256. The app fetches them itself on first use; this is for offline
# machines, CI caches and bundles (package-linux.sh copies them into
# usr/Resources/vision when PM_VISION_MODELS or the cache has them).
#
# Usage: linux-vision-models.sh [DIR]   (default: $XDG_CACHE_HOME/powermove/vision)
# Keep in step with apps/native/crates/vision/src/models.rs (a test checks).
set -euo pipefail

dir="${1:-${XDG_CACHE_HOME:-$HOME/.cache}/powermove/vision}"
mkdir -p "$dir"
zoo=https://github.com/opencv/opencv_zoo/raw/48b10fa505aeb51fbd127fc60a5c660040e823b7/models

fetch() { # file sha256 url...
  local file="$1" sha="$2"; shift 2
  if [ -f "$dir/$file" ] && echo "$sha  $dir/$file" | sha256sum -c --status; then
    echo "ok: $dir/$file"; return 0
  fi
  local part="$dir/$file.part-$$"
  for url in "$@"; do
    if curl -q --silent --show-error --fail --location --proto '=https' --output "$part" "$url" \
      && echo "$sha  $part" | sha256sum -c --status; then
      mv -f "$part" "$dir/$file"; echo "fetched: $dir/$file"; return 0
    fi
    echo "warning: $url did not give the expected $file" >&2
  done
  rm -f "$part"; echo "linux-vision-models.sh: could not fetch $file" >&2; return 1
}

fetch face_detection_yunet_2023mar.onnx \
  8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4 \
  "$zoo/face_detection_yunet/face_detection_yunet_2023mar.onnx" \
  https://huggingface.co/opencv/face_detection_yunet/resolve/main/face_detection_yunet_2023mar.onnx
fetch object_detection_nanodet_2022nov.onnx \
  4b82da9944b88577175ee23a459dce2e26e6e4be573def65b1055dc2d9720186 \
  "$zoo/object_detection_nanodet/object_detection_nanodet_2022nov.onnx" \
  https://huggingface.co/opencv/object_detection_nanodet/resolve/main/object_detection_nanodet_2022nov.onnx
cp "$(cd "$(dirname "$0")/.." && pwd)/crates/vision/MODELS.md" "$dir/MODELS.md"
