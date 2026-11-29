#!/bin/sh
# Renders the oneCursor app icon (drawn in crates/oc-macos/src/logo.rs, the same code
# the window and menu bar use) and packs assets/AppIcon.icns + assets/AppIcon-1024.png.
#
#   scripts/make-icon.sh            (run from the repo root)
set -eu
cargo build --release -p onecursor
tmp="$(mktemp -d)/AppIcon.iconset"
target/release/onecursor make-icon "$tmp"
iconutil -c icns "$tmp" -o assets/AppIcon.icns
cp "$tmp/icon_512x512@2x.png" assets/AppIcon-1024.png
echo "wrote assets/AppIcon.icns and assets/AppIcon-1024.png"
