//! The control-socket client: JSON-RPC 2.0, one request per line (hk-proto types).
//!
//! [`Rpc`] is a long-lived request connection: calls are tracked by id, so many can be in
//! flight, and `app.focus` set on it holds while it stays open (the service drops it if the
//! app dies). [`subscribe`] opens a second connection for `events.subscribe`, which turns that
//! connection into an event stream.

use hk_proto::{self as p, codes};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};

#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn local(msg: impl Into<String>) -> RpcError {
        RpcError { code: codes::FAILED, message: msg.into(), data: None }
    }

    pub fn needs_confirmation(&self) -> Option<p::Confirmation> {
        (self.code == codes::NEEDS_CONFIRMATION).then(|| self.data.clone().and_then(|d| serde_json::from_value(d).ok()).unwrap_or(p::Confirmation { summary: self.message.clone(), ..Default::default() }))
    }

    pub fn is_stale(&self) -> bool {
        self.code == codes::STALE_REV
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

pub type Reply = Result<Value, RpcError>;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Reply>>>>;

#[derive(Clone)]
pub struct Rpc {
    tx: mpsc::UnboundedSender<String>,
    pending: Pending,
    next: Arc<AtomicU64>,
}

fn from_response(r: p::Response) -> Reply {
    match (r.result, r.error) {
        (_, Some(e)) => Err(RpcError { code: e.code, message: e.message, data: e.data }),
        (Some(v), None) => Ok(v),
        (None, None) => Ok(Value::Null),
    }
}

impl Rpc {
    /// Connect. `closed` fires when the connection ends.
    pub async fn connect(path: &Path) -> std::io::Result<(Rpc, oneshot::Receiver<()>)> {
        let s = tokio::time::timeout(Duration::from_secs(3), UnixStream::connect(path)).await.map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timed out"))??;
        let (r, mut w) = s.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let pending: Pending = Arc::default();
        let (closed_tx, closed_rx) = oneshot::channel();
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if w.write_all(line.as_bytes()).await.is_err() || w.write_all(b"\n").await.is_err() {
                    break;
                }
            }
        });
        let pend = pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let Ok(resp) = serde_json::from_str::<p::Response>(&l) else { continue };
                let id = resp.id.as_u64();
                // A refusal before any request has id null: fail everything.
                match id.and_then(|id| pend.lock().unwrap().remove(&id)) {
                    Some(tx) => {
                        let _ = tx.send(from_response(resp));
                    }
                    None if id.is_none() => {
                        let r = from_response(resp);
                        for (_, tx) in pend.lock().unwrap().drain() {
                            let _ = tx.send(r.clone());
                        }
                    }
                    None => {}
                }
            }
            for (_, tx) in pend.lock().unwrap().drain() {
                let _ = tx.send(Err(RpcError::local("the connection to the service closed")));
            }
            let _ = closed_tx.send(());
        });
        Ok((Rpc { tx, pending, next: Arc::new(AtomicU64::new(1)) }, closed_rx))
    }

    /// One call; `timeout` guards against a wedged service.
    pub async fn call_timeout(&self, method: &str, params: Value, timeout: Duration) -> Reply {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let line = serde_json::to_string(&p::Request::new(id, method, params)).map_err(|e| RpcError::local(e.to_string()))?;
        if self.tx.send(line).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err(RpcError::local("not connected"));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(RpcError::local("the connection to the service closed")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(RpcError::local(format!("{method}: no answer in {}s", timeout.as_secs())))
            }
        }
    }

    pub async fn call(&self, method: &str, params: Value) -> Reply {
        self.call_timeout(method, params, Duration::from_secs(60)).await
    }
}

/// One call on its own connection (drain, which blocks until the grace period ends).
pub async fn call_once(path: &Path, method: &str, params: Value, timeout: Duration) -> Reply {
    let (rpc, _closed) = Rpc::connect(path).await.map_err(|e| RpcError::local(e.to_string()))?;
    rpc.call_timeout(method, params, timeout).await
}

/// `events.subscribe` on a new connection. The receiver ends when the stream does.
pub async fn subscribe(path: &Path, sp: &p::SubscribeParams) -> Result<(p::Subscribed, mpsc::Receiver<p::Event>), RpcError> {
    let s = tokio::time::timeout(Duration::from_secs(3), UnixStream::connect(path)).await.map_err(|_| RpcError::local("connect timed out"))?.map_err(|e| RpcError::local(e.to_string()))?;
    let (r, mut w) = s.into_split();
    let req = serde_json::to_string(&p::Request::new(1, p::methods::EVENTS_SUBSCRIBE, sp)).map_err(|e| RpcError::local(e.to_string()))?;
    w.write_all(format!("{req}\n").as_bytes()).await.map_err(|e| RpcError::local(e.to_string()))?;
    let mut lines = BufReader::new(r).lines();
    let first = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.map_err(|_| RpcError::local("events.subscribe: no answer"))?.map_err(|e| RpcError::local(e.to_string()))?.ok_or_else(|| RpcError::local("events.subscribe: closed"))?;
    let resp: p::Response = serde_json::from_str(&first).map_err(|e| RpcError::local(e.to_string()))?;
    let info: p::Subscribed = serde_json::from_value(from_response(resp)?).map_err(|e| RpcError::local(e.to_string()))?;
    let (tx, rx) = mpsc::channel(4096);
    tokio::spawn(async move {
        let _w = w; // keep the write half open: closing it ends the subscription
        while let Ok(Some(l)) = lines.next_line().await {
            if let Ok(n) = serde_json::from_str::<p::Notification>(&l) {
                if tx.send(n.params).await.is_err() {
                    break;
                }
            }
        }
    });
    Ok((info, rx))
}
