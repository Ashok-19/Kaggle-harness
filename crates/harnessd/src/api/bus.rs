//! The event bus: every event gets a `seq`, the last `ring` events are kept for `since_seq`
//! replay, and each subscriber has a bounded queue. A subscriber that falls behind (queue full)
//! is dropped: its stream ends with `resync_required` and the client re-reads state and
//! resubscribes.
//!
//! Feeds: supervisor events (`Supervisor::emit`), loop happenings (`ops::fire`), kickoff
//! pushes, the events.jsonl and transcript tails, ops, and the API's own changes.

use hk_proto::{self as p, kinds, topics};
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use tokio::sync::mpsc;

pub struct Bus {
    inner: Mutex<Inner>,
    ring_cap: usize,
    queue_cap: usize,
    next_sub: AtomicU64,
}

struct Inner {
    seq: u64,
    /// The seq of the oldest event ever dropped from the ring (0: none dropped).
    dropped_upto: u64,
    ring: VecDeque<p::Event>,
    subs: Vec<Sub>,
}

struct Sub {
    id: u64,
    topics: HashSet<String>,
    slugs: HashSet<String>,
    tx: mpsc::Sender<p::Event>,
    overflow: Arc<AtomicBool>,
}

fn wants(topics: &HashSet<String>, slugs: &HashSet<String>, e: &p::Event) -> bool {
    (topics.is_empty() || topics.contains(&e.topic)) && (slugs.is_empty() || e.slug.as_ref().map(|s| slugs.contains(s)).unwrap_or(true))
}

/// What a new subscriber gets.
pub struct Subscription {
    pub id: u64,
    pub info: p::Subscribed,
    pub replay: Vec<p::Event>,
    /// `since_seq` is older than the buffer: the client must resync first.
    pub too_old: bool,
    pub rx: mpsc::Receiver<p::Event>,
    pub overflow: Arc<AtomicBool>,
}

impl Bus {
    pub fn new(ring_cap: usize, queue_cap: usize) -> Arc<Bus> {
        Arc::new(Bus { inner: Mutex::new(Inner { seq: 0, dropped_upto: 0, ring: VecDeque::new(), subs: vec![] }), ring_cap: ring_cap.max(1), queue_cap: queue_cap.max(1), next_sub: AtomicU64::new(1) })
    }

    pub fn seq(&self) -> u64 {
        self.inner.lock().unwrap().seq
    }

    pub fn subscribers(&self) -> usize {
        self.inner.lock().unwrap().subs.len()
    }

    /// Does anyone listen to this topic?
    pub fn has_listener(&self, topic: &str) -> bool {
        self.inner.lock().unwrap().subs.iter().any(|s| s.topics.is_empty() || s.topics.contains(topic))
    }

    pub fn publish(&self, topic: &str, kind: &str, slug: Option<&str>, data: Value) -> u64 {
        let mut g = self.inner.lock().unwrap();
        g.seq += 1;
        let e = p::Event { seq: g.seq, ts: super::now_s(), topic: topic.into(), kind: kind.into(), slug: slug.map(String::from), data };
        g.ring.push_back(e.clone());
        while g.ring.len() > self.ring_cap {
            if let Some(old) = g.ring.pop_front() {
                g.dropped_upto = old.seq;
            }
        }
        g.subs.retain(|s| {
            if !wants(&s.topics, &s.slugs, &e) {
                return !s.tx.is_closed();
            }
            match s.tx.try_send(e.clone()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    s.overflow.store(true, Ordering::SeqCst);
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
        e.seq
    }

    pub fn subscribe(&self, sp: &p::SubscribeParams) -> Subscription {
        let (tx, rx) = mpsc::channel(self.queue_cap);
        let overflow = Arc::new(AtomicBool::new(false));
        let topics: HashSet<String> = sp.topics.iter().cloned().collect();
        let slugs: HashSet<String> = sp.slugs.iter().cloned().collect();
        let id = self.next_sub.fetch_add(1, Ordering::SeqCst);
        let mut g = self.inner.lock().unwrap();
        let (replay, too_old) = match sp.since_seq {
            None => (vec![], false),
            Some(s) if s < g.dropped_upto => (vec![], true),
            Some(s) => (g.ring.iter().filter(|e| e.seq > s && wants(&topics, &slugs, e)).cloned().collect(), false),
        };
        let info = p::Subscribed { subscribed: true, seq: g.seq, replayed: replay.len() as u64, queue: self.queue_cap };
        g.subs.push(Sub { id, topics, slugs, tx, overflow: overflow.clone() });
        Subscription { id, info, replay, too_old, rx, overflow }
    }

    pub fn unsubscribe(&self, id: u64) {
        self.inner.lock().unwrap().subs.retain(|s| s.id != id);
    }

    /// The per-client `resync_required` (not part of the shared sequence).
    pub fn resync_event(&self, reason: &str, last_seq: u64) -> p::Event {
        p::Event { seq: last_seq, ts: super::now_s(), topic: topics::STREAM.into(), kind: kinds::RESYNC_REQUIRED.into(), slug: None, data: serde_json::to_value(p::Resync { reason: reason.into(), last_seq }).unwrap_or(Value::Null) }
    }
}

// ---------- process-wide feeds (ops hooks and kickoff sinks are process-global) ----------

static BUSES: Mutex<Vec<Weak<Bus>>> = Mutex::new(Vec::new());
static HOOKED: OnceLock<()> = OnceLock::new();

fn each_bus(f: impl Fn(&Bus)) {
    let mut v = BUSES.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|w| w.strong_count() > 0);
    for b in v.iter().filter_map(|w| w.upgrade()) {
        f(&b);
    }
}

/// Map a loop happening to a topic and kind.
pub fn happening_event(h: &crate::ops::Happening) -> (&'static str, &'static str) {
    use crate::ops::Happening as H;
    match h {
        H::LedgerRow { .. } => (topics::LEDGER, kinds::LEDGER_ROW),
        H::NewChampion { .. } => (topics::LEDGER, kinds::CHAMPION_NEW),
        H::ChampionRevoked { .. } => (topics::LEDGER, kinds::CHAMPION_REVOKED),
        H::Submitted { .. } => (topics::LEDGER, kinds::SUBMITTED),
        H::LbScore { .. } => (topics::LEDGER, kinds::LB_SCORE),
        H::GateOpened { .. } => (topics::GATE, kinds::GATE_OPENED),
        H::GateDecided { .. } => (topics::GATE, kinds::GATE_DECIDED),
        H::PlanApplied { .. } => (topics::PLAN, kinds::PLAN_APPLIED),
        H::PhaseChanged { .. } => (topics::PLAN, kinds::PHASE_CHANGED),
        H::FinalPicks { .. } => (topics::PLAN, kinds::FINAL_PICKS),
        H::BankPruned { .. } => (topics::LEDGER, kinds::BANK_PRUNED),
    }
}

/// Register a bus for the process-wide feeds (installed once per process).
pub fn register_global(bus: &Arc<Bus>) {
    BUSES.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(bus));
    HOOKED.get_or_init(|| {
        crate::ops::add_hook(Box::new(|ws, h| {
            let (topic, kind) = happening_event(h);
            let data = serde_json::to_value(h).unwrap_or(Value::Null);
            each_bus(|b| {
                b.publish(topic, kind, Some(&ws.slug), data.clone());
            });
        }));
        crate::stages::subscribe(Box::new(|ws, r| {
            let data = serde_json::to_value(r).unwrap_or(Value::Null);
            each_bus(|b| {
                b.publish(topics::EXP, kinds::EXP_STAGE, Some(&ws.slug), data.clone());
            });
        }));
        crate::kickoff::subscribe(Box::new(|slug, kind, data| {
            each_bus(|b| {
                b.publish(topics::KICKOFF, kind, Some(slug), data.clone());
            });
        }));
        // A live Claude usage reading was saved: the app re-reads `usage.get`.
        crate::usage::subscribe(Box::new(|| {
            each_bus(|b| {
                b.publish(topics::USAGE, kinds::USAGE_CHANGED, None, serde_json::json!({"reading": true}));
            });
        }));
        // Adaptive controller transitions (only those: never one per sample).
        crate::adaptive::subscribe(Box::new(|data| {
            each_bus(|b| {
                b.publish(topics::LIMITS, kinds::LIMITS_ADAPTIVE, None, data.clone());
            });
        }));
    });
}

/// Supervisor events (`Supervisor::emit`) → the `service` topic.
pub async fn forward_supervisor(mut rx: tokio::sync::broadcast::Receiver<Value>, bus: Arc<Bus>) {
    loop {
        match rx.recv().await {
            Ok(v) => {
                let kind = v.get("kind").and_then(|k| k.as_str()).unwrap_or("supervisor").to_string();
                let slug = v.get("slug").and_then(|s| s.as_str()).map(String::from);
                let data = v.get("data").cloned().unwrap_or(json!(null));
                bus.publish(topics::SERVICE, &kind, slug.as_deref(), data);
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                bus.publish(topics::SERVICE, "lagged", None, json!({"missed": n}));
            }
            Err(_) => return,
        }
    }
}
