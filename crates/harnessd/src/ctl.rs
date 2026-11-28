//! The supervisor's control socket: `$XDG_RUNTIME_DIR/hk/ctl.sock` (mode 0600), one JSON-RPC
//! 2.0 request per line, one response per line. The CLI and the M2 app are clients.
//!
//! Peers are checked with SO_PEERCRED: same uid only, and a caller whose cgroup is an
//! `hk-*.scope` (an agent worker) is refused, even though the socket lives next to the worker
//! sockets in the runtime dir.
//!
//! Methods: `hello` (version handshake), `status`, `comp.list|pause|resume|rescan`,
//! `gate.list|approve|reject`, `idea.add`, `drain`, `events.subscribe` (a stream of
//! `{"method":"event"}` notifications), and `kickoff.*` / `directions.*` (routed to
//! `crate::kickoff::rpc`).

use crate::serve::Supervisor;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

/// Bumped when the wire format changes incompatibly.
pub const PROTO: u32 = 1;

pub fn socket_path() -> PathBuf {
    crate::paths::runtime_dir().join("ctl.sock")
}

/// pid → the text of `/proc/<pid>/cgroup` (injectable for tests).
pub type CgroupReader = Arc<dyn Fn(u32) -> Option<String> + Send + Sync>;

pub fn proc_cgroup_reader() -> CgroupReader {
    Arc::new(|pid| std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok())
}

pub fn my_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(u32::MAX)
}

/// Is any cgroup path in this `/proc/<pid>/cgroup` text an `hk-*.scope` worker scope?
pub fn in_worker_scope(cgroup: &str) -> bool {
    cgroup.lines().filter_map(|l| l.splitn(3, ':').nth(2)).any(|path| path.split('/').any(|seg| seg.starts_with("hk-") && seg.ends_with(".scope")))
}

/// SO_PEERCRED policy.
pub fn authorize(peer_uid: u32, peer_pid: Option<i32>, my_uid: u32, reader: &CgroupReader) -> std::result::Result<(), String> {
    if peer_uid != my_uid {
        return Err(format!("uid {peer_uid} is not the owner"));
    }
    let pid = peer_pid.filter(|p| *p > 0).ok_or("peer pid unknown")? as u32;
    match reader(pid) {
        None => Err(format!("cannot read the cgroup of pid {pid}")),
        Some(cg) if in_worker_scope(&cg) => Err("agent workers may not use the control socket".into()),
        Some(_) => Ok(()),
    }
}

fn rpc_ok(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn rpc_err(id: &Value, code: i64, msg: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}}).to_string()
}

/// Bind the socket (0600 in a 0700 dir) and serve until aborted.
pub async fn serve(path: &Path, sup: Arc<Supervisor>, reader: CgroupReader) -> Result<tokio::task::JoinHandle<()>> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path.parent().context("socket path without a directory")?;
    crate::paths::ensure_dir(dir)?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    // A stale socket from a dead supervisor (the serve lock says we are the only one).
    let _ = std::fs::remove_file(path);
    let l = UnixListener::bind(path).with_context(|| format!("bind {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let me = my_uid();
    Ok(tokio::spawn(async move {
        loop {
            let Ok((s, _)) = l.accept().await else { continue };
            let sup = sup.clone();
            let reader = reader.clone();
            tokio::spawn(async move {
                let _ = conn(s, sup, reader, me).await;
            });
        }
    }))
}

async fn conn(s: UnixStream, sup: Arc<Supervisor>, reader: CgroupReader, me: u32) -> Result<()> {
    let cred = s.peer_cred()?;
    let (r, mut w) = s.into_split();
    if let Err(why) = authorize(cred.uid(), cred.pid(), me, &reader) {
        crate::serve::log("WARN", None, &format!("control socket: refused pid {:?}: {why}", cred.pid()));
        w.write_all(format!("{}\n", rpc_err(&Value::Null, -32001, &format!("refused: {why}"))).as_bytes()).await?;
        return Ok(());
    }
    let mut lines = BufReader::new(r).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                w.write_all(format!("{}\n", rpc_err(&Value::Null, -32700, &format!("parse error: {e}"))).as_bytes()).await?;
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let params = req.get("params").cloned().unwrap_or(json!({}));
        if method == "events.subscribe" {
            let mut rx = sup.events.subscribe();
            w.write_all(format!("{}\n", rpc_ok(&id, json!({"subscribed": true}))).as_bytes()).await?;
            loop {
                tokio::select! {
                    ev = rx.recv() => match ev {
                        Ok(ev) => {
                            let n = json!({"jsonrpc": "2.0", "method": "event", "params": ev}).to_string();
                            if w.write_all(format!("{n}\n").as_bytes()).await.is_err() {
                                return Ok(());
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(k)) => {
                            let n = json!({"jsonrpc": "2.0", "method": "event", "params": {"source": "supervisor", "kind": "lagged", "missed": k}}).to_string();
                            let _ = w.write_all(format!("{n}\n").as_bytes()).await;
                        }
                        Err(_) => return Ok(()),
                    },
                    l = lines.next_line() => if !matches!(l, Ok(Some(_))) { return Ok(()) },
                }
            }
        }
        let out = match route(&sup, &method, params).await {
            Ok(v) => rpc_ok(&id, v),
            Err(e) => {
                let msg = format!("{e:#}");
                rpc_err(&id, if msg.starts_with("method not found") { -32601 } else { -32000 }, &msg)
            }
        };
        w.write_all(format!("{out}\n").as_bytes()).await?;
    }
    Ok(())
}

fn str_param<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p.get(k).and_then(|v| v.as_str()).ok_or_else(|| anyhow!("missing string param '{k}'"))
}

/// One request. Public so tests (and in-process callers) can route without a socket.
pub async fn route(sup: &Arc<Supervisor>, method: &str, p: Value) -> Result<Value> {
    match method {
        "hello" => {
            let proto = p.get("proto").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            if proto != PROTO {
                bail!("protocol mismatch: client {proto}, supervisor {PROTO}; run `hk service upgrade`");
            }
            let exe = sup.hook_exe.lock().unwrap().clone();
            let client_ver = p.get("version").and_then(|v| v.as_str()).unwrap_or("");
            let client_exe = p.get("exe").and_then(|v| v.as_str()).map(PathBuf::from);
            let same = client_ver == env!("CARGO_PKG_VERSION") && match (&client_exe, &exe) {
                (Some(c), Some(e)) => c == e,
                _ => true,
            };
            Ok(json!({"proto": PROTO, "version": env!("CARGO_PKG_VERSION"), "exe": exe, "pid": std::process::id(), "same_build": same}))
        }
        "status" => Ok(sup.status()),
        "comp.list" => Ok(json!({"comps": crate::serve::discover(&sup.cfg.home, chrono::Utc::now()), "running": sup.running_slugs()})),
        "comp.rescan" => {
            sup.poke();
            Ok(json!({"ok": true}))
        }
        "comp.pause" | "comp.resume" => {
            let ws = sup.ws(str_param(&p, "slug")?)?;
            crate::ops::set_paused(&ws, method == "comp.pause")?;
            sup.poke();
            Ok(json!({"ok": true, "slug": ws.slug, "paused": method == "comp.pause"}))
        }
        "gate.list" => {
            let ws = sup.ws(str_param(&p, "slug")?)?;
            let all = p.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            let gates: Vec<Value> = crate::ops::gates(&ws)?.into_values().filter(|g| all || g.status == crate::model::GateStatus::Open).map(|g| serde_json::to_value(g).unwrap_or(Value::Null)).collect();
            Ok(json!({"gates": gates}))
        }
        "gate.approve" | "gate.reject" => {
            let ws = sup.ws(str_param(&p, "slug")?)?;
            let id = str_param(&p, "id")?;
            crate::ops::gate_decide(&ws, id, method == "gate.approve").await?;
            sup.wake(&ws.slug);
            sup.poke();
            Ok(json!({"ok": true}))
        }
        "idea.add" => {
            let ws = sup.ws(str_param(&p, "slug")?)?;
            let draft = crate::model::IdeaDraft {
                text: str_param(&p, "text")?.to_string(),
                parent: p.get("parent").and_then(|v| v.as_str()).map(String::from),
                priority: Some(p.get("priority").and_then(|v| v.as_u64()).unwrap_or(2) as u8),
                ..Default::default()
            };
            match crate::ideas::add(&ws, draft, crate::model::IdeaSource::User)? {
                Ok(i) => {
                    sup.wake(&ws.slug);
                    Ok(json!({"added": serde_json::to_value(&i)?}))
                }
                Err(r) => Ok(json!({"refused": {"reason": r.reason, "evidence": r.evidence}})),
            }
        }
        "drain" => {
            if p.get("cancel").and_then(|v| v.as_bool()).unwrap_or(false) {
                sup.undrain();
                return Ok(json!({"drained": false}));
            }
            let grace = Duration::from_secs(p.get("grace_s").and_then(|v| v.as_u64()).unwrap_or(600));
            Ok(sup.drain(grace).await)
        }
        m if m.starts_with("kickoff.") || m.starts_with("directions.") => {
            let r = crate::kickoff::rpc(m, p).await;
            // An approval creates or activates a competition: look at once.
            sup.poke();
            r
        }
        other => bail!("method not found: {other}"),
    }
}

// ---------- client ----------

/// One request to the socket at `path`.
pub async fn call_at(path: &Path, method: &str, params: Value) -> Result<Value> {
    let s = tokio::time::timeout(Duration::from_secs(5), UnixStream::connect(path))
        .await
        .map_err(|_| anyhow!("control socket {} timed out", path.display()))?
        .with_context(|| format!("the supervisor is not running (no {}); start it with `hk start`", path.display()))?;
    let (r, mut w) = s.into_split();
    w.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})).as_bytes()).await?;
    let mut lines = BufReader::new(r).lines();
    let line = tokio::time::timeout(Duration::from_secs(900), lines.next_line()).await.map_err(|_| anyhow!("{method}: no answer"))??.ok_or_else(|| anyhow!("{method}: connection closed"))?;
    let v: Value = serde_json::from_str(&line)?;
    if let Some(e) = v.get("error") {
        bail!("{}", e.get("message").and_then(|m| m.as_str()).unwrap_or("error"));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

pub async fn call(method: &str, params: Value) -> Result<Value> {
    call_at(&socket_path(), method, params).await
}

/// Version handshake. Ok(Some(warning)) when the supervisor runs a different build.
pub async fn hello_at(path: &Path) -> Result<(Value, Option<String>)> {
    let exe = std::env::current_exe().ok().and_then(|e| std::fs::canonicalize(e).ok());
    let v = call_at(path, "hello", json!({"proto": PROTO, "version": env!("CARGO_PKG_VERSION"), "exe": exe})).await?;
    let warn = (v.get("same_build").and_then(|b| b.as_bool()) == Some(false)).then(|| {
        format!(
            "the supervisor runs {} ({}), this CLI is {} ({}): `hk service upgrade` restarts it on the new build",
            v["version"].as_str().unwrap_or("?"),
            v["exe"].as_str().unwrap_or("?"),
            env!("CARGO_PKG_VERSION"),
            exe.as_ref().map(|e| e.display().to_string()).unwrap_or_default()
        )
    });
    Ok((v, warn))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::tests::{comp_ws, idle_runner, test_cfg, FakeClock};

    fn sup(home: &Path) -> Arc<Supervisor> {
        Supervisor::new(test_cfg(home), idle_runner(Default::default()), Arc::new(|_: &str, _: &str| {}), FakeClock::new())
    }

    #[test]
    fn worker_scope_detection_and_policy() {
        let worker = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/hk-experimenter-0123456789ab.scope\n";
        let shell = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.gnome.Terminal.slice/vte-spawn-1.scope\n";
        let service = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/hk.service\n";
        assert!(in_worker_scope(worker));
        assert!(!in_worker_scope(shell));
        assert!(!in_worker_scope(service));
        let ok: CgroupReader = Arc::new(move |_| Some(shell.to_string()));
        let bad: CgroupReader = Arc::new(move |_| Some(worker.to_string()));
        let none: CgroupReader = Arc::new(|_| None);
        assert!(authorize(1000, Some(42), 1000, &ok).is_ok());
        assert!(authorize(1001, Some(42), 1000, &ok).unwrap_err().contains("not the owner"));
        assert!(authorize(1000, Some(42), 1000, &bad).unwrap_err().contains("workers"));
        assert!(authorize(1000, None, 1000, &ok).is_err());
        assert!(authorize(1000, Some(42), 1000, &none).is_err());
    }

    #[tokio::test]
    async fn socket_auth_same_uid_ok_worker_scope_refused() {
        let d = tempfile::tempdir().unwrap();
        let s = sup(d.path());
        let p = d.path().join("rt/ctl.sock");
        // Same uid, ordinary cgroup: allowed.
        let h = serve(&p, s.clone(), Arc::new(|_| Some("0::/user.slice/x.scope\n".into()))).await.unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        let st = call_at(&p, "status", json!({})).await.unwrap();
        assert_eq!(st["pid"], std::process::id());
        h.abort();
        // The same peer seen inside an hk-*.scope worker cgroup: refused.
        let h = serve(&p, s.clone(), Arc::new(|_| Some("0::/user.slice/app.slice/hk-auditor-abc.scope\n".into()))).await.unwrap();
        let e = call_at(&p, "status", json!({})).await.unwrap_err();
        assert!(format!("{e:#}").contains("refused"), "{e:#}");
        h.abort();
    }

    #[tokio::test]
    async fn json_rpc_routing() {
        let d = tempfile::tempdir().unwrap();
        comp_ws(d.path(), "alpha", true, false);
        let s = sup(d.path());
        let p = d.path().join("ctl.sock");
        let h = serve(&p, s.clone(), Arc::new(|_| Some("0::/x\n".into()))).await.unwrap();
        // Unknown method.
        let e = call_at(&p, "nope.nope", json!({})).await.unwrap_err();
        assert!(format!("{e}").contains("method not found"));
        // comp.*
        let l = call_at(&p, "comp.list", json!({})).await.unwrap();
        assert_eq!(l["comps"]["alpha"], "active");
        call_at(&p, "comp.pause", json!({"slug": "alpha"})).await.unwrap();
        assert_eq!(call_at(&p, "comp.list", json!({})).await.unwrap()["comps"]["alpha"], "paused");
        call_at(&p, "comp.resume", json!({"slug": "alpha"})).await.unwrap();
        assert!(call_at(&p, "comp.pause", json!({"slug": "../etc"})).await.is_err());
        assert!(call_at(&p, "comp.pause", json!({})).await.unwrap_err().to_string().contains("slug"));
        // gate.* and idea.add.
        let ws = s.ws("alpha").unwrap();
        let gid = crate::ops::open_gate(&ws, "ping", "test gate", json!({})).unwrap();
        let g = call_at(&p, "gate.list", json!({"slug": "alpha"})).await.unwrap();
        assert_eq!(g["gates"][0]["id"], gid);
        call_at(&p, "gate.approve", json!({"slug": "alpha", "id": gid})).await.unwrap();
        assert_eq!(call_at(&p, "gate.list", json!({"slug": "alpha"})).await.unwrap()["gates"].as_array().unwrap().len(), 0);
        let i = call_at(&p, "idea.add", json!({"slug": "alpha", "text": "try target encoding of the cabin deck"})).await.unwrap();
        assert!(i.get("added").is_some() || i.get("refused").is_some(), "{i}");
        // kickoff.* and directions.* reach crate::kickoff::rpc (whatever it answers).
        for m in ["kickoff.status", "directions.list"] {
            match call_at(&p, m, json!({"slug": "alpha"})).await {
                Ok(_) => {}
                Err(e) => assert!(!e.to_string().contains("method not found"), "{m}: {e}"),
            }
        }
        // Drain and cancel.
        assert_eq!(call_at(&p, "drain", json!({"grace_s": 1})).await.unwrap()["drained"], true);
        assert_eq!(s.status()["draining"], true);
        call_at(&p, "drain", json!({"cancel": true})).await.unwrap();
        assert_eq!(s.status()["draining"], false);
        h.abort();
    }

    #[tokio::test]
    async fn version_handshake_and_events() {
        let d = tempfile::tempdir().unwrap();
        let s = sup(d.path());
        let p = d.path().join("ctl.sock");
        let h = serve(&p, s.clone(), Arc::new(|_| Some("0::/x\n".into()))).await.unwrap();
        let (v, warn) = hello_at(&p).await.unwrap();
        assert_eq!(v["proto"], PROTO);
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert!(warn.is_none(), "{warn:?}");
        // Another build pinned in the supervisor: the CLI is warned.
        *s.hook_exe.lock().unwrap() = Some("/home/u/.local/lib/hk/hk-0.0.9-deadbeef".into());
        let (_, warn) = hello_at(&p).await.unwrap();
        assert!(warn.unwrap().contains("hk service upgrade"));
        let e = call_at(&p, "hello", json!({"proto": 999})).await.unwrap_err();
        assert!(e.to_string().contains("protocol mismatch"));

        // events.subscribe streams supervisor events.
        let st = UnixStream::connect(&p).await.unwrap();
        let (r, mut w) = st.into_split();
        w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"events.subscribe\"}\n").await.unwrap();
        let mut lines = BufReader::new(r).lines();
        let first: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(first["result"]["subscribed"], true);
        s.emit("test_event", Some("alpha"), json!({"n": 1}));
        let ev: Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
        assert_eq!(ev["method"], "event");
        assert_eq!(ev["params"]["kind"], "test_event");
        assert_eq!(ev["params"]["slug"], "alpha");
        h.abort();
    }
}
