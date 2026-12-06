//! App-side competition metadata, kept by the service in `<hk_home>/app/meta.json`: display
//! name (the slug never changes), pin and order, archive (read-only), mute and snooze
//! (desktop notifications), notes, and the "last seen" marker. Agents never read it.

use super::{bad, check_rev, not_found, ApiErr, Api, R};
use hk_proto::{self as p, kinds, methods as m, topics};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct File {
    #[serde(default)]
    comps: BTreeMap<String, p::CompMeta>,
}

pub struct MetaStore {
    path: PathBuf,
    persist: bool,
    data: Mutex<BTreeMap<String, p::CompMeta>>,
}

/// slug → (muted, snooze_until) for the notification path (no file reads there).
static QUIET: RwLock<BTreeMap<String, (bool, Option<chrono::DateTime<chrono::Utc>>)>> = RwLock::new(BTreeMap::new());

/// slug → when the app last marked the competition seen (`comp.seen`), for held Slack posts.
static SEEN: RwLock<BTreeMap<String, chrono::DateTime<chrono::Utc>>> = RwLock::new(BTreeMap::new());

pub fn seen_at(slug: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    SEEN.read().unwrap_or_else(|e| e.into_inner()).get(slug).copied()
}

fn publish_seen(d: &BTreeMap<String, p::CompMeta>) {
    let mut g = SEEN.write().unwrap_or_else(|e| e.into_inner());
    for (s, mt) in d {
        if let Some(t) = mt.last_seen.as_ref().and_then(|l| chrono::DateTime::parse_from_rfc3339(&l.ts).ok()) {
            g.insert(s.clone(), t.with_timezone(&chrono::Utc));
        }
    }
}

pub fn quiet_now(slug: &str) -> bool {
    let g = QUIET.read().unwrap_or_else(|e| e.into_inner());
    match g.get(slug) {
        Some((true, _)) => true,
        Some((_, Some(t))) => *t > chrono::Utc::now(),
        _ => false,
    }
}

fn publish_quiet(d: &BTreeMap<String, p::CompMeta>) {
    let mut g = QUIET.write().unwrap_or_else(|e| e.into_inner());
    for (s, mt) in d {
        g.insert(s.clone(), (mt.muted, mt.snooze_until.as_deref().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&chrono::Utc))));
    }
}

impl MetaStore {
    pub fn open(home: &Path, persist: bool) -> MetaStore {
        let path = home.join("app").join("meta.json");
        let f: File = crate::store::load_json(&path).unwrap_or_default();
        publish_quiet(&f.comps);
        if persist {
            publish_seen(&f.comps);
        }
        MetaStore { path, persist, data: Mutex::new(f.comps) }
    }

    pub fn get(&self, slug: &str) -> p::CompMeta {
        self.data.lock().unwrap().get(slug).cloned().unwrap_or_default()
    }

    pub fn rev(&self, slug: &str) -> String {
        super::rev_value(&self.get(slug))
    }

    /// Change one competition's metadata and save.
    pub fn update(&self, slug: &str, f: impl FnOnce(&mut p::CompMeta)) -> R<p::CompMeta> {
        let mut d = self.data.lock().unwrap();
        let e = d.entry(slug.to_string()).or_default();
        f(e);
        let out = e.clone();
        if out == p::CompMeta::default() {
            d.remove(slug);
        }
        if self.persist {
            crate::paths::ensure_dir(self.path.parent().unwrap()).map_err(ApiErr::from)?;
            crate::store::save_json(&self.path, &File { comps: d.clone() }).map_err(ApiErr::from)?;
            publish_seen(&d);
        }
        publish_quiet(&d);
        Ok(out)
    }
}

impl MetaStore {
    /// Set the whole order atomically: `slugs` first (0..n), then every other competition in
    /// its current order. One lock, one save. Returns the changed `(slug, meta)` pairs.
    pub fn set_order(&self, all: &[String], slugs: &[String]) -> R<Vec<(String, p::CompMeta)>> {
        let mut d = self.data.lock().unwrap();
        let mut rest: Vec<&String> = all.iter().filter(|s| !slugs.contains(s)).collect();
        rest.sort_by_key(|s| (d.get(*s).and_then(|m| m.order).unwrap_or(i64::MAX), (*s).clone()));
        let full: Vec<&String> = slugs.iter().chain(rest).collect();
        let before = d.clone();
        for (i, s) in full.iter().enumerate() {
            d.entry((*s).clone()).or_default().order = Some(i as i64);
        }
        d.retain(|_, m| *m != p::CompMeta::default());
        if self.persist {
            if let Err(e) = crate::paths::ensure_dir(self.path.parent().unwrap()).map_err(ApiErr::from).and_then(|_| crate::store::save_json(&self.path, &File { comps: d.clone() }).map_err(ApiErr::from)) {
                *d = before;
                return Err(e);
            }
        }
        publish_quiet(&d);
        Ok(full.iter().filter(|s| before.get(**s).and_then(|m| m.order) != d.get(**s).and_then(|m| m.order)).map(|s| ((*s).clone(), d.get(*s).cloned().unwrap_or_default())).collect())
    }

    /// Revision of every competition's order position.
    pub fn order_rev(&self, all: &[String]) -> String {
        let d = self.data.lock().unwrap();
        let v: Vec<(&String, Option<i64>)> = all.iter().map(|s| (s, d.get(s).and_then(|m| m.order))).collect();
        super::rev_value(&v)
    }
}

/// `comp.order.set`.
pub fn order_set(api: &Api, pp: p::CompOrderSetParams) -> R<p::CompOrder> {
    let all = api.slugs();
    let mut seen = std::collections::BTreeSet::new();
    for s in &pp.slugs {
        if !all.contains(s) {
            return Err(not_found(format!("no competition workspace '{s}'")));
        }
        if !seen.insert(s) {
            return Err(bad(format!("'{s}' is listed twice")));
        }
    }
    check_rev(&pp.m, &api.meta.order_rev(&all))?;
    let changed = api.meta.set_order(&all, &pp.slugs)?;
    for (s, meta) in changed {
        api.publish(topics::COMP, kinds::META_CHANGED, Some(&s), serde_json::to_value(&meta).unwrap_or_default());
    }
    Ok(order_view(api))
}

/// Every competition, first = top, with the order's revision.
pub fn order_view(api: &Api) -> p::CompOrder {
    let all = api.slugs();
    let mut slugs = all.clone();
    slugs.sort_by_key(|s| (api.meta.get(s).order.unwrap_or(i64::MAX), s.clone()));
    p::CompOrder { slugs, rev: api.meta.order_rev(&all) }
}

fn parse_ts(s: &str) -> R<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s).map(|t| t.with_timezone(&chrono::Utc)).map_err(|_| bad(format!("'{s}' is not an RFC 3339 time")))
}

/// `comp.rename|pin|order|archive|mute|snooze|notes.set|seen`.
pub fn apply(api: &Api, method: &str, pp: p::MetaParams) -> R<p::MetaView> {
    let ws = api.ws(&pp.slug)?;
    check_rev(&pp.m, &api.meta.rev(&pp.slug))?;
    let on = || pp.on.ok_or_else(|| bad("missing 'on'"));
    let meta = match method {
        m::COMP_RENAME => {
            let name = pp.text.clone().unwrap_or_default().trim().to_string();
            if name.chars().count() > 80 {
                return Err(bad("a display name is at most 80 characters"));
            }
            api.meta.update(&pp.slug, |x| x.display_name = (!name.is_empty() && name != pp.slug).then_some(name))?
        }
        m::COMP_PIN => {
            let v = on()?;
            api.meta.update(&pp.slug, |x| x.pinned = v)?
        }
        m::COMP_ORDER => {
            let o = pp.order.ok_or_else(|| bad("missing 'order'"))?;
            api.meta.update(&pp.slug, |x| x.order = Some(o))?
        }
        m::COMP_ARCHIVE => {
            let v = on()?;
            // Archiving stops the loop (a reduction: one click). Unarchiving leaves it paused.
            // Already paused (by the user, or for a login): left as it is.
            let paused = crate::context::load_state(&ws).is_ok_and(|st| st.paused);
            if v && !paused && api.mode == super::Mode::Live {
                crate::ops::set_paused(&ws, true).map_err(ApiErr::from)?;
                api.sup.poke();
            }
            api.meta.update(&pp.slug, |x| x.archived = v)?
        }
        m::COMP_MUTE => {
            let v = on()?;
            api.meta.update(&pp.slug, |x| x.muted = v)?
        }
        m::COMP_SNOOZE => {
            let until = match (&pp.until, pp.for_s) {
                (Some(u), _) => Some(super::ts_s(&parse_ts(u)?)),
                (None, Some(s)) => Some(super::ts_s(&(chrono::Utc::now() + chrono::Duration::seconds(s as i64)))),
                (None, None) => None,
            };
            api.meta.update(&pp.slug, |x| x.snooze_until = until)?
        }
        m::COMP_NOTES_SET => {
            let t = pp.text.clone().unwrap_or_default();
            if t.len() > 64 * 1024 {
                return Err(bad("notes are at most 64 KiB"));
            }
            api.meta.update(&pp.slug, |x| x.notes = t)?
        }
        m::COMP_SEEN => {
            let rows = super::views::ledger_rows(&ws);
            let comp = crate::ops::load_comp(&ws).ok();
            let best = comp.as_ref().and_then(|c| super::views::best_of(&rows, c));
            let seen = p::LastSeen { ts: super::now_s(), seq: pp.seq.unwrap_or_else(|| api.bus.seq()), ledger_len: rows.len() as u32, best };
            api.meta.update(&pp.slug, |x| x.last_seen = Some(seen))?
        }
        _ => return Err(bad(format!("not a metadata method: {method}"))),
    };
    api.publish(topics::COMP, kinds::META_CHANGED, Some(&pp.slug), serde_json::to_value(&meta).unwrap_or_default());
    Ok(p::MetaView { slug: pp.slug.clone(), rev: api.meta.rev(&pp.slug), meta })
}
