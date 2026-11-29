#!/bin/sh
# Build oneCursor.app (needed: macOS only grants Bluetooth to bundles with
# NSBluetoothAlwaysUsageDescription, and TCC permissions attach to the bundle).
#
# Signing: first "Apple Development" identity by default (stable identity, so TCC grants
# survive rebuilds; macOS asks once for keychain access: choose "Always Allow").
# OC_SIGN_IDENTITY=- forces ad-hoc; OC_SIGN_IDENTITY=<hash> picks a specific identity.
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

cargo build --release -p onecursor

APP=target/oneCursor.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/onecursor "$APP/Contents/MacOS/onecursor"
[ -f assets/AppIcon.icns ] || swift scripts/make-icon.swift
cp assets/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>dev.onecursor.oneCursor</string>
  <key>CFBundleName</key><string>oneCursor</string>
  <key>CFBundleDisplayName</key><string>oneCursor</string>
  <key>CFBundleExecutable</key><string>onecursor</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSBluetoothAlwaysUsageDescription</key>
  <string>oneCursor turns this Mac into a Bluetooth keyboard and mouse for your phone or tablet.</string>
</dict>
</plist>
PLIST

IDENTITY="${OC_SIGN_IDENTITY:-auto}"
if [ "$IDENTITY" = "auto" ]; then
  IDENTITY=$(security find-identity -v -p codesigning 2>/dev/null | awk '/Apple Development/ {print $2; exit}')
fi
if [ -z "$IDENTITY" ]; then
  IDENTITY="-"
fi
codesign --force --sign "$IDENTITY" --identifier dev.onecursor.oneCursor "$APP"
echo "built $APP (signed with: $IDENTITY)"
