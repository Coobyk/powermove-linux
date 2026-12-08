#!/bin/bash
# Linux CI checks for powermove-native: the launch smoke and the fast,
# deterministic Rust, JavaScript and packaging tests, with the pre-existing
# failures listed in linux-ci-known-failures.txt skipped by name. Builds
# nothing it does not test; run linux-deps.sh and linux-build.sh first.
#   apps/native/scripts/linux-ci.sh smoke       # powermove-native --smoke under Xvfb
#   apps/native/scripts/linux-ci.sh rust [pkg]  # cargo test (default: $LINUX_CI_CRATES)
#   apps/native/scripts/linux-ci.sh js          # bun test in js/v4 and js/remote-dom
#   apps/native/scripts/linux-ci.sh packaging   # packaging/bundle unit tests
#   apps/native/scripts/linux-ci.sh bundle [dir]  # dev AppDir of the debug build, audited, AppRun --smoke
#   apps/native/scripts/linux-ci.sh known       # print the skip list
# Never signs, uploads, tags or publishes.
set -euo pipefail
[ "$(uname -s)" = Linux ] || { echo "linux-ci.sh: Linux only" >&2; exit 1; }
repo=$(cd "$(dirname "$0")/../../.." && pwd)
native="$repo/apps/native"
known_file="$native/scripts/linux-ci-known-failures.txt"
# shellcheck source=../../../engine/env.sh
source "$repo/engine/env.sh"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo/target}"
# Crates whose tests are deterministic on a headless runner: no GPU, no
# network, no models, no macOS frameworks.
LINUX_CI_CRATES=${LINUX_CI_CRATES:-"pm-native-app pm-mcp pm-builtins pm-transcribe pm-kernel pm-surface pm-design pm-remote-dom pm-store-host pm-native-migrate pm-ext-history pm-vision"}

# known <suite>: the names listed for one suite, one per line.
known() {
  local want=$1 suite name
  while IFS= read -r line; do
    case $line in ''|'#'*) continue ;; esac
    suite=${line%% *} name=${line#* }
    [ "$suite" = "$want" ] && printf '%s\n' "$name"
  done < "$known_file"
  return 0
}

runtime_dir() {
  if [ -z "${XDG_RUNTIME_DIR:-}" ] || [ ! -d "$XDG_RUNTIME_DIR" ]; then
    XDG_RUNTIME_DIR=$(mktemp -d)
    chmod 700 "$XDG_RUNTIME_DIR"
    export XDG_RUNTIME_DIR
  fi
}

ffmpeg_env() {
  compgen -G "$PM_FFMPEG_DIR/lib/libavcodec.so.*" >/dev/null \
    || { echo "linux-ci.sh: no FFmpeg at $PM_FFMPEG_DIR; run apps/native/scripts/linux-build.sh" >&2; exit 1; }
  export PM_FFMPEG_DIR
  export LD_LIBRARY_PATH="$PM_FFMPEG_DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
}

# Runs "$@" on the current display, or on a private Xvfb when there is none.
with_display() {
  if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then "$@"
  else xvfb-run -a -s "-screen 0 1920x1080x24" "$@"
  fi
}

smoke() {
  runtime_dir
  # lavapipe stands in for a GPU on runners without one.
  echo "==> powermove-native --smoke"
  with_display timeout --kill-after=10 "${LINUX_CI_SMOKE_TIMEOUT:-180}" \
    "$native/scripts/linux-run.sh" --smoke
  echo "smoke: ok"
}

# targets <pkg> <excluded...>: cargo target flags for every lib, bin and test
# target of <pkg> but the excluded test targets (doc tests are then not run).
targets() {
  (cd "$native" && cargo metadata --locked --no-deps --format-version 1) | python3 -c '
import json, sys
pkg, excluded = sys.argv[1], set(sys.argv[2:])
p = next(p for p in json.load(sys.stdin)["packages"] if p["name"] == pkg)
for t in p["targets"]:
    kinds = t["kind"]
    if "test" in kinds and t["name"] not in excluded: print("--test", t["name"])
    elif "bin" in kinds and t.get("test", True): print("--bin", t["name"])
    elif any(k in ("lib", "rlib", "cdylib", "staticlib") for k in kinds) and t.get("test", True): print("--lib")
' "$@"
}

rust() {
  ffmpeg_env
  runtime_dir
  local crates=("$@") status=0 name
  [ ${#crates[@]} -gt 0 ] || read -r -a crates <<<"$LINUX_CI_CRATES"
  for pkg in "${crates[@]}"; do
    local skips=() excluded=() select=()
    while IFS= read -r name; do
      case $name in
        target:*) excluded+=("${name#target:}") ;;
        *) skips+=(--skip "$name") ;;
      esac
    done < <(known "cargo:$pkg")
    # shellcheck disable=SC2207
    [ ${#excluded[@]} = 0 ] || select=($(targets "$pkg" "${excluded[@]}"))
    echo "==> cargo test -p $pkg ($(( ${#skips[@]} / 2 )) known failing tests skipped${excluded:+; test targets left out: ${excluded[*]}})"
    local log
    log=$(mktemp)
    if ! (cd "$native" && with_display cargo test --locked -p "$pkg" "${select[@]}" --no-fail-fast -- "${skips[@]}") 2>&1 | tee "$log"; then
      # A test that fails and then passes alone is reported as intermittent and
      # does not fail the job; one that fails again does. A build error, or a
      # target that fails without a FAILED test result (crash, harnessless
      # target), is never retried.
      local failed=() targets_failed results_failed
      sed -i 's/\x1b\[[0-9;]*m//g' "$log" # CARGO_TERM_COLOR=always in CI
      mapfile -t failed < <(sed -n 's/^test \(.*\) \.\.\. FAILED$/\1/p' "$log" | sort -u)
      targets_failed=$(grep -c '^error: test failed, to rerun pass' "$log" || true)
      results_failed=$(grep -c '^test result: FAILED' "$log" || true)
      if [ ${#failed[@]} = 0 ] || [ "$targets_failed" != "$results_failed" ] \
        || grep -q '^error: could not compile' "$log"; then
        status=1
      else
        echo "==> retrying ${#failed[@]} failed $pkg test(s) once, one at a time"
        for name in "${failed[@]}"; do
          if (cd "$native" && with_display cargo test --locked -p "$pkg" "${select[@]}" -- --exact "$name" --test-threads 1) >"$log.retry" 2>&1; then
            echo "linux-ci.sh: INTERMITTENT $pkg $name (failed, then passed alone)"
          else
            tail -n 40 "$log.retry"
            echo "linux-ci.sh: FAILED $pkg $name (failed again alone)"
            status=1
          fi
        done
      fi
    fi
    rm -f "$log" "$log.retry"
  done
  return $status
}

# A bun --test-name-pattern that matches every test except the listed ones.
bun_exclude() {
  local alt='' name
  while IFS= read -r name; do
    name=$(printf '%s' "$name" | sed 's/[][\\.^$*+?(){}|\/]/\\&/g')
    alt+="${alt:+|}$name"
  done < <(known "bun:$1")
  [ -n "$alt" ] && printf '^(?!.*(%s)).*$' "$alt"
  return 0
}

js() {
  command -v node >/dev/null || { echo "linux-ci.sh: js/remote-dom needs node (22 or newer) on PATH" >&2; exit 1; }
  local status=0 pattern
  for d in v4 remote-dom; do
    pattern=$(bun_exclude "$d")
    echo "==> js/$d ($(known "bun:$d" | wc -l) known failures skipped)"
    (cd "$native/js/$d" \
      && { bun install --frozen-lockfile >/dev/null 2>&1 || bun install --no-save; } \
      && if [ -n "$pattern" ]; then bun test -t "$pattern"; else bun test; fi) || status=1
  done
  return $status
}

packaging() {
  local status=0
  for t in scripts/tests/test_linux_bundle.py scripts/tests/test_bundle_audit.py \
           scripts/tests/test_signed_build.py packaging/tests/test_packaging.py; do
    echo "==> $t ($(known "py:$t" | wc -l) known failures skipped)"
    known "py:$t" | python3 "$native/scripts/linux-ci-unittest.py" "$native/$t" || status=1
  done
  return $status
}

bundle() {
  runtime_dir
  local out=${1:-$CARGO_TARGET_DIR/linux-ci-bundle}
  rm -rf "$out"
  echo "==> dev AppDir of $CARGO_TARGET_DIR/debug/powermove-native -> $out/Powermove"
  with_display "$native/packaging/linux/package-linux.sh" \
    --native "$CARGO_TARGET_DIR/debug/powermove-native" --dir "$out/Powermove" --dev --smoke
}

stage=${1:-}
[ $# -gt 0 ] && shift
case $stage in
  smoke) smoke ;;
  rust) rust "$@" ;;
  js) js ;;
  packaging) packaging ;;
  bundle) bundle "$@" ;;
  known) grep -v '^#' "$known_file" | sed '/^$/d' ;;
  *) sed -n '2,12p' "$0"; exit 2 ;;
esac
