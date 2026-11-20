#!/usr/bin/env bash
# Generate macOS and web icons from the Polaris mark.
set -euo pipefail

cd "$(dirname "$0")/.."

ICON_SOURCE=assets/branding/polaris-icon.svg
WEB_PUBLIC=web/polaris-app/public
BUILD_DIR="$(mktemp -d)"
trap 'rm -rf "$BUILD_DIR"' EXIT
ICONSET_DIR="$BUILD_DIR/Polaris.iconset"
RASTER="$BUILD_DIR/polaris-icon.png"
mkdir -p "$ICONSET_DIR" "$WEB_PUBLIC"

rsvg-convert --width 1024 --height 1024 --output "$RASTER" "$ICON_SOURCE"

for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$RASTER" --out "$ICONSET_DIR/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$RASTER" --out "$ICONSET_DIR/icon_${size}x${size}@2x.png" >/dev/null
done

iconutil -c icns "$ICONSET_DIR" -o assets/branding/polaris.icns
magick "$RASTER" -define icon:auto-resize=48,32,16 "$WEB_PUBLIC/favicon.ico"

echo "generated macOS and web icons"
