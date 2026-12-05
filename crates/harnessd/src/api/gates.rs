//! Gate decisions from the app, with an undo window and attribution.
//!
//! - Approving an irreversible kind (submit, final_pick, mission, kickoff: `slackfmt::irreversible`)
//!   is *held* for the undo window (60 s), then applied; `gate.undo` within the window cancels
//!   it, so nothing happened. The same rule as a 👍 in Slack.
//! - Everything else applies at once; `gate.undo` within the window re-opens the gate (and for
//!   an applied plan diff restores the previous plan).
//! - Each decision records `decision_via` in events.jsonl ("via app"), and the Slack gate
//!   message is edited with the same attribution.

use super::{bad, busy, check_rev, not_allowed, not_found, Api, ApiErr, R};
use crate::model::{Gate, GateStatus, Plan};
use crate::paths::Ws;
use hk_proto::{self as p, kinds, topics};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

enum Kind {
    /// The decision has not happened yet.
    Held { approve: bool, timer: tokio::task::AbortHandle },
    /// It happened; undo re-opens the gate (and restores the plan).
    Reopen { prev_plan: Option<Plan>, decided: Gate },
}

struct Entry {
    slug: String,
    gate: String,
    until: Instant,
    until_s: String,
    approve: bool,
    kind: Kind,
}

#[derive(Default)]
pub struct Undo {
    m: Mutex<BTreeMap<String, Entry>>,
}

impl Undo {
    fn pending_for(&self, slug: &str, gate: &str) -> Option<p::PendingUndo> {
        let now = Instant::now();
        self.m.lock().unwrap().iter().find(|(_, e)| e.slug == slug && e.gate == gate && e.until > now).map(|(t, e)| p::PendingUndo {
            token: t.clone(),
            until: e.until_s.clone(),
            decision: if e.approve { "approve" } else { "reject" }.into(),
            deferred: matches!(e.kind, Kind::Held { .. }),
        })
    }

    fn held(&self, slug: &str, gate: &str) -> bool {
        self.m.lock().unwrap().values().any(|e| e.slug == slug && e.gate == gate && matches!(e.kind, Kind::Held { .. }))
    }

    fn gc(&self) {
        let now = Instant::now();
        self.m.lock().unwrap().retain(|_, e| e.until > now || matches!(e.kind, Kind::Held { .. }));
    }
}

/// Attribution of every decided gate: gate id → "via ...", from `decision_via` events.
pub fn attributions(ws: &Ws) -> BTreeMap<String, String> {
    let rows: Vec<crate::model::Event> = crate::events::read_all(ws);
    let mut m = BTreeMap::new();
    for e in rows {
        match e.kind.as_str() {
            "decision_via" => {
                if let (Some(g), Some(v)) = (e.data["gate"].as_str(), e.data["via"].as_str()) {
                    m.insert(g.to_string(), v.to_string());
                }
            }
            "plan_applied" => {
                if let (Some(g), Some(v)) = (e.data["gate"].as_str(), e.data["via"].as_str()) {
                    m.entry(g.to_string()).or_insert_with(|| v.to_string());
                }
            }
            _ => {}
        }
    }
    m
}

/// Record how a gate was decided (events.jsonl; shown as "Approved via app 14:02").
pub fn record_via(ws: &Ws, gate: &str, via: &str, status: &str) {
    let _ = crate::ops::event(ws, "decision_via", json!({"gate": gate, "via": via, "status": status}));
}

pub fn gate_rev(g: &Gate) -> String {
    super::rev_value(g)
}

pub fn view(api: &Api, ws: &Ws, g: &Gate, via: &BTreeMap<String, String>) -> p::GateView {
    p::GateView {
        slug: ws.slug.clone(),
        id: g.id.clone(),
        kind: g.kind.clone(),
        status: format!("{:?}", g.status).to_lowercase(),
        ts: super::ts_s(&g.ts),
        summary: g.summary.clone(),
        data: g.data.clone(),
        irreversible: crate::slackfmt::irreversible(&g.kind),
        due: g.data.get("due").and_then(|d| d.as_str()).map(String::from),
        decided_via: via.get(&g.id).cloned(),
        pending: api.undo.pending_for(&ws.slug, &g.id),
        rev: gate_rev(g),
    }
}

fn open_gate(ws: &Ws, id: &str) -> R<Gate> {
    let g = crate::ops::gates(ws).map_err(ApiErr::from)?.get(id).cloned().ok_or_else(|| not_found(format!("{} has no gate {id}", ws.slug)))?;
    Ok(g)
}

fn via_label(v: &Option<String>) -> String {
    let v = v.as_deref().unwrap_or("app");
    if v.starts_with("via ") { v.to_string() } else { format!("via {v}") }
}

/// Decide now: attribution, the decision itself, events. Returns the decided row.
async fn apply(api: &Api, ws: &Ws, id: &str, approve: bool, via: &str) -> anyhow::Result<Gate> {
    crate::slackcmd::note_via(&ws.slug, id, via);
    if let Err(e) = crate::ops::gate_decide(ws, id, approve).await {
        crate::slackcmd::take_via(&ws.slug, id);
        return Err(e);
    }
    record_via(ws, id, via, if approve { "approved" } else { "rejected" });
    if approve {
        api.sup.wake(&ws.slug);
        api.sup.poke();
    }
    crate::ops::gates(ws)?.get(id).cloned().ok_or_else(|| anyhow::anyhow!("gate {id} vanished"))
}

/// `gate.choose` (E2): the user's per-pick choice on an open final-pick gate, as-is or the
/// finished refit. Submits nothing; approving the gate submits the chosen files. Returns the
/// updated gate (its rev changes, so approve against the new view).
pub fn choose(api: &Arc<Api>, pp: p::GateChooseParams) -> R<p::GateView> {
    let ws = api.ws_mut(&pp.slug)?;
    let g = open_gate(&ws, &pp.id)?;
    check_rev(&pp.m, &gate_rev(&g))?;
    if api.undo.held(&ws.slug, &g.id) {
        return Err(busy(format!("{} {} has a decision waiting out its undo window", ws.slug, g.id)));
    }
    crate::ops::set_final_choice(&ws, &g.id, &pp.exp, &pp.choice).map_err(|e| bad(format!("{e:#}")))?;
    let g = open_gate(&ws, &pp.id)?;
    api.publish(topics::GATE, kinds::GATE_UPDATED, Some(&ws.slug), json!({"id": g.id, "kind": g.kind, "what": "choice"}));
    Ok(view(api, &ws, &g, &attributions(&ws)))
}

/// `gate.approve` / `gate.reject`.
pub async fn decide(api: &Arc<Api>, pp: p::GateDecideParams, approve: bool) -> R<p::GateDecided> {
    let ws = api.ws_mut(&pp.slug)?;
    let g = open_gate(&ws, &pp.id)?;
    check_rev(&pp.m, &gate_rev(&g))?;
    if g.status != GateStatus::Open {
        return Err(ApiErr::new(hk_proto::codes::FAILED, format!("{} {} was already {:?}", ws.slug, g.id, g.status).to_lowercase()));
    }
    if api.undo.held(&ws.slug, &g.id) {
        return Err(busy(format!("{} {} has a decision waiting out its undo window", ws.slug, g.id)));
    }
    if approve {
        // G09: e.g. a kickoff gate whose must-confirm fields were never confirmed.
        if let Err(e) = crate::ops::approval_precheck(&ws, &g) {
            let _ = crate::ops::event(&ws, "approval_refused", json!({"gate": g.id, "kind": g.kind, "via": via_label(&pp.via), "why": format!("{e:#}")}));
            return Err(not_allowed(format!("{e:#}")));
        }
    }
    let irreversible = crate::slackfmt::irreversible(&g.kind);
    if approve && api.sup.held() && matches!(g.kind.as_str(), "submit" | "final_pick") {
        return Err(not_allowed("the service is held: submitting to Kaggle waits until you start it"));
    }
    let via = via_label(&pp.via);
    let window = api.cfg.undo_window;
    let until = Instant::now() + window;
    let until_s = super::ts_s(&(chrono::Utc::now() + chrono::Duration::from_std(window).unwrap_or_default()));
    let token = format!("u-{}", uuid::Uuid::new_v4().simple());
    api.undo.gc();
    if approve && irreversible {
        // Hold it: applied when the window runs out unless undone.
        let a2 = api.clone();
        let (slug, gid, tok, via2) = (ws.slug.clone(), g.id.clone(), token.clone(), via.clone());
        let timer = tokio::spawn(async move {
            tokio::time::sleep(window).await;
            let still = a2.undo.m.lock().unwrap().remove(&tok).is_some();
            if !still {
                return;
            }
            let Ok(ws) = a2.ws(&slug) else { return };
            match apply(&a2, &ws, &gid, true, &via2).await {
                Ok(_) => {}
                Err(e) => {
                    let _ = crate::ops::event(&ws, "decision_failed", json!({"gate": gid, "via": via2, "error": format!("{e:#}")}));
                    a2.publish(topics::GATE, kinds::GATE_FAILED, Some(&slug), json!({"id": gid, "error": format!("{e:#}")}));
                }
            }
        });
        api.undo.m.lock().unwrap().insert(token.clone(), Entry { slug: ws.slug.clone(), gate: g.id.clone(), until, until_s: until_s.clone(), approve, kind: Kind::Held { approve, timer: timer.abort_handle() } });
        // G34: durable, so a restart inside the window can tell the user it was lost.
        let _ = crate::ops::event(&ws, "decision_pending", json!({"gate": g.id, "via": via, "until": until_s}));
        api.publish(topics::GATE, kinds::GATE_PENDING, Some(&ws.slug), json!({"id": g.id, "kind": g.kind, "decision": "approve", "until": until_s, "via": via}));
        let gv = view(api, &ws, &g, &attributions(&ws));
        return Ok(p::GateDecided { ok: true, gate: gv, undo_token: Some(token), undo_until: Some(until_s), deferred: true });
    }
    let prev_plan = (approve && g.kind == "plan_diff").then(|| crate::store::load_json::<Plan>(&ws.plan_json()).ok()).flatten();
    let decided = apply(api, &ws, &g.id, approve, &via).await?;
    api.undo.m.lock().unwrap().insert(token.clone(), Entry { slug: ws.slug.clone(), gate: g.id.clone(), until, until_s: until_s.clone(), approve, kind: Kind::Reopen { prev_plan, decided: decided.clone() } });
    let gv = view(api, &ws, &decided, &attributions(&ws));
    Ok(p::GateDecided { ok: true, gate: gv, undo_token: Some(token), undo_until: Some(until_s), deferred: false })
}

/// `gate.undo`.
pub async fn undo(api: &Arc<Api>, pp: p::UndoParams) -> R<p::Undone> {
    let e = {
        let mut m = api.undo.m.lock().unwrap();
        let e = m.remove(&pp.token).ok_or_else(|| not_found("nothing to undo (the window has passed or the token is unknown)"))?;
        if e.until <= Instant::now() && !matches!(e.kind, Kind::Held { .. }) {
            return Err(not_found("the undo window has passed"));
        }
        e
    };
    let ws = api.ws(&e.slug)?;
    match e.kind {
        Kind::Held { approve, timer } => {
            timer.abort();
            record_via(&ws, &e.gate, "via app (undone)", if approve { "approval undone" } else { "rejection undone" });
            api.publish(topics::GATE, kinds::GATE_UNDONE, Some(&e.slug), json!({"id": e.gate, "how": "cancelled"}));
            Ok(p::Undone { ok: true, slug: e.slug, gate: e.gate, how: "cancelled".into() })
        }
        Kind::Reopen { prev_plan, decided } => {
            let now = crate::ops::gates(&ws).map_err(ApiErr::from)?.get(&e.gate).cloned().ok_or_else(|| not_found("gate vanished"))?;
            if gate_rev(&now) != gate_rev(&decided) {
                return Err(bad(format!("{} {} changed since (now {:?}); nothing undone", e.slug, e.gate, now.status)));
            }
            if let Some(pl) = prev_plan {
                crate::store::save_json(&ws.plan_json(), &pl).map_err(ApiErr::from)?;
                let _ = crate::ops::event(&ws, "plan_restored", json!({"gate": e.gate, "via": "app undo"}));
            }
            let reopened = Gate { status: GateStatus::Open, ts: crate::model::now(), ..decided };
            crate::store::append_jsonl(&ws.gates(), &reopened).map_err(ApiErr::from)?;
            let _ = crate::ops::event(&ws, "gate_reopened", json!({"id": e.gate, "via": "app undo"}));
            crate::ops::fire(&ws, &crate::ops::Happening::GateOpened { id: reopened.id.clone(), kind: reopened.kind.clone(), summary: reopened.summary.clone() });
            api.publish(topics::GATE, kinds::GATE_UNDONE, Some(&e.slug), json!({"id": e.gate, "how": "reopened"}));
            Ok(p::Undone { ok: true, slug: e.slug, gate: e.gate, how: "reopened".into() })
        }
    }
}

/// `plan.veto` / `plan.apply`: decide a pending plan_diff gate.
pub async fn plan_decide(api: &Arc<Api>, pp: p::PlanDecideParams, apply_it: bool) -> R<p::GateDecided> {
    let ws = api.ws_mut(&pp.slug)?;
    let pending: Vec<Gate> = crate::ops::gates(&ws).map_err(ApiErr::from)?.into_values().filter(|g| g.kind == "plan_diff" && g.status == GateStatus::Open).collect();
    let id = match pp.gate {
        Some(g) => g,
        None => match pending.as_slice() {
            [one] => one.id.clone(),
            [] => return Err(not_found(format!("{} has no pending plan change", ws.slug))),
            _ => return Err(bad("several plan changes are pending: say which gate")),
        },
    };
    if !pending.iter().any(|g| g.id == id) {
        return Err(not_found(format!("{id} is not a pending plan change")));
    }
    decide(api, p::GateDecideParams { slug: pp.slug, id, via: None, m: pp.m }, apply_it).await
}

#[allow(dead_code)]
pub fn value_of(g: &p::GateDecided) -> Value {
    serde_json::to_value(g).unwrap_or_default()
}
