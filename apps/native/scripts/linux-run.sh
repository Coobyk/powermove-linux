#!/bin/bash
# Runs the Linux developer powermove-native from $CARGO_TARGET_DIR with
# Powermove's FFmpeg on the loader path (the binary has no runpath to it).
#   apps/native/scripts/linux-run.sh --profile "$HOME/Powermove Dev"
#   apps/native/scripts/linux-run.sh --smoke
#   PM_BUILD_PROFILE=release apps/native/scripts/linux-run.sh --profile ...
# Debug builds refuse to start without --profile <dir> (or PM_NATIVE_PROFILE).
set -euo pipefail
repo=$(cd "$(dirname "$0")/../../.." && pwd)
# shellcheck source=../../../engine/env.sh
source "$repo/engine/env.sh"
out="${CARGO_TARGET_DIR:-$repo/target}/${PM_BUILD_PROFILE:-debug}"
for bin in powermove-native pm-store-helper pm-glsl-compiler; do
  [ -x "$out/$bin" ] || { echo "linux-run.sh: missing $out/$bin; run apps/native/scripts/linux-build.sh" >&2; exit 1; }
done
compgen -G "$PM_FFMPEG_DIR/lib/libavcodec.so.*" >/dev/null \
  || { echo "linux-run.sh: no FFmpeg at $PM_FFMPEG_DIR" >&2; exit 1; }
export PM_FFMPEG_DIR
# Speech to text (linux-build.sh fetches it); without it captions say it is missing.
[ -f "$PM_TRANSCRIBE_RUNTIME/contract.json" ] && export PM_TRANSCRIBE_RUNTIME
export LD_LIBRARY_PATH="$PM_FFMPEG_DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$out/powermove-native" "$@"
