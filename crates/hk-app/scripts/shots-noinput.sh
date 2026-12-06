#!/usr/bin/env bash
# Screenshots of hk-app against hk mock-serve on a private Xvfb display. Launch flags only
# (--open/--pane/--tab/--show): no input is sent; capture by the app's window id (xwd).
#   crates/hk-app/scripts/shots-noinput.sh docs/app-screenshots crates/hk-app/scripts/shots-restyle.list
# List lines: name|fixture(demo|res)|theme[,key=value…]|layout-json-extra|app args. Extra
# key=value pairs go under [appearance] in app.toml (e.g. "dark,zoom=150"). SCREEN sets the
# Xvfb size (default 1920x1080; 200 % zoom needs a 1920x1200 window). Needs Xvfb, xwd, ffmpeg,
# xdotool (window lookup only), the lavapipe Vulkan ICD and release/debug builds of hk-app and hk.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
OUT=$1; LIST=$2
DISP=${DISP:-:97}
RUN=${XDG_RUNTIME_DIR:-/tmp}/hk-shoot
TMP=$(mktemp -d)
mkdir -p "$OUT" "$RUN"
BIN=${BIN:-$ROOT/target/release/hk-app}
HK=$ROOT/target/debug/hk
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done; [ -n "${APP:-}" ] && kill "$APP" 2>/dev/null; rm -rf "$TMP" "$RUN"; }
trap cleanup EXIT
python3 "$ROOT/crates/hk-app/scripts/demo_fixture.py" "$TMP/demo" >/dev/null
FX=$TMP/fx; mkdir -p "$FX/comps"
cp -r "$ROOT/fixtures/titanic/comps/titanic" "$FX/comps/"
cp "$ROOT"/fixtures/titanic/{limits.json,usage.json,replay.jsonl,fixture.json} "$FX/"
mkdir -p "$FX/comps/quantum"; cp "$FX/comps/titanic/"{state.json,plan.json,mission.md} "$FX/comps/quantum/"
sed -n '/^python3 - "\$FX" <<.EOF.$/,/^EOF$/p' "$ROOT/crates/hk-app/scripts/shots-results.sh" | sed '1d;$d' > "$TMP/fx.py"
python3 "$TMP/fx.py" "$FX"
# TREE_FX=1: add the 150-experiment "forest" competition (trajectory tree shots).
[ -n "${TREE_FX:-}" ] && python3 "$ROOT/crates/hk-app/scripts/tree_fixture.py" "$FX"
# LIVE_FX=1: add an adapter-author run (Claude Code) and an own-engine strategist run (Live shots).
[ -n "${LIVE_FX:-}" ] && python3 "$ROOT/crates/hk-app/scripts/live_fixture.py" "$FX"
Xvfb "$DISP" -screen 0 "${SCREEN:-1920x1080}x24" -nolisten tcp >/dev/null 2>&1 & PIDS+=($!)
"$HK" mock-serve --fixture "$TMP/demo" --socket "$RUN/demo.sock" --speed 2 --loop >"$TMP/mock1.log" 2>&1 & PIDS+=($!)
"$HK" mock-serve --fixture "$FX" --socket "$RUN/res.sock" --speed 50 >"$TMP/mock2.log" 2>&1 & PIDS+=($!)
for _ in $(seq 100); do [ -S "$RUN/demo.sock" ] && [ -S "$RUN/res.sock" ] && break; sleep 0.1; done
sleep 3
export DISPLAY=$DISP XDG_CONFIG_HOME=$TMP/cfg XDG_STATE_HOME=$TMP/state
export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json
mkdir -p "$TMP/state/hk" "$TMP/cfg/hk"
while IFS='|' read -r name fx theme extra args; do
  [ -z "$name" ] && continue; [[ "$name" == \#* ]] && continue
  [ -n "${ONLY:-}" ] && [[ "$name" != $ONLY* ]] && continue
  IFS=',' read -r -a tparts <<<"$theme"
  { printf '[appearance]\ntheme = "%s"\n' "${tparts[0]}"; for kv in "${tparts[@]:1}"; do printf '%s = %s\n' "${kv%%=*}" "${kv#*=}"; done; } > "$TMP/cfg/hk/app.toml"
  python3 - "$TMP/state/hk/layout.json" "$extra" <<'PY'
import json, sys
l = {"setup_done": True, "window": {"width": 1680, "height": 1000, "maximized": False},
     "drafts": {"kickoff.slugs": "s5e3,spaceship-titanic,house-prices",
                "kickoff.url": "https://www.kaggle.com/competitions/playground-series-s5e4",
                "kickoff.goals": "Aim for the top 10%.\nNo external data.\nTry TabPFN early.\nGPU: at most 6 hours a week.",
                "compose:titanic": "Try a k-NN on the WCG residual set"}}
if sys.argv[2]: l.update(json.loads(sys.argv[2]))
json.dump(l, open(sys.argv[1], "w"))
PY
  # shellcheck disable=SC2086
  "$BIN" --socket "$RUN/$fx.sock" --instance-socket "$RUN/app.sock" $args >"$TMP/app.log" 2>&1 & APP=$!
  w=""; for _ in $(seq 100); do w=$(xdotool search --name 'hk$' 2>/dev/null | head -1); [ -n "$w" ] && break; sleep 0.1; done
  sleep "${WAIT:-4}"
  [ -n "${GEOM:-}" ] && [ -n "$w" ] && xdotool getwindowgeometry "$w"
  if [ -n "$w" ]; then xwd -silent -id "$w" | ffmpeg -loglevel error -y -f xwd_pipe -i - -frames:v 1 "$OUT/$name.png" && echo "shot $name"; else echo "FAIL $name"; tail -5 "$TMP/app.log"; fi
  kill "$APP" 2>/dev/null; wait "$APP" 2>/dev/null; APP=; sleep 0.3
done < "$LIST"
