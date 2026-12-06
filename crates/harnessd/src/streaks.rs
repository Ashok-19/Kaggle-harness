//! Consecutive identical errors, per scope (a lane, an objective experiment): the loop must
//! never retry the same failure forever. A scope's streak grows while the same error repeats
//! and restarts at 1 when the error changes; a step that works clears it.
//! Kept in `<ws>/error_streaks.json` so a restart does not reset the count.

use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use serde_json::{json, Value};

/// Identical errors in a row before the harness stops retrying and moves on.
pub const STREAK_MAX: u32 = 3;

/// The part of an error that says what went wrong: lower case, digits and hex ids blanked (a
/// kernel version, a timestamp or a session id must not make the same failure look new). Pure.
pub fn err_key(text: &str) -> String {
    let t = text.to_lowercase();
    let mut out = String::with_capacity(160);
    let mut last_hash = false;
    for c in t.chars() {
        if out.chars().count() >= 160 {
            break;
        }
        if c.is_ascii_digit() {
            if !last_hash {
                out.push('#');
            }
            last_hash = true;
        } else {
            out.push(c);
            last_hash = false;
        }
    }
    out
}

/// The next count for a scope that saw `key` after `prev` (its last key and count). Pure.
pub fn next(prev: Option<(&str, u32)>, key: &str) -> u32 {
    match prev {
        Some((k, n)) if k == key => n + 1,
        _ => 1,
    }
}

/// Is this error Kaggle's safety refusal of a kernel that came back public? Pure.
pub fn is_not_private(text: &str) -> bool {
    text.contains("is NOT private after push")
}

/// The kernel ref named by the not-private safety error ("kernel <ref> is NOT private"). Pure.
pub fn not_private_ref(text: &str) -> Option<String> {
    let i = text.find("SAFETY: kernel ")? + "SAFETY: kernel ".len();
    text[i..].split_whitespace().next().map(String::from)
}

fn path(ws: &Ws) -> std::path::PathBuf {
    ws.root.join("error_streaks.json")
}

/// Count one more error in `scope`; returns the streak (1 for a new error).
pub fn bump(ws: &Ws, scope: &str, text: &str) -> Result<u32> {
    let _l = store::lock_exclusive(&path(ws))?;
    let mut m: serde_json::Map<String, Value> = store::load_json(&path(ws)).unwrap_or_default();
    let key = err_key(text);
    let prev = m.get(scope).and_then(|v| Some((v["key"].as_str()?.to_string(), v["n"].as_u64()? as u32)));
    let n = next(prev.as_ref().map(|(k, n)| (k.as_str(), *n)), &key);
    m.insert(scope.to_string(), json!({"key": key, "n": n, "ts": chrono::Utc::now()}));
    store::save_json(&path(ws), &m)?;
    Ok(n)
}

/// A step in `scope` worked (or the scope ended): forget its streak.
pub fn clear(ws: &Ws, scope: &str) {
    let p = path(ws);
    if !p.exists() {
        return;
    }
    let Ok(_l) = store::lock_exclusive(&p) else { return };
    let mut m: serde_json::Map<String, Value> = store::load_json(&p).unwrap_or_default();
    if m.remove(scope).is_some() {
        let _ = store::save_json(&p, &m);
    }
}

/// The open gate of `kind`, if any.
pub fn open_gate_of(ws: &Ws, kind: &str) -> Option<crate::model::Gate> {
    crate::ops::gates(ws).ok()?.into_values().find(|g| g.kind == kind && g.status == crate::model::GateStatus::Open)
}

/// A kernel came back public: one `kernel_private` gate per competition (app + Slack). While it
/// is open no experiment kernel is pushed; approving it lets the next push read the
/// visibility back again (the re-check), rejecting it pauses the competition.
pub fn kernel_private_gate(ws: &Ws, text: &str) -> Result<String> {
    if let Some(g) = open_gate_of(ws, "kernel_private") {
        return Ok(g.id);
    }
    let kref = not_private_ref(text).unwrap_or_else(|| "a pushed kernel".into());
    let summary = format!(
        "SAFETY: Kaggle says {kref} is not private after the harness pushed it as private. No experiment kernel is pushed until you check it: open https://www.kaggle.com/code/{kref} and make it private (or delete it), then approve to re-check; reject pauses {}.",
        ws.slug
    );
    crate::ops::open_gate(ws, "kernel_private", &summary, json!({"kref": kref, "error": store::tail(text, 400)}))
}

/// Pause on an expired Kaggle (or Claude) login instead of counting the error: the login watcher
/// resumes the competition once the login works again. True when it paused (or already was).
pub fn auth_paused(ws: &Ws, text: &str) -> bool {
    let Some(which) = crate::serve::auth_failure(text) else { return false };
    let st = crate::context::load_state(ws).ok();
    if st.as_ref().map(|s| s.paused).unwrap_or(false) {
        return true;
    }
    if let Err(e) = crate::serve::auth_pause(ws, which, text) {
        println!("auth pause: {e:#}");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_errors_count_up_and_a_new_one_starts_over() {
        let a = err_key("kaggle push rejected: kernel u/hk-x-e0012-f version 7 at 2026-12-01 10:00");
        let b = err_key("kaggle push rejected: kernel u/hk-x-e0012-f version 8 at 2026-12-01 10:05");
        assert_eq!(a, b, "numbers never make the same error look new");
        assert_eq!(next(None, &a), 1);
        assert_eq!(next(Some((&a, 1)), &b), 2);
        assert_eq!(next(Some((&a, 2)), &a), STREAK_MAX);
        assert_eq!(next(Some((&a, 2)), &err_key("no split")), 1);
        assert!(err_key(&"x".repeat(1000)).chars().count() <= 160);
    }

    #[test]
    fn the_not_private_refusal_is_recognised_with_its_kernel() {
        let t = "e0003: SAFETY: kernel alice/hk-gq-e0003-s is NOT private after push (is_private=Some(Bool(false))); refusing to continue.";
        assert!(is_not_private(t));
        assert_eq!(not_private_ref(t).as_deref(), Some("alice/hk-gq-e0003-s"));
        assert!(!is_not_private("kernel push rejected"));
    }

    #[test]
    fn streaks_persist_per_scope_and_clear() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "s".into(), root: d.path().to_path_buf() };
        assert_eq!(bump(&ws, "lane:e1", "boom 1").unwrap(), 1);
        assert_eq!(bump(&ws, "lane:e1", "boom 2").unwrap(), 2);
        assert_eq!(bump(&ws, "lane:e2", "boom").unwrap(), 1, "another scope");
        clear(&ws, "lane:e1");
        assert_eq!(bump(&ws, "lane:e1", "boom").unwrap(), 1);
    }
}
