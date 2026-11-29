#!/bin/sh
# Build, sign and install oneCursor into /Applications, then start it.
# Settings live in ~/Library/Application Support/oneCursor and survive reinstalls.
# Permissions also survive because the app keeps the same signing identity and bundle id.
set -eu
cd "$(dirname "$0")/.."

scripts/bundle-macos.sh

DEST=/Applications/oneCursor.app
# Quit a running copy first; it releases everything on the devices before exiting.
pkill -INT -f "oneCursor.app/Contents/MacOS/onecursor" 2>/dev/null && sleep 1 || true

if [ -d "$DEST" ]; then
  rm -rf "$DEST"
fi
ditto target/oneCursor.app "$DEST"
open "$DEST"
echo "installed $DEST and started it. Log: ~/Library/Logs/oneCursor.log"
