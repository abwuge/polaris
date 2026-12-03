#!/usr/bin/env bash
# Package Polaris desktop binaries into a local macOS .app bundle.
set -euo pipefail

cd "$(dirname "$0")/.."

APP_DIR="${1:-target/release/Polaris.app}"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"

if [[ ! -x target/release/polaris-ui || ! -x target/release/polaris-server ]]; then
  echo "missing release binaries; run: cargo build -p polaris-server -p polaris-ui --release" >&2
  exit 1
fi

rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$RESOURCES_DIR"

install -m 755 target/release/polaris-ui "$MACOS_DIR/polaris-ui"
install -m 755 target/release/polaris-server "$MACOS_DIR/polaris-server"
install -m 644 assets/branding/polaris.icns "$RESOURCES_DIR/Polaris.icns"

cat > "$CONTENTS_DIR/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Polaris</string>
  <key>CFBundleExecutable</key>
  <string>polaris-ui</string>
  <key>CFBundleIdentifier</key>
  <string>top.hxwu.polaris</string>
  <key>CFBundleIconFile</key>
  <string>Polaris.icns</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Polaris</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleURLTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeRole</key>
      <string>Viewer</string>
      <key>CFBundleURLName</key>
      <string>top.hxwu.polaris.conversation</string>
      <key>CFBundleURLSchemes</key>
      <array>
        <string>polaris</string>
      </array>
    </dict>
  </array>
  <key>CFBundleVersion</key>
  <string>0.1.0</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
EOF

echo "packaged $APP_DIR"
