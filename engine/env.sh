# Source this file to use the pinned toolchain: `source engine/env.sh`
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$HOME/.bun/bin:$PATH"
# Shared compile cache across worktrees (https://github.com/kunobi-ninja/kache).
command -v kache >/dev/null 2>&1 && export RUSTC_WRAPPER=kache
# Keep the machine responsive and target/ small: several worktrees build at once on one machine.
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
export CARGO_INCREMENTAL=0
export CARGO_PROFILE_DEV_DEBUG=line-tables-only
# Our LGPL FFmpeg build (engine/third_party/ffmpeg), shared across worktrees.
if [[ "$(uname -s)" == "Linux" ]]; then
  export PM_FFMPEG_DIR="${PM_FFMPEG_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/powermove-engine/ffmpeg/out}"
  # The pinned transcribe.cpp runtime (apps/native/scripts/linux-transcribe-runtime.sh).
  PM_TRANSCRIBE_RUNTIME="${PM_TRANSCRIBE_RUNTIME:-${XDG_CACHE_HOME:-$HOME/.cache}/powermove-engine/transcribe/0.3.1-cpu-vulkan}"
else
  export PM_FFMPEG_DIR="${PM_FFMPEG_DIR:-$HOME/Library/Caches/powermove-engine/ffmpeg/out}"
fi
