#!/usr/bin/env bash
# E2E driver: run one .hks phase script through hk-app (e2e build, --instance e2e) on private Xvfb :97.
set -uo pipefail
D=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$D/../../../../.." && pwd)
BIN=${BIN:-$ROOT/target/release/hk-app}   # build it with: cargo build --release -p hk-app --features e2e
DISP=:97
if ! xdpyinfo -display $DISP >/dev/null 2>&1; then
  Xvfb $DISP -screen 0 1920x1080x24 -nolisten tcp >/dev/null 2>&1 & echo $! > $OUTD/xvfb.pid; sleep 1
fi
export DISPLAY=$DISP VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json HK_E2E_OUT=$OUTD/out HK_E2E_SHOT=external
OUTD=${OUTD:-$D/.run}; mkdir -p "$OUTD/app/cfg" "$OUTD/app/state" "$OUTD/out" "$OUTD/shots"
export XDG_CONFIG_HOME=$OUTD/app/cfg XDG_STATE_HOME=$OUTD/app/state
( while :; do for r in $OUTD/out/*.shot-request; do [ -e "$r" ] || continue; n=$(basename "$r" .shot-request)
    w=$(xdotool search --class kaggle-harness 2>/dev/null | head -1); [ -z "$w" ] && w=$(xdotool search --name 'hk' 2>/dev/null | head -1)
    sleep 0.4; [ -n "$w" ] && xwd -silent -id "$w" | ffmpeg -loglevel error -y -f xwd_pipe -i - -frames:v 1 "$OUTD/shots/$n.png"; rm -f "$r"; done; sleep 0.1; done ) & SH=$!
name=$(basename "$1" .hks)
timeout ${TMO:-1800} "$BIN" --instance e2e --script "$1" --state-out "$OUTD/out/$name.state.json" > "$OUTD/out/$name.log" 2>&1; code=$?
kill $SH 2>/dev/null
python3 -c 'import json,sys; s=json.load(open(sys.argv[1])); print("result:", s.get("result")); print("service:", s.get("service")); print("errors:", s.get("errors")[-3:] if s.get("errors") else []); print("toasts:", s.get("toasts"))' "$OUTD/out/$name.state.json" 2>/dev/null
grep '^e2e:' "$OUTD/out/$name.log" | tail -${TAILN:-15}
echo "exit $code"
