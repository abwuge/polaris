#!/usr/bin/env bash
set -euo pipefail
sudo apt-get update
sudo apt-get install -y \
    libdbus-1-dev \
    libfontconfig1-dev \
    libwebkit2gtk-4.1-dev \
    libwayland-dev \
    libx11-dev \
    libx11-xcb-dev \
    libxcb1-dev \
    libxcb-shape0-dev \
    libxcb-xfixes0-dev \
    libxcursor-dev \
    libxkbcommon-dev \
    libxkbcommon-x11-dev \
    xinput \
    pkg-config
