#!/usr/bin/env bash
# Records the README tour: hk-app driven by real mouse clicks and keystrokes on a private Xvfb display, against
# the read-only `hk mock-serve` demo fixture. Then makes docs/demo.gif from it.
#   crates/hk-app/scripts/record_demo.sh
# Needs: Xvfb, xdotool, ffmpeg, python3, the Mesa lavapipe Vulkan ICD, hk and hk-app on PATH.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
OUT=${OUT:-$ROOT/target/demo}; mkdir -p "$OUT"
DISP=:95
TMP=$(mktemp -d)
RUN=$TMP/run; mkdir -p "$RUN"
HK=$(command -v hk); BIN=$(command -v hk-app)
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done; [ -n "${APP:-}" ] && kill "$APP" 2>/dev/null; sleep 0.5; rm -rf "$TMP"; }
trap cleanup EXIT
python3 "$ROOT/crates/hk-app/scripts/demo_fixture.py" "$TMP/demo" >/dev/null
Xvfb $DISP -screen 0 1680x1000x24 -nolisten tcp >/dev/null 2>&1 & PIDS+=($!)
"$HK" mock-serve --fixture "$TMP/demo" --socket "$RUN/demo.sock" --speed 2 --loop >"$TMP/mock.log" 2>&1 & PIDS+=($!)
for _ in $(seq 100); do [ -S "$RUN/demo.sock" ] && break; sleep 0.1; done
sleep 3
export DISPLAY=$DISP XDG_CONFIG_HOME=$TMP/cfg XDG_STATE_HOME=$TMP/state
export XCURSOR_THEME=DMZ-White XCURSOR_SIZE=36
export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json
mkdir -p "$TMP/state/hk" "$TMP/cfg/hk"
printf '[appearance]\ntheme = "dark"\n' > "$TMP/cfg/hk/app.toml"
echo '{"setup_done": true, "window": {"width": 1680, "height": 1000, "maximized": false}}' > "$TMP/state/hk/layout.json"
"$BIN" --socket "$RUN/demo.sock" --instance-socket "$RUN/app.sock" --open overview >"$TMP/app.log" 2>&1 & APP=$!
w=""; for _ in $(seq 100); do w=$(xdotool search --name 'hk$' 2>/dev/null | head -1); [ -n "$w" ] && break; sleep 0.1; done
[ -n "$w" ] || { echo "no window"; tail "$TMP/app.log"; exit 1; }
sleep 2; vw=$(xdotool search --onlyvisible --name "hk$" | head -1); xdotool windowfocus "$vw"; xdotool mousemove 840 520; sleep 3
ffmpeg -loglevel error -y -f x11grab -framerate 15 -video_size 1680x1000 -i $DISP+0,0 -c:v libx264 -preset veryfast -crf 18 -pix_fmt yuv420p "$OUT/raw.mp4" & FF=$!
k() { xdotool key --delay 120 "$@"; }
t() { xdotool type --delay 90 "$1"; }
# glide X Y: move the pointer there smoothly, like a hand would
glide() {
  eval "$(xdotool getmouselocation --shell)"
  local n=28 i
  for i in $(seq 1 $n); do
    xdotool mousemove $(( X + ($1 - X) * i / n )) $(( Y + ($2 - Y) * i / n )); sleep 0.012
  done
}
click() { glide "$1" "$2"; sleep 0.25; xdotool click 1; sleep "${3:-3}"; }
wheel() { glide "$1" "$2"; xdotool click --repeat "$4" --delay 140 "$3"; sleep "${5:-1.5}"; }
sleep 2.5                                   # overview
click 80 78 3                               # Needs you
wheel 1000 600 5 4 2                        #   scroll the open decisions
click 58 194 3.5                            # s5e3: the kickoff contract
click 62 236 3                              # titanic: progress, CV vs LB
click 513 158 3.5                           #   trajectory tree
click 565 74 3                              #   live transcript
wheel 760 450 4 4 2.5                       #   scroll back through the run
click 486 74 3                              #   ideas and plan
wheel 1000 600 5 4 2                        #   scroll the plan diff
click 620 74 3                              #   more: records, jobs, prompts
k ctrl+k; sleep 1; t "ledger"; sleep 1.5; k Escape; sleep 0.8   # command palette
click 75 116 3                              # back to the overview
kill -INT $FF; wait $FF 2>/dev/null
tail -3 "$TMP/app.log"
ffmpeg -loglevel error -y -ss 0.5 -i "$OUT/raw.mp4" -vf "fps=12,scale=1400:-2:flags=lanczos,split[a][b];[a]palettegen=max_colors=128:stats_mode=diff[p];[b][p]paletteuse=dither=none:diff_mode=rectangle" -loop 0 "$ROOT/docs/demo.gif"
echo "wrote $ROOT/docs/demo.gif"
