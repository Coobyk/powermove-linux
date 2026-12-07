#!/bin/bash
# Installs what a Linux developer build of powermove-native needs on Ubuntu
# 22.04/24.04 (or Debian): system packages for GPUI (X11, Wayland, Vulkan),
# audio, the pinned FFmpeg build (engine/third_party/ffmpeg/build.sh), bindgen,
# the dev bundle (patchelf), plus bun 1.3.14 and the pinned Rust toolchain.
#   apps/native/scripts/linux-deps.sh            # install everything missing
#   apps/native/scripts/linux-deps.sh --check    # report only, install nothing
set -euo pipefail
repo=$(cd "$(dirname "$0")/../../.." && pwd)
bun_version=$(sed -n 's/.*"packageManager": "bun@\([0-9.]*\)".*/\1/p' "$repo/package.json")
rust_version=$(sed -n 's/^channel = "\(.*\)"/\1/p' "$repo/apps/native/rust-toolchain.toml")
check=0
[ "${1:-}" = "--check" ] && check=1

packages=(
  # compilers, bindgen, build tools
  build-essential clang libclang-dev pkg-config cmake ninja-build python3 git curl unzip xz-utils
  # pinned FFmpeg build (nasm on x86_64; libva-dev enables VAAPI)
  nasm autoconf automake libtool libva-dev
  # GPUI: X11/XCB, Wayland, keyboard, fonts
  libx11-dev libx11-xcb-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
  libwayland-dev libfontconfig1-dev libfreetype-dev libzstd-dev libssl-dev
  # GPU: Vulkan loader/headers, Mesa drivers (vendor drivers come from the GPU stack)
  libvulkan-dev mesa-vulkan-drivers vulkan-tools
  # audio
  libasound2-dev
  # extension pages (WebKitGTK 4.1 on GTK 3; sandboxed with bubblewrap)
  libwebkit2gtk-4.1-dev bubblewrap xdg-dbus-proxy
  # dev bundle: point powermove-native's runpath at the bundled FFmpeg;
  # ffmpeg/ffprobe are a system fallback for software-encoded exports
  patchelf ffmpeg
  # run time: text in frames is read by the `tesseract` command (English data);
  # without it text detection finds nothing. `gpick` is the standalone X11
  # colour picker used when the desktop portal has no PickColor implementation.
  tesseract-ocr tesseract-ocr-eng gpick
)

# NVIDIA's NVENC runtime is separate from the compute driver on Ubuntu and
# versioned after the driver. Install the matching package when this machine
# has an NVIDIA driver; systems with other GPUs do not need it.
if command -v nvidia-smi >/dev/null 2>&1; then
  nvidia_major=$(nvidia-smi --query-gpu=driver_version --format=csv,noheader 2>/dev/null | head -n1 | cut -d. -f1)
  if [ -n "$nvidia_major" ] && apt-cache show "libnvidia-encode-$nvidia_major" >/dev/null 2>&1; then
    packages+=("libnvidia-encode-$nvidia_major")
  fi
fi

if ! command -v dpkg-query >/dev/null; then
  echo "linux-deps.sh: no dpkg; install the equivalents of: ${packages[*]}" >&2
  exit 1
fi
missing=()
for p in "${packages[@]}"; do
  dpkg-query -W -f='${Status}' "$p" 2>/dev/null | grep -q "install ok installed" || missing+=("$p")
done
status=0
if [ ${#missing[@]} -gt 0 ]; then
  if [ $check = 1 ]; then
    echo "missing apt packages: ${missing[*]}"; status=1
  else
    sudo=; [ "$(id -u)" = 0 ] || sudo=sudo
    $sudo apt-get update
    DEBIAN_FRONTEND=noninteractive $sudo apt-get install -y --no-install-recommends "${missing[@]}"
  fi
else
  echo "apt packages: ok"
fi

export PATH="$HOME/.bun/bin:$HOME/.cargo/bin:$PATH"
have_bun=$(command -v bun >/dev/null && bun --version || true)
if [ "$have_bun" = "$bun_version" ]; then
  echo "bun $bun_version: ok"
elif [ $check = 1 ]; then
  echo "bun $bun_version: missing (found '${have_bun:-none}')"; status=1
else
  curl -fsSL https://bun.sh/install | bash -s "bun-v$bun_version"
fi

if ! command -v rustup >/dev/null; then
  if [ $check = 1 ]; then
    echo "rustup: missing"; status=1
  else
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
  fi
fi
if command -v rustup >/dev/null; then
  if rustup toolchain list | grep -q "^$rust_version"; then
    echo "rust $rust_version: ok"
  elif [ $check = 1 ]; then
    echo "rust $rust_version: missing"; status=1
  else
    rustup toolchain install "$rust_version" --profile minimal --component clippy,rustfmt
  fi
fi
[ $check = 1 ] || echo "Add \$HOME/.bun/bin and \$HOME/.cargo/bin to PATH (source engine/env.sh adds both)."
exit $status
