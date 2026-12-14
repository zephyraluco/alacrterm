#!/usr/bin/env bash
# Linux smoke test after cargo build -p alacrterm. Requires Xvfb and xdotool.
set -eu
export XDG_RUNTIME_DIR=$(mktemp -d)
trap 'rm -rf -- "$XDG_RUNTIME_DIR"' EXIT
unset WAYLAND_DISPLAY
xvfb-run -a bash -ec '
export HOME="$XDG_RUNTIME_DIR"
target/debug/alacrterm &
pid=$!
trap "kill $pid 2>/dev/null || true" EXIT
window=$(timeout 30 xdotool search --sync --onlyvisible --pid "$pid" | head -1)
xdotool windowfocus "$window"
sleep 3
xdotool mousemove 640 400 click 1 sleep 0.5
xdotool key --delay 100 ctrl+shift+p
sleep 2
kill -0 "$pid"
'
