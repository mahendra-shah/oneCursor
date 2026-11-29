#!/bin/sh
# Launch oneCursor.app via LaunchServices (so macOS attributes Bluetooth and
# Accessibility permissions to oneCursor itself, not to your terminal) and follow its log.
#   scripts/run-macos.sh doctor|advertise|demo|run [options]
#   scripts/run-macos.sh stop
set -eu
cd "$(dirname "$0")/.."
APP="$PWD/target/oneCursor.app"
LOG="$PWD/target/onecursor.log"

pkill -INT -f "oneCursor.app/Contents/MacOS/onecursor" 2>/dev/null && sleep 1 || true
[ "${1:-}" = "stop" ] && { echo "stopped"; exit 0; }

[ -d "$APP" ] || scripts/bundle-macos.sh
: > "$LOG"
open -n "$APP" --args "$@" --log "$LOG"
echo "oneCursor started ($*). Log: $LOG   (Ctrl+C stops following; 'scripts/run-macos.sh stop' quits the app)"
exec tail -f "$LOG"
