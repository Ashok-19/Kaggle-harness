//! Long-running calls: each runs as a tokio task with an `op_id`. Clients follow it through
//! `op` events (started, progress, done / failed / cancelled), `op.get` and `op.list`, and stop
//! it with `op.cancel` (the task is aborted between awaits; interrupted Kaggle or worker state
//! is reconciled the way a restart reconciles it). One op per (method, slug) at a time.

use super::{busy, not_found, Api, ApiErr, R};
use futures_util::future::BoxFuture;
use hk_proto::{self as p, kinds, topics};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

struct Entry {
    info: p::OpInfo,
    abort: Option<tokio::task::AbortHandle>,
    done: Option<tokio::sync::watch::Receiver<bool>>,
}

#[derive(Default)]
pub struct Ops {
    inner: Mutex<BTreeMap<String, Entry>>,
    next: AtomicU64,
}

const KEEP_FINISHED: usize = 100;

tokio::task_local! {
    static CURRENT: (Arc<Api>, String);
}

/// Report progress from inside an op (no-op elsewhere).
#[allow(dead_code)]
pub fn progress(msg: &str) {
    let _ = CURRENT.try_with(|(api, id)| api.ops.note(api, id, msg));
}

impl Ops {
    pub fn list(&self) -> Vec<p::OpInfo> {
        self.inner.lock().unwrap().values().rev().map(|e| e.info.clone()).collect()
    }

    pub fn get(&self, id: &str) -> Option<p::OpInfo> {
        self.inner.lock().unwrap().get(id).map(|e| e.info.clone())
    }

    pub fn running(&self) -> usize {
        self.inner.lock().unwrap().values().filter(|e| e.info.state == p::OpState::Running).count()
    }

    fn note(&self, api: &Api, id: &str, msg: &str) {
        let slug = {
            let mut g = self.inner.lock().unwrap();
            let Some(e) = g.get_mut(id) else { return };
            e.info.progress.push(msg.to_string());
            if e.info.progress.len() > 200 {
                e.info.progress.remove(0);
            }
            e.info.slug.clone()
        };
        api.publish(topics::OP, kinds::OP_PROGRESS, slug.as_deref(), serde_json::json!({"op_id": id, "message": msg}));
    }

    fn finish(&self, api: &Api, id: &str, res: Result<Value, String>) {
        let info = {
            let mut g = self.inner.lock().unwrap();
            let Some(e) = g.get_mut(id) else { return };
            if e.info.state != p::OpState::Running {
                return;
            }
            e.info.finished = Some(super::now_s());
            match res {
                Ok(v) => {
                    e.info.state = p::OpState::Done;
                    e.info.result = Some(v);
                }
                Err(msg) => {
                    e.info.state = p::OpState::Failed;
                    e.info.error = Some(msg);
                }
            }
            e.abort = None;
            let info = e.info.clone();
            // Keep the newest finished ones.
            let finished: Vec<String> = g.iter().filter(|(_, e)| e.info.state != p::OpState::Running).map(|(k, _)| k.clone()).collect();
            if finished.len() > KEEP_FINISHED {
                for k in &finished[..finished.len() - KEEP_FINISHED] {
                    g.remove(k);
                }
            }
            info
        };
        let kind = if info.state == p::OpState::Done { kinds::OP_DONE } else { kinds::OP_FAILED };
        api.publish(topics::OP, kind, info.slug.as_deref(), serde_json::to_value(&info).unwrap_or_default());
    }

    pub fn cancel(&self, api: &Api, id: &str) -> R<p::OpInfo> {
        let info = {
            let mut g = self.inner.lock().unwrap();
            let e = g.get_mut(id).ok_or_else(|| not_found(format!("no op {id}")))?;
            if e.info.state != p::OpState::Running {
                return Ok(e.info.clone());
            }
            if let Some(a) = e.abort.take() {
                a.abort();
            }
            e.info.state = p::OpState::Cancelled;
            e.info.finished = Some(super::now_s());
            e.info.clone()
        };
        api.publish(topics::OP, kinds::OP_CANCELLED, info.slug.as_deref(), serde_json::to_value(&info).unwrap_or_default());
        Ok(info)
    }

    /// Start `fut` as an op. Answers `{op_id}`, or with `wait` the finished op's result.
    pub async fn start(&self, api: &Arc<Api>, method: &str, slug: Option<&str>, wait: bool, fut: BoxFuture<'static, anyhow::Result<Value>>) -> R<Value> {
        let id = {
            let mut g = self.inner.lock().unwrap();
            if let Some((k, _)) = g.iter().find(|(_, e)| e.info.state == p::OpState::Running && e.info.method == method && e.info.slug.as_deref() == slug) {
                return Err(busy(format!("{method} is already running for {} ({k})", slug.unwrap_or("the service"))));
            }
            let id = format!("op-{}-{}", std::process::id(), self.next.fetch_add(1, Ordering::SeqCst) + 1);
            let info = p::OpInfo { op_id: id.clone(), method: method.into(), slug: slug.map(String::from), state: p::OpState::Running, started: super::now_s(), ..Default::default() };
            g.insert(id.clone(), Entry { info, abort: None, done: None });
            id
        };
        api.publish(topics::OP, kinds::OP_STARTED, slug, serde_json::json!({"op_id": id, "method": method}));
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        let a2 = api.clone();
        let id2 = id.clone();
        let h = tokio::spawn(CURRENT.scope((api.clone(), id.clone()), async move {
            let r = fut.await.map_err(|e| format!("{e:#}"));
            a2.ops.finish(&a2, &id2, r);
            let _ = done_tx.send(true);
        }));
        {
            let mut g = self.inner.lock().unwrap();
            if let Some(e) = g.get_mut(&id) {
                // It may have finished already.
                if e.info.state == p::OpState::Running {
                    e.abort = Some(h.abort_handle());
                }
                e.done = Some(done_rx.clone());
            }
        }
        if !wait {
            return super::to_v(p::OpStarted { op_id: id });
        }
        let mut rx = done_rx;
        loop {
            if *rx.borrow() {
                break;
            }
            if self.get(&id).map(|i| i.state != p::OpState::Running).unwrap_or(true) {
                break;
            }
            if rx.changed().await.is_err() {
                break;
            }
        }
        let info = self.get(&id).ok_or_else(|| not_found(format!("op {id} vanished")))?;
        match info.state {
            p::OpState::Done => Ok(info.result.unwrap_or(Value::Null)),
            p::OpState::Cancelled => Err(ApiErr::new(hk_proto::codes::FAILED, format!("{method} was cancelled"))),
            _ => Err(ApiErr::new(hk_proto::codes::FAILED, info.error.unwrap_or_else(|| "failed".into()))),
        }
    }
}
