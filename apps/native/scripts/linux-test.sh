#!/bin/bash
# Runs the Linux test suites of powermove-native with the environment the tests
# expect: the pinned FFmpeg, the helper binaries next to the test binaries, and
# a runtime directory. Run apps/native/scripts/linux-deps.sh first.
#   apps/native/scripts/linux-test.sh             # js, then the app crate
#   apps/native/scripts/linux-test.sh js          # js/v4 and js/remote-dom (bun test)
#   apps/native/scripts/linux-test.sh app         # cargo test -p pm-native-app
#   apps/native/scripts/linux-test.sh app -- a_test_name --exact
# Arguments after `--` go to `cargo test` after its own `--`.
set -euo pipefail
[ "$(uname -s)" = Linux ] || { echo "linux-test.sh: Linux only" >&2; exit 1; }
repo=$(cd "$(dirname "$0")/../../.." && pwd)
suite=all
case ${1:-} in
  js|app|all) suite=$1; shift ;;
  -h|--help) sed -n '2,9p' "$0"; exit 0 ;;
esac
[ "${1:-}" = "--" ] && shift
[ $# = 0 ] || [ $suite = app ] || { echo "linux-test.sh: test arguments need the app suite" >&2; exit 2; }
source "$repo/engine/env.sh"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo/target}"

js() {
  # remote-dom's browser-target probe runs the bundle under Node.
  command -v node >/dev/null || { echo "linux-test.sh: js/remote-dom needs node (22 or newer) on PATH" >&2; exit 1; }
  for d in v4 remote-dom; do
    echo "==> js/$d"
    (cd "$repo/apps/native/js/$d" \
      && { bun install --frozen-lockfile >/dev/null 2>&1 || bun install --no-save; } \
      && bun test)
  done
}

app() {
  compgen -G "$PM_FFMPEG_DIR/lib/libavcodec.so.*" >/dev/null \
    || { echo "linux-test.sh: no FFmpeg at $PM_FFMPEG_DIR; run apps/native/scripts/linux-build.sh" >&2; exit 1; }
  export LD_LIBRARY_PATH="$PM_FFMPEG_DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  if [ -z "${XDG_RUNTIME_DIR:-}" ]; then
    XDG_RUNTIME_DIR=$(mktemp -d)
    chmod 700 "$XDG_RUNTIME_DIR"
    export XDG_RUNTIME_DIR
  fi
  # The tests start these from the target directory, as the app does.
  echo "==> helper binaries"
  (cd "$repo/apps/native" && cargo build --locked -p pm-native-app --bin powermove-native)
  (cd "$repo/apps/native" && cargo build --locked -p pm-runtime-v8 --bin pm-store-helper)
  (cd "$repo/engine" && cargo build --locked -p pm-glsl --bin pm-glsl-compiler)
  echo "==> pm-native-app tests"
  (cd "$repo/apps/native" && cargo test --locked -p pm-native-app --no-fail-fast -- "$@")
}

case $suite in
  js) js ;;
  app) app "$@" ;;
  all) js; app ;;
esac
