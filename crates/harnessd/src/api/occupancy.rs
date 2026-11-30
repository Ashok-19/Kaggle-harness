//! `compute.occupancy` (docs/app-visual.md (d), M8): who holds each Claude slot, Kaggle session
//! and Colab VM right now, and who waits. Read only, from the files the governors keep under the
//! service's home (slot files, the session dir, Colab jobs); nothing is locked or removed.
//! `since_rev` makes the 2-second poll of the Compute screen cheap: an unchanged view answers
//! with its revision only.

use super::{Api, R};
use crate::sessions::{Governor, Kind};
use chrono::{DateTime, TimeZone, Utc};
use hk_proto::{self as p};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn sessions_dir(home: &Path) -> PathBuf {
    match std::env::var("HK_SESSIONS_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => home.join("locks").join("sessions"),
    }
}

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// An experiment id inside a kernel ref (`u/hk-titanic-e0012-f` → e0012). Pure.
pub fn exp_of(kref: &str) -> Option<String> {
    kref.split(['-', '/']).find(|p| p.len() == 5 && p.starts_with('e') && p[1..].chars().all(|c| c.is_ascii_digit())).map(String::from)
}

/// The view (no revision yet). `comp_slug`: Kaggle competition ref → slug.
pub fn build(home: &Path, comp_slug: &BTreeMap<String, String>, claude_cap: u32, cpu_cap: u32, gpu_cap: u32, colab_cap: u32, claude_wanting: Vec<String>, now: DateTime<Utc>) -> Vec<p::OccResource> {
    let slug_of = |c: &str| comp_slug.get(c).cloned().unwrap_or_else(|| c.to_string());
    let claude = p::OccResource {
        kind: "claude".into(),
        label: "Claude slots".into(),
        cap: claude_cap,
        holds: crate::daemon::slot_holders_in(home)
            .into_iter()
            .map(|(i, slug, since)| p::OccHold { slot: i as u32, slug: slug.unwrap_or_default(), exp: None, what: "Claude worker".into(), since: since.and_then(|s| Utc.timestamp_opt(s, 0).single()).map(ts) })
            .collect(),
        wanting: claude_wanting,
    };
    let dir = sessions_dir(home);
    let recs = Governor::read_live_in(&dir, now);
    let waiting = Governor::read_waiting_in(&dir, now);
    let kaggle = |kind: Kind, label: &str, cap: u32| {
        let holds = recs
            .iter()
            .filter(|r| r.kind == kind)
            .enumerate()
            .map(|(i, r)| p::OccHold {
                slot: i as u32,
                slug: slug_of(&r.comp),
                exp: r.kref.as_deref().and_then(exp_of),
                what: r.kref.clone().map(|k| k.rsplit('/').next().unwrap_or(&k).to_string()).unwrap_or_else(|| "reserved, pushing".into()),
                since: Some(ts(r.taken)),
            })
            .collect();
        p::OccResource { kind: format!("kaggle_{}", kind.as_str()), label: label.into(), cap, holds, wanting: waiting.iter().filter(|(k, _)| k == kind.as_str()).map(|(_, c)| slug_of(c)).collect() }
    };
    let colab = p::OccResource {
        kind: "colab".into(),
        label: "Colab VMs".into(),
        cap: colab_cap,
        holds: super::colab_api::jobs(home).into_iter().enumerate().map(|(i, j)| p::OccHold { slot: i as u32, slug: j.slug, exp: Some(j.exp), what: format!("{} · {}", j.machine, j.phase), since: None }).collect(),
        wanting: vec![],
    };
    vec![claude, kaggle(Kind::Cpu, "Kaggle CPU sessions", cpu_cap), kaggle(Kind::Gpu, "Kaggle GPU sessions", gpu_cap), colab]
}

pub fn compute_occupancy(api: &Arc<Api>, pp: p::OccupancyParams) -> R<p::Occupancy> {
    let home = &api.home;
    let mut comp_slug = BTreeMap::new();
    for s in api.slugs() {
        if let Ok(ws) = api.ws(&s) {
            if let Ok(c) = crate::ops::load_comp(&ws) {
                comp_slug.insert(c.competition, s);
            }
        }
    }
    let cc = crate::concurrency::current();
    let colab_cap = crate::colab::load_cfg_in(home).max_vms as u32;
    let resources = build(home, &comp_slug, cc.claude_slots, cc.kaggle_cpu_sessions, cc.kaggle_gpu_sessions, colab_cap, crate::daemon::slot_wanting(), Utc::now());
    let rev = super::rev_value(&resources);
    if pp.since_rev.as_deref() == Some(rev.as_str()) {
        return Ok(p::Occupancy { rev, unchanged: true, resources: vec![] });
    }
    Ok(p::Occupancy { rev, unchanged: false, resources })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_ids_from_kernel_refs() {
        assert_eq!(exp_of("u/hk-titanic-e0012-f").as_deref(), Some("e0012"));
        assert_eq!(exp_of("u/hk-gq-e0001-audit-a-0").as_deref(), Some("e0001"));
        assert_eq!(exp_of("u/hk-titanic-split"), None);
    }

    /// Slot files and session records under a home become lanes; the reader changes nothing.
    #[test]
    fn reads_holders_without_touching_files() {
        let d = tempfile::tempdir().unwrap();
        let locks = d.path().join("locks");
        std::fs::create_dir_all(locks.join("sessions")).unwrap();
        let me = std::process::id();
        let start = crate::paths::my_start();
        std::fs::write(locks.join("claude-slot-1.lock"), format!("{me} {start} titanic 1764500000")).unwrap();
        std::fs::write(locks.join("claude-slot-0.lock"), format!("{me} {start}")).unwrap();
        let now = Utc::now();
        let rec = serde_json::json!({"id": "x1", "kind": "cpu", "comp": "titanic-kaggle", "kref": "u/hk-titanic-e0012-f", "pid": me, "taken": now, "expires": now + chrono::Duration::hours(1)});
        std::fs::write(locks.join("sessions").join("k-x1.json"), rec.to_string()).unwrap();
        std::fs::write(locks.join("sessions").join("w-gpu-gq-1.json"), serde_json::json!({"comp": "gq-kaggle", "kind": "gpu", "pid": me, "ts": now}).to_string()).unwrap();
        let before: Vec<_> = walk(d.path());
        let map: BTreeMap<String, String> = [("titanic-kaggle".to_string(), "titanic".to_string()), ("gq-kaggle".to_string(), "gq".to_string())].into();
        let v = build(d.path(), &map, 3, 5, 2, 3, vec!["gq".into()], now);
        let claude = &v[0];
        assert_eq!(claude.holds.iter().map(|h| (h.slot, h.slug.as_str())).collect::<Vec<_>>(), [(0, ""), (1, "titanic")], "an old slot file has no competition");
        assert_eq!(claude.wanting, ["gq"]);
        let cpu = &v[1];
        assert_eq!((cpu.holds[0].slug.as_str(), cpu.holds[0].exp.as_deref(), cpu.holds[0].what.as_str()), ("titanic", Some("e0012"), "hk-titanic-e0012-f"));
        assert_eq!(v[2].wanting, ["gq"], "GPU waiting marker");
        assert_eq!(walk(d.path()), before, "read only");
    }

    fn walk(p: &Path) -> Vec<(PathBuf, u64)> {
        let mut v = vec![];
        for e in std::fs::read_dir(p).unwrap().flatten() {
            if e.path().is_dir() {
                v.extend(walk(&e.path()));
            } else {
                v.push((e.path(), e.metadata().unwrap().len()));
            }
        }
        v.sort();
        v
    }
}
