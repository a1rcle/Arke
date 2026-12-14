#!/bin/sh
# Installs what a Linux release build needs, as root. The release builds in an AlmaLinux 9
# container: its C library (glibc 2.34) is the oldest of the systems Arke supports
# (packaging/linux/README.md), and a program built against it runs on all the newer ones.
# Debian and Ubuntu work too, for building on your own machine.
#
# The libraries are GPUI's (X11, Wayland, fonts, Vulkan); the program links to xcb, xkbcommon and
# xkbcommon-x11 and loads Wayland's and Vulkan's when it runs (nfpm.yaml's depends). bundle.sh
# runs the program it packages, so the linked ones are needed at run time too. GStreamer's are
# for arke-video-host, Quick Look's video player (crates/video-host), the one program linking it.
set -eu
if command -v dnf >/dev/null 2>&1; then
    dnf -y install dnf-plugins-core
    # libxkbcommon-x11-devel and a few others are in CodeReady Builder.
    dnf config-manager --set-enabled crb
    dnf -y install gcc gcc-c++ make git pkgconf-pkg-config tar gzip zstd findutils \
        alsa-lib-devel fontconfig-devel freetype-devel wayland-devel libxkbcommon-devel \
        libxkbcommon-x11-devel libxcb-devel vulkan-loader-devel openssl-devel libzstd-devel \
        gstreamer1-devel gstreamer1-plugins-base-devel
else
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y --no-install-recommends \
        ca-certificates curl git gcc g++ make pkg-config xz-utils zstd \
        libasound2-dev libfontconfig-dev libfreetype-dev libwayland-dev libxkbcommon-x11-dev \
        libx11-xcb-dev libxcb1-dev libvulkan-dev libssl-dev libzstd-dev \
        libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
fi
