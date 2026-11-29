#!/usr/bin/env bash
# Opens Pica in a real X11 window and works it: resize from a corner, maximise
# and restore from the title strip, drag, a key press, quit (ADR-0026).
#
# Needs: Xvfb, openbox, xdotool, xdpyinfo, a Vulkan driver (Mesa's software one
# will do), and the binary built. Usage: test-linux-window.sh [path/to/pica]
set -euo pipefail

cd "$(dirname "$0")/.."
pica=$(realpath "${1:-target/debug/pica}")
work=$(mktemp -d)
export DISPLAY=:99 PICA_LOG_DIR="$work/log"

pids=()
cleanup() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
}
trap cleanup EXIT
fail() {
  echo "FAIL: $*" >&2
  cat "$work/log/pica.log" >&2 || true
  exit 1
}
# Runs a command until it succeeds, for at most ten seconds.
eventually() {
  for _ in $(seq 100); do "$@" && return 0; sleep 0.1; done
  return 1
}

Xvfb "$DISPLAY" -screen 0 1920x1200x24 >/dev/null 2>&1 &
pids+=($!)
eventually xdpyinfo >/dev/null 2>&1 || fail "no X server"
openbox >/dev/null 2>&1 &
pids+=($!)
sleep 1

cargo run -q --locked -p pica-core --example make_samples
mkdir "$work/photos"
cp samples/gradient.jpg samples/pattern.jpg "$work/photos/"
PICA_SMOKE_MS=120000 "$pica" "$work/photos" >/dev/null 2>&1 &
app=$!
pids+=("$app")

window() { id=$(xdotool search --name '^Pica' 2>/dev/null | head -n 1) && [ -n "$id" ]; }
eventually window || fail "no window"
eventually grep -q "first frame presented" "$work/log/pica.log" || fail "nothing drawn"
sleep 1

geometry() { eval "$(xdotool getwindowgeometry --shell "$id")"; }
size_is() { geometry && [ "${WIDTH}x${HEIGHT}" = "$1" ]; }
double_click_title() {
  sleep 1
  xdotool mousemove $((X + 300)) $((Y + 20))
  sleep 0.4
  xdotool click 1
  sleep 0.1
  xdotool click 1
}
# Presses at a point and drags by the given steps.
drag() {
  xdotool mousemove "$1" "$2"
  sleep 0.5
  xdotool mousedown 1
  sleep 0.3
  for _ in 1 2 3 4 5; do
    xdotool mousemove_relative -- "$3" "$4"
    sleep 0.15
  done
  xdotool mouseup 1
}

geometry
start="${WIDTH}x${HEIGHT}"
smaller="$((WIDTH - 200))x$((HEIGHT - 150))"
drag $((X + WIDTH - 2)) $((Y + HEIGHT - 2)) -40 -30
eventually size_is "$smaller" || fail "resize from $start gave ${WIDTH}x${HEIGHT}, not $smaller"
echo "ok: resized from $start to $smaller"

double_click_title
eventually size_is 1920x1200 || fail "maximise gave ${WIDTH}x${HEIGHT}"
echo "ok: maximised"
double_click_title
eventually size_is "$smaller" || fail "restore gave ${WIDTH}x${HEIGHT}"
echo "ok: restored"

sleep 1
geometry
from="$X,$Y"
drag $((X + 300)) $((Y + 20)) 20 10
moved() { geometry && [ "$X,$Y" != "$from" ]; }
eventually moved || fail "the title strip did not move the window"
echo "ok: moved from $from to $X,$Y"

xdotool windowactivate --sync "$id" 2>/dev/null || true
xdotool key Right
titled() { xdotool getwindowname "$id" | grep -q pattern.jpg; }
eventually titled || fail "the arrow key did not step: $(xdotool getwindowname "$id")"
echo "ok: stepped to the next photo"

xdotool key Escape
gone() { ! kill -0 "$app" 2>/dev/null; }
eventually gone || fail "Escape did not quit"
wait "$app" || fail "exit status $?"
echo "ok: quit cleanly"
