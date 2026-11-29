#!/usr/bin/env bash
D=$(cd "$(dirname "$0")" && pwd); W=~/.local/share/kaggle-harness-e2e/comps/spaceship-titanic
for i in $(seq 360); do
  exp=$(python3 - <<'PY'
import json,glob,os,subprocess
W=os.path.expanduser('~/.local/share/kaggle-harness-e2e/comps/spaceship-titanic/')
sc=subprocess.run(['systemctl','--user','list-units','hkx-e2e-experimenter-*','--no-legend'],capture_output=True,text=True).stdout.strip()
if sc:
    for f in glob.glob(W+'jobs/*/lane.json'):
        l=json.load(open(f))
        if l.get('stage')=='worker' and not l.get('committed'): print(l['exp']); break
PY
)
  [ -n "$exp" ] && break; sleep 10
done
echo "worker running: $exp"; sleep 20
run=$(ls $W/runs/$exp | sort | tail -1); echo "run dir: $run"
cat > $D/p12.hks <<HKS
wait connection == connected timeout=60
select spaceship-titanic
sleep 5s
log "S12 stop worker $exp/$run"
press worker.stop $exp/$run
wait confirm exists timeout=30
dump s12-confirm
confirm
sleep 5s
dump s12-stopped
exit
HKS
TMO=300 $D/run.sh $D/p12.hks | head -4
python3 -c "import json; s=json.load(open('${OUTD:-$D/.run}/out/s12-confirm.json')); print('confirm:', s.get('confirm'))"
for i in $(seq 30); do n=$(systemctl --user list-units 'hkx-e2e-experimenter-*' --no-legend | wc -l); [ "$n" = 0 ] && break; sleep 1; done; echo "experimenter scopes after: $n (${i}s)"
python3 - "$exp" <<'PY'
import json,os,glob,sys
exp=sys.argv[1]; W=os.path.expanduser('~/.local/share/kaggle-harness-e2e/comps/spaceship-titanic/')
ev=[json.loads(l) for f in sorted(glob.glob(W+'events*.jsonl')) for l in open(f) if l.strip()]
for e in ev[-40:]:
    if exp in json.dumps(e.get('data')): print(e.get('ts','')[11:19], e['kind'], json.dumps(e.get('data'))[:200])
for l in open(W+'ledger.jsonl'):
    r=json.loads(l)
    if r['exp']==exp: print('LEDGER', r['exp'], r['status'], r.get('failure'))
lane=json.load(open(W+'jobs/'+exp+'/lane.json')); print('lane', lane.get('stage'), lane.get('committed'))
ideas=[json.loads(l) for l in open(W+'ideas.jsonl')]
iid=lane.get('idea_id'); st=[i for i in ideas if i['id']==iid]; print('idea', iid, st[-1].get('status') if st else None)
PY
