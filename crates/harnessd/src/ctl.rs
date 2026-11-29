//! The supervisor's control socket: `$XDG_RUNTIME_DIR/hk/ctl.sock` (mode 0600), one JSON-RPC
//! 2.0 request per line, one response per line. The CLI and the desktop app are clients; the
//! wire types are `hk_proto`, the methods are answered by `crate::api`.
//!
//! Peers are checked with SO_PEERCRED: same uid only, and a caller whose cgroup is an
//! `hk-*.scope` (an agent worker) is refused, even though the socket lives next to the worker
//! sockets in the runtime dir.
//!
//! `events.subscribe {topics, slugs, since_seq}` turns the connection into a stream of
//! `{"method":"event","params":{seq, ts, topic, kind, slug, data}}` lines. Each client has a
//! bounded queue; when it overflows (or `since_seq` is older than the replay buffer) the
//! stream ends with a `resync_required` event and the client re-reads and resubscribes.

use crate::api::{Api, ApiCfg, ApiErr, Mode};
use crate::serve::Supervisor;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

/// Bumped when the wire format changes incompatibly (see `hk_proto::PROTO`).
pub const PROTO: u32 = hk_proto::PROTO;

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
    cgroup.lines().filter_map(|l| l.splitn(3, ':').nth(2)).any(|path| path.split('/').any(crate::paths::is_any_worker_scope))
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

fn rpc_api_err(id: &Value, e: &ApiErr) -> String {
    let mut err = json!({"code": e.code, "message": e.msg});
    if let Some(d) = &e.data {
        err["data"] = d.clone();
    }
    json!({"jsonrpc": "2.0", "id": id, "error": err}).to_string()
}

/// Bind the socket (0600 in a 0700 dir) for a live supervisor and serve until aborted.
pub async fn serve(path: &Path, sup: Arc<Supervisor>, reader: CgroupReader) -> Result<tokio::task::JoinHandle<()>> {
    let api = Api::new(sup, Mode::Live, ApiCfg::real());
    api.start();
    serve_api(path, api, reader).await
}

/// Bind the socket and answer with `api` (live supervisor or mock).
pub async fn serve_api(path: &Path, api: Arc<Api>, reader: CgroupReader) -> Result<tokio::task::JoinHandle<()>> {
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
            let api = api.clone();
            let reader = reader.clone();
            tokio::spawn(async move {
                let _ = conn(s, api, reader, me).await;
            });
        }
    }))
}

async fn write_line(w: &mut tokio::net::unix::OwnedWriteHalf, s: &str) -> std::io::Result<()> {
    w.write_all(s.as_bytes()).await?;
    w.write_all(b"\n").await
}

fn event_line(e: &hk_proto::Event) -> String {
    json!({"jsonrpc": "2.0", "method": "event", "params": e}).to_string()
}

/// The stream half of `events.subscribe`. Returns when the client goes away or must resync.
async fn stream(api: &Arc<Api>, id: &Value, params: Value, w: &mut tokio::net::unix::OwnedWriteHalf, lines: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>) -> Result<()> {
    let sp: hk_proto::SubscribeParams = match crate::api::parse(params) {
        Ok(p) => p,
        Err(e) => {
            write_line(w, &rpc_api_err(id, &e)).await?;
            return Ok(());
        }
    };
    let mut sub = api.bus.subscribe(&sp);
    write_line(w, &rpc_ok(id, serde_json::to_value(&sub.info)?)).await?;
    let mut last = sp.since_seq.unwrap_or(sub.info.seq);
    if sub.too_old {
        api.bus.unsubscribe(sub.id);
        write_line(w, &event_line(&api.bus.resync_event("since_seq is older than the replay buffer", last))).await?;
        return Ok(());
    }
    for e in std::mem::take(&mut sub.replay) {
        last = e.seq;
        if write_line(w, &event_line(&e)).await.is_err() {
            api.bus.unsubscribe(sub.id);
            return Ok(());
        }
    }
    loop {
        tokio::select! {
            ev = sub.rx.recv() => match ev {
                Some(e) => {
                    if e.seq <= last && sp.since_seq.is_some() {
                        continue; // already replayed
                    }
                    last = e.seq;
                    if write_line(w, &event_line(&e)).await.is_err() {
                        api.bus.unsubscribe(sub.id);
                        return Ok(());
                    }
                }
                None => {
                    if sub.overflow.load(std::sync::atomic::Ordering::SeqCst) {
                        let _ = write_line(w, &event_line(&api.bus.resync_event("queue overflow", last))).await;
                    }
                    return Ok(());
                }
            },
            l = lines.next_line() => if !matches!(l, Ok(Some(_))) {
                api.bus.unsubscribe(sub.id);
                return Ok(());
            },
        }
    }
}

async fn conn(s: UnixStream, api: Arc<Api>, reader: CgroupReader, me: u32) -> Result<()> {
    let cred = s.peer_cred()?;
    let (r, mut w) = s.into_split();
    if let Err(why) = authorize(cred.uid(), cred.pid(), me, &reader) {
        crate::serve::log("WARN", None, &format!("control socket: refused pid {:?}: {why}", cred.pid()));
        write_line(&mut w, &rpc_err(&Value::Null, hk_proto::codes::REFUSED, &format!("refused: {why}"))).await?;
        return Ok(());
    }
    let mut lines = BufReader::new(r).lines();
    // `app.focus` holds only while the connection that reported it is open (an app that
    // crashes never silences desktop notifications for good).
    struct Focus(bool);
    impl Drop for Focus {
        fn drop(&mut self) {
            if self.0 {
                crate::api::APP_FOCUSED.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }
    let mut focus = Focus(false);
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                write_line(&mut w, &rpc_err(&Value::Null, hk_proto::codes::PARSE_ERROR, &format!("parse error: {e}"))).await?;
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let params = req.get("params").cloned().unwrap_or(json!({}));
        if method == hk_proto::methods::EVENTS_SUBSCRIBE {
            return stream(&api, &id, params, &mut w, &mut lines).await;
        }
        if method == hk_proto::methods::APP_FOCUS {
            focus.0 = params.get("focused").and_then(|f| f.as_bool()).unwrap_or(false);
        }
        let out = match api.dispatch(&method, params).await {
            Ok(v) => rpc_ok(&id, v),
            Err(e) => rpc_api_err(&id, &e),
        };
        write_line(&mut w, &out).await?;
    }
    Ok(())
}

/// One request. Public so tests (and in-process callers) can route without a socket.
#[allow(dead_code)]
pub async fn route(api: &Arc<Api>, method: &str, p: Value) -> std::result::Result<Value, ApiErr> {
    api.dispatch(method, p).await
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
        assert_eq!(l["activity"]["alpha"], "active");
        assert_eq!(l["comps"][0]["slug"], "alpha");
        call_at(&p, "comp.pause", json!({"slug": "alpha"})).await.unwrap();
        assert_eq!(call_at(&p, "comp.list", json!({})).await.unwrap()["activity"]["alpha"], "paused");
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
        // G44: the forwarder may attach just after the reply under a loaded test run; emit until
        // the event arrives (10 s at most) instead of one emit and a 2 s timeout.
        let t0 = std::time::Instant::now();
        let ev: Value = loop {
            s.emit("test_event", Some("alpha"), json!({"n": 1}));
            if let Ok(Ok(Some(l))) = tokio::time::timeout(Duration::from_millis(250), lines.next_line()).await {
                let v: Value = serde_json::from_str(&l).unwrap();
                if v["params"]["kind"] == "test_event" {
                    break v;
                }
            }
            assert!(t0.elapsed() < Duration::from_secs(10), "no event within 10 s");
        };
        assert_eq!(ev["method"], "event");
        assert_eq!(ev["params"]["kind"], "test_event");
        assert_eq!(ev["params"]["slug"], "alpha");
        h.abort();
    }
}
