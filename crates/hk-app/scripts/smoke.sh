#!/usr/bin/env bash
# Headless smoke test of hk-app against `hk mock-serve` (Xvfb + lavapipe, nothing real runs).
#
#   crates/hk-app/scripts/smoke.sh            # screenshots → docs/app-screenshots/, bench gate
#   NO_SHOTS=1 crates/hk-app/scripts/smoke.sh # bench gate only
#
# Checks: the setup wizard opens on first run; a second launch only focuses the first (single
# instance); the shell, palette, cheat sheet, inbox, ledger pane and settings render; first
# frame < 300 ms (median of 5 warm runs) and 0 frames / ~0 CPU while idle.
# Needs: Xvfb, ffmpeg, xdotool, the Mesa lavapipe Vulkan ICD. Builds hk-app (release) and hk.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$ROOT"
OUT=${OUT:-$ROOT/docs/app-screenshots}
DISP=${DISP:-:97}
RUN=${XDG_RUNTIME_DIR:-/tmp}/hk-app-smoke   # short: unix socket paths are limited to 108 bytes
TMP=$(mktemp -d)
IDLE_SECS=${IDLE_SECS:-20}
mkdir -p "$OUT" "$RUN"

cargo build --release -q -p hk-app
cargo build -q -p harnessd
BIN=$ROOT/target/release/hk-app
HK=$ROOT/target/debug/hk

PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  pkill -f "hk-app --socket $RUN/mock.sock" 2>/dev/null || true
  rm -rf "$TMP" "$RUN"
}
trap cleanup EXIT

Xvfb "$DISP" -screen 0 1920x1080x24 -nolisten tcp >/dev/null 2>&1 & PIDS+=($!)
"$HK" mock-serve --fixture fixtures/titanic --socket "$RUN/mock.sock" --speed 8 >"$TMP/mock.log" 2>&1 & PIDS+=($!)
for _ in $(seq 100); do [ -S "$RUN/mock.sock" ] && break; sleep 0.1; done
[ -S "$RUN/mock.sock" ] || { echo "FAIL: mock-serve did not start"; cat "$TMP/mock.log"; exit 1; }

export DISPLAY=$DISP XDG_CONFIG_HOME=$TMP/cfg XDG_STATE_HOME=$TMP/state
export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json   # Xvfb has no DRI3: software Vulkan
app() { exec "$BIN" --socket "$RUN/mock.sock" --instance-socket "$RUN/app.sock" "$@"; }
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
  [ -n "${NO_SHOTS:-}" ] && return 0
  local w g
  w=$(win); g=$(xdotool getwindowgeometry --shell "$w")
  eval "$g"
  ffmpeg -loglevel error -y -f x11grab -video_size "${WIDTH}x${HEIGHT}" -i "$DISP+$X,$Y" -frames:v 1 "$OUT/$1.png"
  echo "  shot $1.png"
}
key() { xdotool key --clearmodifiers "$@"; sleep 0.6; }
start() { app "$@" >"$TMP/app.log" 2>&1 & APP=$!; sleep 3; xdotool windowfocus --sync "$(win)"; sleep 0.3; }
stop() { kill "$APP" 2>/dev/null || true; wait "$APP" 2>/dev/null || true; sleep 0.3; }

echo "1. first run: the setup wizard"
start
sleep 2   # the checks run locally (claude, kaggle, gh, bwrap, python)
shot 01-setup-wizard
if timeout 5 "$BIN" --socket "$RUN/mock.sock" --instance-socket "$RUN/app.sock" 2>&1 | grep -q "already running"; then
  echo "  single instance: the second launch focused the first and exited"
else
  echo "FAIL: second launch did not defer to the first"; exit 1
fi
stop

echo "2. the shell"
start --open overview
sleep 4   # let the replay land
shot 02-overview
key ctrl+1; sleep 1.5; shot 03-competition
key ctrl+l; shot 04-ledger-pane; key ctrl+w
key ctrl+k; xdotool type --delay 40 "tra"; sleep 0.5; shot 05-palette; key Escape
key shift+slash; shot 06-cheatsheet; key Escape
key ctrl+i; shot 07-inbox
key ctrl+k; xdotool type --delay 30 "transcript width"; key Return; shot 08-settings-search-highlight
stop

echo "3. light theme"
mkdir -p "$TMP/cfg/hk"
sed -i 's/^theme = "dark"/theme = "light"/' "$TMP/cfg/hk/app.toml"
start --open comp:titanic
sleep 2; key ctrl+l; shot 09-light-competition
stop
sed -i 's/^theme = "light"/theme = "dark"/' "$TMP/cfg/hk/app.toml"

echo "4. bench: first frame (5 warm runs) and idle"
FF=()
for i in 1 2 3 4 5 6; do
  r=$( (app --open overview --bench startup) 2>/dev/null | sed -n 's/^BENCH //p')
  ms=$(echo "$r" | python3 -c 'import json,sys; print(json.load(sys.stdin)["main_to_first_draw_ms"])')
  [ "$i" -gt 1 ] && FF+=("$ms")   # the first run warms the caches
done
median=$(printf '%s\n' "${FF[@]}" | sort -n | sed -n '3p')
echo "  first frame (ms): ${FF[*]} → median $median"
idle=$( (HK_BENCH_SECS=$IDLE_SECS HK_BENCH_SETTLE=4 app --open comp:titanic --bench idle) 2>/dev/null | sed -n 's/^BENCH //p')
echo "  idle: $idle"
python3 - "$median" "$idle" <<'EOF'
import json, sys
median = float(sys.argv[1]); idle = json.loads(sys.argv[2])
ok = True
if median >= 300: print(f"FAIL: first frame median {median} ms >= 300"); ok = False
if idle["frames"] > 0: print(f"FAIL: {idle['frames']} frames while idle"); ok = False
if idle["cpu_ms_per_min"] > 10: print(f"FAIL: {idle['cpu_ms_per_min']:.1f} ms CPU per minute idle"); ok = False
print("smoke: ok" if ok else "smoke: FAILED")
sys.exit(0 if ok else 1)
EOF
