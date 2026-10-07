#!/usr/bin/env bash
# Generate macOS and web icon sizes from the original image.
set -euo pipefail

cd "$(dirname "$0")/.."

ICON_SOURCE=assets/branding/polaris-icon.png
ICONSET_DIR="$(mktemp -d)/Polaris.iconset"
mkdir -p "$ICONSET_DIR" web/polaris-app/public
trap 'rm -rf "$(dirname "$ICONSET_DIR")"' EXIT

for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$ICON_SOURCE" --out "$ICONSET_DIR/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$ICON_SOURCE" --out "$ICONSET_DIR/icon_${size}x${size}@2x.png" >/dev/null
done

iconutil -c icns "$ICONSET_DIR" -o assets/branding/polaris.icns
sips -z 128 128 "$ICON_SOURCE" --out web/polaris-app/public/polaris-icon.png >/dev/null

echo "generated macOS and web icons"
