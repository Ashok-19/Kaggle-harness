#!/usr/bin/env bash
# Headless smoke of the milestone 5–7 screens (kickoff, competition view, inbox, ideas &
# directions, plan) against `hk mock-serve` on a demo fixture (scripts/demo_fixture.py).
# Nothing real runs: the mock is read-only.
#
#   crates/hk-app/scripts/screens_smoke.sh               # screenshots 10–19 → docs/app-screenshots/
#   ONLY=14 crates/hk-app/scripts/screens_smoke.sh       # one shot
#
# Needs: Xvfb, ffmpeg, xdotool, the Mesa lavapipe Vulkan ICD, python3.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$ROOT"
OUT=${OUT:-$ROOT/docs/app-screenshots}
DISP=${DISP:-:96}
RUN=${XDG_RUNTIME_DIR:-/tmp}/hk-scr-smoke   # short: unix socket paths are limited to 108 bytes
TMP=$(mktemp -d)
mkdir -p "$OUT" "$RUN"

cargo build --release -q -p hk-app
cargo build -q -p harnessd
BIN=$ROOT/target/release/hk-app
HK=$ROOT/target/debug/hk
python3 "$ROOT/crates/hk-app/scripts/demo_fixture.py" "$TMP/demo" >/dev/null

PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  pkill -f "hk-app --socket $RUN/mock.sock" 2>/dev/null || true
  rm -rf "$TMP" "$RUN"
}
trap cleanup EXIT

Xvfb "$DISP" -screen 0 1920x1080x24 -nolisten tcp >/dev/null 2>&1 & PIDS+=($!)
"$HK" mock-serve --fixture "$TMP/demo" --socket "$RUN/mock.sock" --speed 2 --loop >"$TMP/mock.log" 2>&1 & PIDS+=($!)
for _ in $(seq 100); do [ -S "$RUN/mock.sock" ] && break; sleep 0.1; done
[ -S "$RUN/mock.sock" ] || { echo "FAIL: mock-serve did not start"; cat "$TMP/mock.log"; exit 1; }

export DISPLAY=$DISP XDG_CONFIG_HOME=$TMP/cfg XDG_STATE_HOME=$TMP/state
export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json   # Xvfb has no DRI3: software Vulkan
mkdir -p "$TMP/state/hk"

# layout.json for a shot: the setup is done, kickoffs are known, drafts are kept.
layout() { # $1 = kickoff.sel, $2 = right pane ("" = none)
  python3 - "$TMP/state/hk/layout.json" "$1" "$2" <<'EOF'
import json, sys
path, sel, pane = sys.argv[1:4]
l = {"setup_done": True, "window": {"width": 1680, "height": 1000, "maximized": False},
     "drafts": {"kickoff.slugs": "s5e3,spaceship-titanic,house-prices",
                "kickoff.url": "https://www.kaggle.com/competitions/playground-series-s5e4",
                "kickoff.goals": "Aim for the top 10%.\nNo external data.\nTry TabPFN early.\nGPU: at most 6 hours a week.",
                "compose:titanic": "Try a k-NN on the WCG residual set"}}
if sel: l["drafts"]["kickoff.sel"] = sel
# Side panes are competition tabs now: open them with --open comp:<slug>/<tab>.
json.dump(l, open(path, "w"))
EOF
}
win() {
  local w
  for _ in $(seq 100); do
    w=$(xdotool search --name 'hk$' 2>/dev/null | head -1)
    [ -n "$w" ] && { echo "$w"; return 0; }
    sleep 0.1
  done
  echo "FAIL: no hk-app window" >&2; cat "$TMP/app.log" >&2; exit 1
}
shot() {
  local w g
  w=$(win); g=$(xdotool getwindowgeometry --shell "$w")
  eval "$g"
  ffmpeg -loglevel error -y -f x11grab -video_size "${WIDTH}x${HEIGHT}" -i "$DISP+$X,$Y" -frames:v 1 "$OUT/$1.png"
  echo "  shot $1.png"
}
key() { xdotool key --clearmodifiers "$@"; sleep 0.6; }
start() { "$BIN" --socket "$RUN/mock.sock" --instance-socket "$RUN/app.sock" "$@" >"$TMP/app.log" 2>&1 & APP=$!; sleep 3.5; xdotool windowfocus --sync "$(win)"; sleep 0.4; }
stop() { kill "$APP" 2>/dev/null || true; wait "$APP" 2>/dev/null || true; sleep 0.3; }
want() { [ -z "${ONLY:-}" ] || [ "$ONLY" = "$1" ]; }

if want 10; then echo "10. kickoff: the composer (drafts kept)"; layout "" ""; start --open kickoff; shot 10-kickoff-composer; stop; fi
if want 11; then echo "11. kickoff: not entered (Open rules, Recheck)"; layout house-prices ""; start --open kickoff; sleep 1; shot 11-kickoff-not-entered; stop; fi
if want 12; then echo "12. kickoff: an interview round"; layout spaceship-titanic ""; start --open kickoff; sleep 1; shot 12-kickoff-interview; stop; fi
if want 13; then echo "13. kickoff: the approval form"; layout s5e3 ""; start --open kickoff; shot 13-kickoff-approval; stop; fi
if want 14; then echo "14. competition view"; layout "" ""; start --open comp:titanic/live; sleep 1.5; shot 14-competition; stop; fi
if want 15; then
  echo "15. competition: find and the Actions menu"; layout "" ""; start --open comp:titanic/live; sleep 1
  key ctrl+f; xdotool type --delay 40 "WCG"; sleep 0.6
  xdotool mousemove --window "$(win)" 1612 970 click 1; sleep 0.8   # the composer's "Actions ▾"
  shot 15-competition-find-actions; stop
fi
if want 16; then echo "16. inbox"; layout "" ""; start --open needs; key j; key j; shot 16-inbox; stop; fi
if want 17; then echo "17. ideas board"; layout "" ""; start --open comp:titanic/ideas; shot 17-ideas-board; stop; fi
if want 18; then
  echo "18. directions"; layout "" ""; start --open comp:titanic/ideas
  xdotool mousemove --window "$(win)" "${DIR_X:-512}" "${DIR_Y:-206}" click 1; sleep 0.8
  shot 18-ideas-directions; stop
fi
if want 19; then echo "19. plan pane"; layout "" ""; start --open comp:titanic/ideas; sleep 1; shot 19-plan-pane; stop; fi
echo "screens smoke: done"
