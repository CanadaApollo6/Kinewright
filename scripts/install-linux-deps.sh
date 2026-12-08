#!/usr/bin/env bash
# Install the Debian/Ubuntu or Arch-family packages required to build Kinewright.
# The pacman path supports Arch Linux, CachyOS, Omarchy, and their derivatives.
# Run from a fresh clone before scripts/setup-ffmpeg.sh.
set -euo pipefail

apt_packages=(
    build-essential
    g++
    libstdc++-13-dev
    libstdc++-14-dev
    cmake
    pkg-config
    nasm
    libx264-dev
    libx265-dev
    libdav1d-dev
    libaom-dev
    libmp3lame-dev
    zlib1g-dev
    libvpx-dev
    libfreetype-dev
    libharfbuzz-dev
    libpulse-dev
    libxcb1-dev
    libxcb-shm0-dev
    libxcb-shape0-dev
    libxcb-xfixes0-dev
    python3
    xz-utils
    libasound2-dev
    libclang-dev
    libgtk-3-dev
    libvulkan-dev
    glslc
    mesa-vulkan-drivers
    libx11-dev
    libxrandr-dev
    libxi-dev
    libxcursor-dev
    libxkbcommon-dev
    libxkbcommon-x11-dev
    libwayland-dev
    libegl1-mesa-dev
    patchelf
    xvfb
    x11-xserver-utils
)

if [[ "${1:-}" == --print-apt-packages ]]; then
    printf '%s\n' "${apt_packages[@]}"
    exit 0
fi
if [[ $# -ne 0 ]]; then
    echo 'Usage: install-linux-deps.sh [--print-apt-packages]' >&2
    exit 2
fi

run_as_root() {
    if [[ "${EUID}" -eq 0 ]]; then
        "$@"
    else
        sudo "$@"
    fi
}

if command -v apt-get >/dev/null 2>&1; then
    packages=("${apt_packages[@]}")

    run_as_root apt-get update
    if [[ "${EUID}" -eq 0 ]]; then
        DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${packages[@]}"
    else
        sudo DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${packages[@]}"
    fi
elif command -v pacman >/dev/null 2>&1; then
    distro_name='an Arch-family system'
    if [[ -r /etc/os-release ]]; then
        # PRETTY_NAME is informational only; package-manager detection controls
        # the installation path.
        distro_name="$(. /etc/os-release && printf '%s' "${PRETTY_NAME:-$distro_name}")"
    fi
    echo "Installing Linux build dependencies for $distro_name."

    packages=(
        base-devel
        clang
        cmake
        pkgconf
        nasm
        x264
        x265
        dav1d
        aom
        lame
        zlib
        libvpx
        freetype2
        harfbuzz
        libpulse
        libxcb
        python
        xz
        alsa-lib
        gtk3
        vulkan-headers
        vulkan-icd-loader
        shaderc
        spirv-headers
        vulkan-swrast
        libx11
        libxrandr
        libxi
        libxcursor
        libxkbcommon
        libxkbcommon-x11
        wayland
        mesa
        patchelf
        xorg-server-xvfb
        xorg-xrandr
    )

    run_as_root pacman -Syu --needed --noconfirm "${packages[@]}"
else
    echo 'install-linux-deps.sh supports Debian/Ubuntu (apt-get) and Arch Linux/CachyOS/Omarchy (pacman).' >&2
    exit 1
fi

echo 'Linux build dependencies are installed.'
