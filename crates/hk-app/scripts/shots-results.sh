#!/usr/bin/env bash
# Headless screenshots and benches of the results, Kaggle, compute, objective and records
# screens (docs/app-plan.md milestones 8–10) against `hk mock-serve` (Xvfb + lavapipe; nothing
# real runs, the mock is read-only).
#
#   crates/hk-app/scripts/shots-results.sh             # docs/app-screenshots/20-*.png …, benches
#   NO_SHOTS=1 crates/hk-app/scripts/shots-results.sh  # benches only
#
# The fixture is fixtures/titanic plus, in a temp copy, a small exact-objective competition
# ("quantum": a per-task bank with public and own artifacts) and two limits windows, so the
# objective pane and the week grid have something to show.
#
# Benches: first frame (median of 5 warm runs, < 300 ms), idle on the overview (0 frames,
# ~0 CPU), and the ledger scroll bench: 10 000 synthetic rows scrolled for 20 s, main-thread
# CPU per frame (p99 < 6.9 ms, the 144 Hz budget).
# Needs: Xvfb, ffmpeg, xdotool, python3, the Mesa lavapipe Vulkan ICD.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$ROOT"
OUT=${OUT:-$ROOT/docs/app-screenshots}
DISP=${DISP:-:96}
RUN=${XDG_RUNTIME_DIR:-/tmp}/hk-shots-m8
TMP=$(mktemp -d)
mkdir -p "$OUT" "$RUN"

cargo build --release -q -p hk-app
[ -n "${SKIP_HK_BUILD:-}" ] || cargo build -q -p harnessd
BIN=$ROOT/target/release/hk-app
HK=$ROOT/target/debug/hk

# ---- the fixture: titanic + a demo exact-objective competition + two windows ----
FX=$TMP/fx
mkdir -p "$FX/comps"
cp -r fixtures/titanic/comps/titanic "$FX/comps/"
cp fixtures/titanic/{limits.json,usage.json,replay.jsonl,fixture.json} "$FX/"
mkdir -p "$FX/comps/quantum"
cp "$FX/comps/titanic/"{state.json,plan.json,mission.md} "$FX/comps/quantum/"
python3 - "$FX" <<'EOF'
import json, sys
fx = sys.argv[1]
c = json.load(open(f"{fx}/comps/titanic/comp.json"))
c.update(slug="quantum", competition="quantum-circuit-cost", metric="geomean_ratio", direction="max", scorer="exact_objective", deadline="2027-01-12T23:59:00Z", target="per-task cost golf")
c["objective"] = {"evaluator": "quantum", "evaluator_sha": "ab12cd34ef56", "data_sha": "77aa88bb", "tasks": ["invsqrt", "dqi", "dfthcsos"], "reference_costs": {"invsqrt": 1200.0, "dqi": 5400.0, "dfthcsos": 880.0}, "score_salt": "s0"}
json.dump(c, open(f"{fx}/comps/quantum/comp.json", "w"), indent=1)
rows = []
def row(task, kind, sha, cost, worst, sp, st, lic, ts, exp=None, pub=None):
    src = {"kind": kind}
    if exp: src["exp"] = exp
    if pub: src.update(public_ref=pub, author=pub.split("/")[0])
    rows.append({"ts": ts, "task": task, "source": src, "sha256": sha, "cost_score": cost, "cost_audit_worst": worst, "salts_passed": sp, "salts_total": 16, "licence": lic, "path": "bank/x.zip", "evaluator_sha": "ab12cd34ef56", "status": st})
row("invsqrt", "public", "9f1c2a7be0d4c11a", 48.0, 49.2, 16, "verified", "Apache-2.0", "2026-11-27T08:00:00Z", pub="qhacker/invsqrt-golf")
row("invsqrt", "exp", "3be81f00aa9910cc", 41.5, 42.0, 16, "verified", "", "2026-11-28T09:00:00Z", exp="e0012")
row("invsqrt", "exp", "77c0de11ab34ff02", 43.9, None, 8, "verified", "", "2026-11-28T11:00:00Z", exp="e0015")
row("dqi", "public", "c0ffee1234abcd99", 310.0, 322.0, 16, "verified", "Apache-2.0", "2026-11-27T08:05:00Z", pub="dqi-team/dqi-baseline")
row("dqi", "exp", "d00dfeed5566aa01", 296.4, 301.0, 12, "verified", "", "2026-11-28T12:00:00Z", exp="e0018")
row("dfthcsos", "public", "abad1dea77001122", 36.1, 36.4, 16, "verified", "Apache-2.0", "2026-11-27T08:10:00Z", pub="fourier/dft-cos")
row("dfthcsos", "public", "0badc0de99887766", 35.0, None, 4, "void", "CC-BY-NC-4.0", "2026-11-27T09:10:00Z", pub="someone/nc-dft")
open(f"{fx}/comps/quantum/bank_tasks.jsonl", "w").write("".join(json.dumps(r) + "\n" for r in rows))
json.dump({"invsqrt": {"sha256": "3be81f00aa9910cc", "since": "2026-11-28T09:00:00Z", "label": "e0012"}, "dqi": {"sha256": "d00dfeed5566aa01", "since": "2026-11-28T12:00:00Z", "label": "e0018"}, "dfthcsos": {"sha256": "abad1dea77001122", "since": "2026-11-27T08:10:00Z", "label": "public:fourier/dft-cos"}}, open(f"{fx}/comps/quantum/champions.json", "w"), indent=1)
l = json.load(open(f"{fx}/limits.json"))
d = l["default"]
w1 = dict(d, cpus=2.0, memory_gb=3.0, gpu=False)
w2 = dict(d, cpus=6.0, memory_gb=8.0)
l["windows"] = [{"name": "workday", "days": ["mon-fri"], "start": "09:00", "end": "18:00", "limits": w1}, {"name": "nights", "days": [], "start": "23:00", "end": "07:00", "limits": w2}]
json.dump(l, open(f"{fx}/limits.json", "w"), indent=1)
EOF

PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  [ -n "${APP:-}" ] && kill "$APP" 2>/dev/null || true
  rm -rf "$TMP" "$RUN"
}
trap cleanup EXIT

Xvfb "$DISP" -screen 0 1920x1080x24 -nolisten tcp >/dev/null 2>&1 & PIDS+=($!)
"$HK" mock-serve --fixture "$FX" --socket "$RUN/mock.sock" --speed 50 >"$TMP/mock.log" 2>&1 & PIDS+=($!)
for _ in $(seq 100); do [ -S "$RUN/mock.sock" ] && break; sleep 0.1; done
[ -S "$RUN/mock.sock" ] || { echo "FAIL: mock-serve did not start"; cat "$TMP/mock.log"; exit 1; }
sleep 3   # let the replay land (50x)

export DISPLAY=$DISP XDG_CONFIG_HOME=$TMP/cfg XDG_STATE_HOME=$TMP/state
export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json
mkdir -p "$TMP/state/hk"
layout() { echo "{\"setup_done\": true, \"window\": {\"width\": 1900, \"height\": 1060}, \"route\": \"overview\"$1}" >"$TMP/state/hk/layout.json"; }
app() { exec "$BIN" --socket "$RUN/mock.sock" --instance-socket "$RUN/app.sock" "$@"; }
win() {
  local w
  for _ in $(seq 100); do
    w=$(xdotool search --name 'hk$' 2>/dev/null | head -1)
    [ -n "$w" ] && { echo "$w"; return 0; }
    sleep 0.1
  done
  echo "FAIL: no hk-app window" >&2; exit 1
}
geo() { eval "$(xdotool getwindowgeometry --shell "$(win)")"; }
shot() {
  [ -n "${NO_SHOTS:-}" ] && return 0
  # By the app's window id (only its own pixels, on the private display).
  xwd -silent -id "$(win)" | ffmpeg -loglevel error -y -f xwd_pipe -i - -frames:v 1 "$OUT/$1.png"
  echo "  shot $1.png"
}
key() { xdotool key --clearmodifiers "$@"; sleep 0.7; }
click() { geo; xdotool mousemove $((X + $1)) $((Y + $2)) click 1; sleep 0.8; }
hover() { geo; xdotool mousemove $((X + $1)) $((Y + $2)); sleep 0.8; }
wheel() { hover "$1" "$2"; xdotool click --repeat "$3" --delay 30 5; sleep 0.8; }
start() { app "$@" >"$TMP/app.log" 2>&1 & APP=$!; sleep 3.5; xdotool windowfocus --sync "$(win)"; sleep 0.3; }
stop() { kill "$APP" 2>/dev/null || true; wait "$APP" 2>/dev/null || true; APP=; sleep 0.3; }

# POLISH=1: only the polish shots (docs/app-restyle.md: run picker, tooltip delay, pane and
# chevron motion end states), then an idle check with a tooltip open. Files are numbered from
# NOTE (UI IA overhaul, docs/ui-ia-plan.md): the click coordinates in sections 2, 3 and POLISH
# were read before the competition tabs and the drawer existed; read them again with
# DISCOVER=1 before trusting those shots. The benches and plain --open shots need no change.
# POLISH_N (default 127). Control positions (window pixels at 1900x1060): FIND_X/FIND_Y (the
# find icon), PICK_X/PICK_Y (the run picker), OPT_Y (its second option), PANE_X/PANE_Y (the
# ledger pane icon), GROUP_X/GROUP_Y (the "Competitions" group header). DISCOVER=1 takes one
# shot of the competition view to read them from.
if [ -n "${POLISH:-}" ]; then
  n=${POLISH_N:-127}
  pshot() { shot "$n-$1"; n=$((n + 1)); }
  layout ""
  start --open comp:titanic
  [ -n "${DISCOVER:-}" ] && { shot discover; stop; exit 0; }
  echo "P1. run picker: the options, then a pinned strategist run (read-only)"
  click "$PICK_X" "$PICK_Y"
  pshot run-picker-open-dark
  click "$PICK_X" "$OPT_Y"; sleep 1.5
  pshot run-picker-strategist-dark
  stop
  echo "P2. tooltip after the 500 ms delay (pointer resting on the find icon)"
  start --open comp:titanic
  hover "$FIND_X" "$FIND_Y"; sleep 0.4
  pshot tooltip-delay-dark
  echo "P3. motion end states: the ledger pane slid in, the group chevron turned"
  click "$PANE_X" "$PANE_Y"
  click "$GROUP_X" "$GROUP_Y"
  pshot pane-open-group-collapsed-dark
  stop
  echo "P4. idle with a tooltip open and the pointer still (frames must be 0)"
  xdotool mousemove $((10 + FIND_X)) $((10 + FIND_Y))
  tip_idle=$( (HK_BENCH_SECS=${IDLE_SECS:-30} HK_BENCH_SETTLE=4 app --open comp:titanic --bench idle) 2>/dev/null | sed -n 's/^BENCH //p')
  echo "  idle with a tooltip open: $tip_idle"
  exit 0
fi

if [ -z "${NO_SHOTS:-}" ]; then
  echo "1. overview"
  layout ""
  start --open overview
  shot 20-overview
  stop

  echo "2. ledger, chart, detail"
  layout ""
  start --open comp:titanic/progress
  click 1695 133          # range: all
  hover 170 293           # an LB dot: crosshair + tooltip
  shot 21-ledger-chart
  click 140 518; xdotool type --delay 40 "gender"; sleep 0.6
  click 1630 518          # Columns ▾
  shot 22-ledger-filter-columns
  key Escape
  geo; xdotool mousemove $((X + 140)) $((Y + 518)) click --repeat 2 1; key ctrl+a BackSpace
  click 166 180           # the champion's point → its detail
  shot 23-experiment-detail
  click 52 137            # ‹ Ledger
  click 300 629; click 300 629   # e0006: select, open
  click 1693 137          # Diff vs parent
  shot 24-experiment-diff
  click 52 137
  click 1539 25           # Jobs & quota
  shot 25-jobs-quota
  click 1647 25           # Records & digest
  shot 26-records-digest
  click 116 136; click 300 195; xdotool type --delay 40 "gate"; key Return
  shot 27-records-event-search
  click 241 136
  shot 28-records-audits
  click 1814 137          # Inspect prompt
  shot 29-inspect-prompt
  stop

  echo "3. compute and usage"
  layout ""
  start --open compute
  geo; xdotool mousemove $((X + 965)) $((Y + 671)) mousedown 1; sleep 0.2
  for c in 1000 1050 1100 1150; do xdotool mousemove $((X + c)) $((Y + 740)); sleep 0.15; done
  xdotool mousemove $((X + 1160)) $((Y + 781)); sleep 0.2; xdotool mouseup 1; sleep 0.8
  shot 30-compute-limits-week-grid
  click 1648 895          # Cancel the new window
  wheel 1100 600 12
  click 651 721           # tokens: titanic
  shot 31-compute-usage-tokens
  stop

  echo "4. objective bank (exact-objective demo competition)"
  layout ""
  start --open comp:quantum --pane objective
  shot 32-objective-bank
  stop

  echo "5. light theme"
  sed -i 's/^theme = "dark"/theme = "light"/' "$TMP/cfg/hk/app.toml"
  layout ""
  start --open comp:titanic/progress
  shot 33-light-ledger-pane
  stop
  sed -i 's/^theme = "light"/theme = "dark"/' "$TMP/cfg/hk/app.toml"
fi

echo "6. benches"
layout ""
FF=()
for i in 1 2 3 4 5 6; do
  r=$( (app --open comp:titanic --bench startup) 2>/dev/null | sed -n 's/^BENCH //p')
  ms=$(echo "$r" | python3 -c 'import json,sys; print(json.load(sys.stdin)["main_to_first_draw_ms"])')
  [ "$i" -gt 1 ] && FF+=("$ms")
done
median=$(printf '%s\n' "${FF[@]}" | sort -n | sed -n '3p')
echo "  first frame, ledger pane open (ms): ${FF[*]} → median $median"
layout ""
idle=$( (HK_BENCH_SECS=${IDLE_SECS:-20} HK_BENCH_SETTLE=4 app --open overview --bench idle) 2>/dev/null | sed -n 's/^BENCH //p')
echo "  idle (overview): $idle"
layout ""
if [ -z "${NO_SHOTS:-}" ]; then
  ( (HK_BENCH_SECS=20 HK_BENCH_SETTLE=3 HK_BENCH_ROWS=10000 app --open comp:titanic --bench scroll) 2>/dev/null | sed -n 's/^BENCH //p' >"$TMP/scroll.txt" ) & SB=$!
  sleep 10; shot 34-ledger-10k-rows-scrolling; wait "$SB"
  scroll=$(cat "$TMP/scroll.txt")
else
  scroll=$( (HK_BENCH_SECS=20 HK_BENCH_SETTLE=3 HK_BENCH_ROWS=10000 app --open comp:titanic --bench scroll) 2>/dev/null | sed -n 's/^BENCH //p')
fi
echo "  scroll (10k rows): $scroll"
if [ -n "${BENCH_ALL:-}" ]; then
  # The competition view idle, the transcript scroll (3000 items) and typing in the composer.
  layout ""
  cidle=$( (HK_BENCH_SECS=${IDLE_SECS:-20} HK_BENCH_SETTLE=4 app --open comp:titanic --bench idle) 2>/dev/null | sed -n 's/^BENCH //p')
  echo "  idle (competition): $cidle"
  tscroll=$( (HK_BENCH_SECS=20 HK_BENCH_SETTLE=3 app --open comp:titanic --bench tscroll) 2>/dev/null | sed -n 's/^BENCH //p')
  echo "  transcript scroll (3000 items): $tscroll"
  typing=$( (HK_BENCH_SECS=20 HK_BENCH_SETTLE=3 app --open comp:titanic/live --bench type) 2>/dev/null | sed -n 's/^BENCH //p')
  echo "  typing: $typing"
fi
echo "  loadavg: $(cut -d' ' -f1-3 /proc/loadavg)"
python3 - "$median" "$idle" "$scroll" <<'EOF'
import json, sys
median = float(sys.argv[1]); idle = json.loads(sys.argv[2]); scroll = json.loads(sys.argv[3])
ok = True
if median >= 300: print(f"FAIL: first frame median {median} ms >= 300"); ok = False
if idle["frames"] > 0: print(f"FAIL: {idle['frames']} frames while idle"); ok = False
if idle["cpu_ms_per_min"] > 10: print(f"FAIL: {idle['cpu_ms_per_min']:.1f} ms CPU per minute idle"); ok = False
if scroll["frame_cpu_ms"]["p99"] >= 6.944: print(f"FAIL: scroll frame CPU p99 {scroll['frame_cpu_ms']['p99']:.2f} ms >= 6.9"); ok = False
print("results screens: ok" if ok else "results screens: FAILED")
sys.exit(0 if ok else 1)
EOF
