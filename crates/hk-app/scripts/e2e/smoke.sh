#!/usr/bin/env bash
# Smoke test of the e2e automation hook (G51): build hk-app with `--features e2e`, run
# smoke.hks against `hk mock-serve` (the recorded Titanic fixture, copied) on a private Xvfb
# display, and check that
#   - the script passes: writes come back refused by the read-only mock, notes are accepted;
#   - the refusal rule holds: a socket without an `e2e` path component is refused (exit 2);
#   - the release build has no hook (--script is an error).
# Screenshots the script asks for land in $OUT (default docs/app-screenshots/) as PNG.
#
#   crates/hk-app/scripts/e2e/smoke.sh
#   SKIP_BUILD=1 OUT=/tmp/shots crates/hk-app/scripts/e2e/smoke.sh
#
# Needs: Xvfb, xwd, xdotool (window lookup only), ffmpeg, the Mesa lavapipe Vulkan ICD. Never touches display :0 or hk.service.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../../../.." && pwd)
cd "$ROOT"
OUT=${OUT:-$ROOT/docs/app-screenshots}
DISP=${DISP:-:95}
RUN=${XDG_RUNTIME_DIR:-/tmp}/hk-e2e-smoke   # the `e2e` component lets the hook run here
TMP=$(mktemp -d)
mkdir -p "$OUT" "$RUN"

if [ -z "${SKIP_BUILD:-}" ]; then
  cargo build -q -p hk-app --features e2e
  cargo build -q --release -p hk-app
  cargo build -q -p harnessd
fi
BIN=$ROOT/target/debug/hk-app
REL=$ROOT/target/release/hk-app
HK=$ROOT/target/debug/hk

PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done; rm -rf "$TMP" "$RUN"; }
trap cleanup EXIT

fail() { echo "FAIL: $*"; exit 1; }

# 1. The release app has no hook.
if "$REL" --script "$ROOT/crates/hk-app/scripts/e2e/smoke.hks" >"$TMP/rel.log" 2>&1; then fail "the release build accepted --script"; fi
grep -q "e2e feature" "$TMP/rel.log" || fail "release: unexpected message: $(cat "$TMP/rel.log")"
echo "ok: the release build refuses --script"

# 2. The refusal rule: not the default socket, not a socket without an e2e component.
export XDG_CONFIG_HOME=$TMP/cfg XDG_STATE_HOME=$TMP/state
mkdir -p "$TMP/plain"
set +e
"$BIN" --script "$ROOT/crates/hk-app/scripts/e2e/smoke.hks" --socket "$TMP/plain/mock.sock" --instance-socket "$TMP/plain/app.sock" >"$TMP/ref1.log" 2>&1; c1=$?
"$BIN" --script "$ROOT/crates/hk-app/scripts/e2e/smoke.hks" --instance-socket "$TMP/plain/app2.sock" >"$TMP/ref2.log" 2>&1; c2=$?
set -e
[ "$c1" = 2 ] && grep -q "refusing" "$TMP/ref1.log" || fail "a plain --socket was not refused (exit $c1): $(cat "$TMP/ref1.log")"
[ "$c2" = 2 ] && grep -q "refusing" "$TMP/ref2.log" || fail "the default socket was not refused (exit $c2): $(cat "$TMP/ref2.log")"
echo "ok: the hook refuses a plain socket and the default instance"

# 3. The script against the mock.
FX=$TMP/fx
cp -r "$ROOT/fixtures/titanic" "$FX"
# A long op in the replay (the service menu lists it with Cancel).
cat >> "$FX/replay.jsonl" <<'J'
{"at_ms":90000,"topic":"op","kind":"op.started","data":{"op_id":"op-1-7","method":"doctor.run"}}
{"at_ms":90050,"topic":"op","kind":"op.progress","data":{"op_id":"op-1-7","message":"checking bwrap and the systemd user manager"}}
J
# Probes off in the copy, so the script can show the "turn on" confirmation.
python3 - "$FX/comps/titanic/comp.json" <<'PY'
import json, sys
c = json.load(open(sys.argv[1])); c["autonomy"] = {"auto_lb_probe": False, "submission_reserve": 1}
json.dump(c, open(sys.argv[1], "w"), indent=2)
PY
Xvfb "$DISP" -screen 0 1920x1080x24 -nolisten tcp >/dev/null 2>&1 & PIDS+=($!)
"$HK" mock-serve --fixture "$FX" --socket "$RUN/mock.sock" --speed 50 >"$TMP/mock.log" 2>&1 & PIDS+=($!)
for _ in $(seq 100); do [ -S "$RUN/mock.sock" ] && break; sleep 0.1; done
[ -S "$RUN/mock.sock" ] || { cat "$TMP/mock.log"; fail "mock-serve did not start"; }
MOCK=${PIDS[-1]}
export DISPLAY=$DISP VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json HK_E2E_OUT=$TMP/out HK_E2E_SHOT=external
# Shots: the script writes NAME.shot-request and waits; this captures the window (xwd) and
# deletes the request.
shooter() {
  while :; do
    for r in "$TMP"/out/*.shot-request; do
      [ -e "$r" ] || continue
      n=$(basename "$r" .shot-request); w=$(xdotool search --name 'hk$' 2>/dev/null | head -1)
      sleep 0.4
      [ -n "$w" ] && xwd -silent -id "$w" | ffmpeg -loglevel error -y -f xwd_pipe -i - -frames:v 1 "$OUT/$n.png" && echo "  shot $n.png"
      rm -f "$r"
    done
    sleep 0.1
  done
}
shooter & PIDS+=($!)
mkdir -p "$TMP/state/hk" "$TMP/out"
echo '{"setup_done": true, "window": {"width": 1680, "height": 1000, "maximized": false}, "right_width": 620}' > "$TMP/state/hk/layout.json"
set +e
timeout 300 "$BIN" --socket "$RUN/mock.sock" --instance-socket "$RUN/app.sock" --script "$ROOT/crates/hk-app/scripts/e2e/smoke.hks" --state-out "$TMP/out/state.json" >"$TMP/app.log" 2>&1
code=$?
set -e
grep '^e2e:\|^hk-app:' "$TMP/app.log" || true
if [ "$code" != 0 ]; then
  echo "--- last state ---"; python3 -c 'import json,sys; s=json.load(open(sys.argv[1])); print(s.get("result")); print("toasts:", s.get("toasts")); print("route:", s.get("route"))' "$TMP/out/state.json" 2>/dev/null || true
  tail -20 "$TMP/app.log"
  fail "the script failed (exit $code)"
fi
python3 - "$TMP/out/state.json" "$TMP/out/final.json" <<'PY'
import json, sys
s = json.load(open(sys.argv[1]))
assert s["result"] == "passed", s["result"]
f = json.load(open(sys.argv[2]))
assert f["route"] == "inbox" and f["service"]["mock"] is True, f
print("ok: state-out says passed; final dump on route", f["route"])
PY
# 4. Error states: stop the mock under the app, then start it again.
rm -f "$TMP/out/state.json"
timeout 300 "$BIN" --socket "$RUN/mock.sock" --instance-socket "$RUN/app.sock" --script "$ROOT/crates/hk-app/scripts/e2e/errors.hks" --state-out "$TMP/out/state.json" >"$TMP/app2.log" 2>&1 & APP2=$!
for _ in $(seq 600); do grep -q 'ready-for-stop' "$TMP/app2.log" && break; sleep 0.1; done
kill "$MOCK"; wait "$MOCK" 2>/dev/null || true; rm -f "$RUN/mock.sock"
for _ in $(seq 600); do grep -q 'ready-for-start' "$TMP/app2.log" && break; sleep 0.1; done
"$HK" mock-serve --fixture "$FX" --socket "$RUN/mock.sock" --speed 50 >"$TMP/mock2.log" 2>&1 & PIDS+=($!)
set +e; wait "$APP2"; code=$?; set -e
grep '^e2e:' "$TMP/app2.log" || true
[ "$code" = 0 ] || { tail -20 "$TMP/app2.log"; fail "the error-state script failed (exit $code)"; }
echo "ok: a read that failed while the service was away is retried after the reconnect"
echo "e2e smoke: passed"
