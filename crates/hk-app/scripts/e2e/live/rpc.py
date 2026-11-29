#!/usr/bin/env python3
"""E2E JSON-RPC probe for the hk-e2e test service only: rpc.py METHOD '{json params}'."""
import json, os, socket, sys

sock = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/run/user/1000"), "hk-e2e", "ctl.sock")
assert "/hk-e2e/" in sock, "e2e socket only"
method = sys.argv[1]
params = json.loads(sys.argv[2]) if len(sys.argv) > 2 else {}
s = socket.socket(socket.AF_UNIX)
s.settimeout(120)
s.connect(sock)
f = s.makefile("rwb")
f.write((json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}) + "\n").encode())
f.flush()
while True:
    line = f.readline()
    if not line:
        break
    m = json.loads(line)
    if m.get("id") == 1:
        print(json.dumps(m.get("result", m.get("error")), indent=1)[: int(os.environ.get("MAX", "4000"))])
        break
