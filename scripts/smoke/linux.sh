#!/usr/bin/env bash
# Run with a session bus. No user profile, books, DISPLAY or compositor required.
set -euo pipefail
cd "$(dirname "$0")/../.."
bin=$(realpath "${1:-target/release/torto}")
out=$(realpath -m "${2:-$(mktemp -d)}")
mkdir -p "$out"
XDG_RUNTIME_DIR=$(mktemp -d)
trap 'rm -rf "$XDG_RUNTIME_DIR"' EXIT
export XDG_RUNTIME_DIR
export XDG_CONFIG_HOME="$out/config" XDG_DATA_HOME="$out/data" XDG_CACHE_HOME="$out/cache"
export HOME="$out/home"
mkdir -p "$HOME"
unset WAYLAND_DISPLAY DISPLAY
node scripts/smoke/fixtures.mjs "$out/books"
book="$out/books/测试 书籍.epub"
mv "$out/books/startup.epub" "$book"
pdf="$out/books/startup.pdf"

# A window manager handles maximize/minimize and focus on Xvfb.
xvfb-run -a -s '-screen 0 1440x960x24' bash -eu -o pipefail -s -- "$bin" "$out" "$book" "$pdf" <<'X11'
bin=$1 out=$2 book=$3 pdf=$4
openbox >"$out/openbox.log" 2>&1 &
wm=$!
trap 'kill "$wm" 2>/dev/null || true' EXIT
TORTO_SMOKE_RESIZE=1 TORTO_SMOKE_SECOND_BOOK="$pdf" timeout 80 "$bin" --smoke-test "$out/x11" "$book" 2>&1 | tee "$out/x11.log"
grep -q 'protocol=x11' "$out/x11.log"
grep -q 'multi-window-passed' "$out/x11.log"

# Ordinary startup uses the data lock and IPC, unlike --smoke-test.
"$bin" "$book" >"$out/normal.log" 2>&1 &
primary=$!
trap 'kill "$primary" "$wm" 2>/dev/null || true' EXIT
windows() { xdotool search --onlyvisible --class '^org\.tortotech\.torto$' | sort -n || true; }
await_count() {
    for _ in {1..200}; do
        kill -0 "$primary"
        if [[ $(windows | wc -l) == "$1" ]]; then return; fi
        sleep 0.1
    done
    cat "$out/normal.log" >&2
    echo "Expected $1 visible Torto windows" >&2
    exit 1
}
await_count 2
before=$(windows)
timeout 8 "$bin" "$book"
timeout 8 "$bin" "$pdf"
await_count 3
[[ $(comm -12 <(echo "$before" | sort) <(windows | sort) | wc -l) == 2 ]]
timeout 8 "$bin"
shelf=$(xdotool search --onlyvisible --class '^org\.tortotech\.torto$' | while read -r id; do
    if [[ $(xdotool getwindowname "$id") == Torto ]]; then echo "$id"; fi
done)
# IPC returns before the window manager processes the activation request.
for _ in {1..100}; do
    if [[ $(xdotool getactivewindow) == "$shelf" ]]; then break; fi
    sleep 0.05
done
[[ $(xdotool getactivewindow) == "$shelf" ]]
close_window() { wmctrl -ic "$(printf '0x%x' "$1")"; }
close_window "$shelf"
await_count 2
timeout 8 "$bin"
await_count 3
for id in $(windows); do
    close_window "$id"
done
timeout 15 tail --pid="$primary" -f /dev/null
wait "$primary"
X11

# No XWayland. A Wayland surface must actually present the book.
export WAYLAND_DISPLAY=torto-test
weston --backend=headless-backend.so --use-pixman --socket="$WAYLAND_DISPLAY" --width=1440 --height=960 --idle-time=0 >"$out/weston.log" 2>&1 &
weston_pid=$!
trap 'kill "$weston_pid" 2>/dev/null || true; rm -rf "$XDG_RUNTIME_DIR"' EXIT
for _ in {1..100}; do
    if [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]; then break; fi
    sleep 0.1
done
[[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]] || { cat "$out/weston.log"; exit 1; }
TORTO_GPU_BACKEND=vulkan TORTO_SMOKE_SECOND_BOOK="$book" timeout 80 "$bin" --smoke-test "$out/wayland" "$pdf" 2>&1 | tee "$out/wayland.log"
grep -q 'protocol=wayland' "$out/wayland.log"
grep -q 'multi-window-passed' "$out/wayland.log"
