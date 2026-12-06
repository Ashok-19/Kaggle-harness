//! Live occupancy history (docs/app-visual.md (d), M8): the service answers `compute.occupancy`
//! with who holds each slot now; this keeps the last two hours as segments per lane, built from
//! the successive answers (a hold that disappears ends; a new one starts at its `since`). Only
//! changes come over the socket: an unchanged answer is just its revision. Pure and tested.

use hk_proto::Occupancy;
use std::collections::BTreeMap;

/// How much history the lanes show.
pub const WINDOW_S: f64 = 2.0 * 3600.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Seg {
    pub slug: String,
    pub what: String,
    pub exp: Option<String>,
    pub start: f64,
    /// None: still held.
    pub end: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    pub rev: String,
    /// (resource kind, lane) → segments, oldest first.
    pub lanes: BTreeMap<(String, u32), Vec<Seg>>,
    /// The last full answer (labels, caps, who waits).
    pub last: Occupancy,
    /// When the last answer (changed or not) came (unix seconds; 0: never).
    pub read_at: f64,
}

fn parse(s: &str) -> Option<f64> {
    crate::fmt::parse_ts(s).map(|t| t.timestamp() as f64)
}

impl History {
    /// Apply an answer received at `now` (unix seconds).
    pub fn apply(&mut self, o: &Occupancy, now: f64) {
        self.rev = o.rev.clone();
        self.read_at = now;
        if o.unchanged {
            return;
        }
        let mut seen: BTreeMap<(String, u32), ()> = BTreeMap::new();
        for r in &o.resources {
            for h in &r.holds {
                let key = (r.kind.clone(), h.slot);
                seen.insert(key.clone(), ());
                let segs = self.lanes.entry(key).or_default();
                let same = segs.last().is_some_and(|s| s.end.is_none() && s.slug == h.slug && s.what == h.what);
                if same {
                    continue;
                }
                if let Some(s) = segs.last_mut().filter(|s| s.end.is_none()) {
                    s.end = Some(now);
                }
                let start = h.since.as_deref().and_then(parse).unwrap_or(now).min(now);
                segs.push(Seg { slug: h.slug.clone(), what: h.what.clone(), exp: h.exp.clone(), start, end: None });
            }
        }
        // Lanes no longer held: their open segment ends now.
        for (k, segs) in self.lanes.iter_mut() {
            if !seen.contains_key(k) {
                if let Some(s) = segs.last_mut().filter(|s| s.end.is_none()) {
                    s.end = Some(now);
                }
            }
        }
        // Forget what left the window.
        for segs in self.lanes.values_mut() {
            segs.retain(|s| s.end.is_none_or(|e| e > now - WINDOW_S));
        }
        self.last = o.clone();
    }

    /// The competitions on screen, in a stable order (first seen first): index 0 is drawn on a
    /// plain neutral fill, index 1 hatched, and so on (never a status colour).
    pub fn comps(&self) -> Vec<String> {
        let mut segs: Vec<&Seg> = self.lanes.values().flatten().collect();
        segs.sort_by(|a, b| a.start.total_cmp(&b.start));
        let mut out: Vec<String> = vec![];
        for s in segs {
            if !s.slug.is_empty() && !out.contains(&s.slug) {
                out.push(s.slug.clone());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hk_proto::{OccHold, OccResource};

    fn occ(rev: &str, holds: Vec<(u32, &str, &str)>) -> Occupancy {
        Occupancy { rev: rev.into(), unchanged: false, resources: vec![OccResource { kind: "kaggle_cpu".into(), label: "Kaggle CPU sessions".into(), cap: 5, holds: holds.into_iter().map(|(slot, slug, what)| OccHold { slot, slug: slug.into(), what: what.into(), ..Default::default() }).collect(), wanting: vec![] }] }
    }

    #[test]
    fn segments_from_deltas() {
        let mut h = History::default();
        h.apply(&occ("a", vec![(0, "titanic", "k1"), (1, "gq", "k2")]), 100.0);
        assert_eq!(h.lanes[&("kaggle_cpu".into(), 0)].len(), 1);
        // Unchanged: nothing moves.
        h.apply(&Occupancy { rev: "a".into(), unchanged: true, resources: vec![] }, 110.0);
        assert!(h.lanes[&("kaggle_cpu".into(), 0)][0].end.is_none());
        // Lane 0 changes hands, lane 1 is released.
        h.apply(&occ("b", vec![(0, "gq", "k3")]), 200.0);
        let l0 = &h.lanes[&("kaggle_cpu".into(), 0)];
        assert_eq!((l0[0].end, l0[1].slug.as_str(), l0[1].start), (Some(200.0), "gq", 200.0));
        assert_eq!(h.lanes[&("kaggle_cpu".into(), 1)][0].end, Some(200.0));
        assert_eq!(h.comps(), ["titanic", "gq"], "first seen first");
        // Two hours later, ended segments leave the window.
        h.apply(&occ("c", vec![(0, "gq", "k3")]), 200.0 + WINDOW_S + 1.0);
        assert_eq!(h.lanes[&("kaggle_cpu".into(), 0)].len(), 1);
        assert!(h.lanes[&("kaggle_cpu".into(), 1)].is_empty());
    }
}
