//! The trajectory tree's layout (docs/app-visual.md (a), M6): an append-stable indented
//! dendrogram. One row per experiment in time order (never re-sorted), indented by its depth in
//! its family's parent chain, so a new experiment only adds a row at the bottom and nothing
//! already on screen moves. The goal is the first row and "what we wanted" the last; the dotted
//! line between them is the trunk every family branches off.
//!
//! Families collapse to one row automatically above [`AUTO_COLLAPSE`] experiment rows (oldest
//! inactive families first; never the champion's or one with a run in flight), and the user can
//! expand or collapse any family. Pure and tested; `ui::tree_view` only draws it.

use hk_proto::{ExpTree, TreeNode};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const AUTO_COLLAPSE: usize = 60;
/// Deeper chains are drawn at this depth (they stay readable; the parent is in the tooltip).
pub const MAX_DEPTH: u32 = 12;

#[derive(Clone, Debug, PartialEq)]
pub enum RowKind {
    Goal,
    /// An experiment: its index in `ExpTree::nodes`.
    Exp(usize),
    /// A collapsed family: its key, how many experiments, the outcome of each (oldest first).
    Family { key: String, count: usize, outcomes: Vec<String> },
    Wanted,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub kind: RowKind,
    pub depth: u32,
    /// The row of this experiment's parent when it is drawn (same family, expanded).
    pub parent_row: Option<usize>,
    pub family: String,
    /// The first row of its family (the family label is drawn here).
    pub family_first: bool,
    /// On the champion's path (drawn in the promoted colour).
    pub on_path: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub rows: Vec<Row>,
    pub collapsed: BTreeSet<String>,
    pub max_depth: u32,
    /// The row of the first champion-path experiment (where the green path leaves the trunk).
    pub path_root_row: Option<usize>,
}

/// Families collapsed: the user's choices, then automatic ones until at most `limit` experiment
/// rows remain. `user`: family → expanded (true) or collapsed (false).
pub fn collapsed(t: &ExpTree, user: &BTreeMap<String, bool>, limit: usize) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = user.iter().filter(|(_, e)| !**e).map(|(k, _)| k.clone()).collect();
    // Experiments per family, counted once (the loop below subtracts as it collapses).
    let mut per: HashMap<&str, usize> = HashMap::new();
    for n in &t.nodes {
        *per.entry(n.family.as_str()).or_default() += 1;
    }
    let mut shown: usize = per.iter().filter(|(k, _)| !out.contains(**k)).map(|(_, v)| v).sum();
    if shown <= limit {
        return out;
    }
    let path: BTreeSet<&str> = t.champion_path.iter().map(String::as_str).collect();
    // Per family: last activity (node index), promotions, whether it is protected.
    let mut last: HashMap<&str, usize> = HashMap::new();
    let mut protect: BTreeSet<&str> = BTreeSet::new();
    let mut promoted: BTreeSet<&str> = BTreeSet::new();
    for (i, n) in t.nodes.iter().enumerate() {
        last.insert(n.family.as_str(), i);
        if n.outcome == "running" || path.contains(n.exp.as_str()) {
            protect.insert(n.family.as_str());
        }
        if n.outcome == "promoted" {
            promoted.insert(n.family.as_str());
        }
    }
    let mut cands: Vec<&str> = last.keys().copied().filter(|k| !protect.contains(k) && !user.contains_key(*k)).collect();
    // Families without a promotion first, then by oldest last activity; key breaks ties.
    cands.sort_by_key(|k| (promoted.contains(k), last[k], k.to_string()));
    for k in cands {
        if shown <= limit {
            break;
        }
        out.insert(k.to_string());
        shown -= per.get(k).copied().unwrap_or(0);
    }
    out
}

/// The rows (goal, experiments or collapsed families, "what we wanted").
pub fn layout(t: &ExpTree, user: &BTreeMap<String, bool>, limit: usize) -> Layout {
    let collapsed = collapsed(t, user, limit);
    let path: BTreeSet<&str> = t.champion_path.iter().map(String::as_str).collect();
    let mut rows = vec![Row { kind: RowKind::Goal, depth: 0, parent_row: None, family: String::new(), family_first: false, on_path: !path.is_empty() }];
    let fam_of: HashMap<&str, &str> = t.nodes.iter().map(|n| (n.exp.as_str(), n.family.as_str())).collect();
    let mut row_of: HashMap<&str, usize> = HashMap::new();
    let mut depth_of: HashMap<&str, u32> = HashMap::new();
    let mut fam_row: HashMap<&str, usize> = HashMap::new();
    let mut max_depth = 0;
    let mut path_root_row = None;
    for (i, n) in t.nodes.iter().enumerate() {
        let first = !fam_row.contains_key(n.family.as_str());
        if collapsed.contains(&n.family) {
            match fam_row.get(n.family.as_str()) {
                Some(&r) => {
                    if let RowKind::Family { count, outcomes, .. } = &mut rows[r].kind {
                        *count += 1;
                        outcomes.push(n.outcome.clone());
                    }
                    if path.contains(n.exp.as_str()) {
                        rows[r].on_path = true;
                    }
                }
                None => {
                    fam_row.insert(n.family.as_str(), rows.len());
                    rows.push(Row { kind: RowKind::Family { key: n.family.clone(), count: 1, outcomes: vec![n.outcome.clone()] }, depth: 0, parent_row: None, family: n.family.clone(), family_first: true, on_path: path.contains(n.exp.as_str()) });
                }
            }
            continue;
        }
        // The parent counts only within the family (another family's experiment is a root here).
        let parent = n.parent.as_deref().filter(|p| fam_of.get(p) == Some(&n.family.as_str())).and_then(|p| row_of.get(p).copied().map(|r| (p, r)));
        let depth = parent.map(|(p, _)| (depth_of.get(p).copied().unwrap_or(0) + 1).min(MAX_DEPTH)).unwrap_or(0);
        max_depth = max_depth.max(depth);
        let on_path = path.contains(n.exp.as_str());
        if on_path && path_root_row.is_none() {
            path_root_row = Some(rows.len());
        }
        fam_row.entry(n.family.as_str()).or_insert(rows.len());
        row_of.insert(n.exp.as_str(), rows.len());
        depth_of.insert(n.exp.as_str(), depth);
        rows.push(Row { kind: RowKind::Exp(i), depth, parent_row: parent.map(|(_, r)| r), family: n.family.clone(), family_first: first, on_path });
    }
    rows.push(Row { kind: RowKind::Wanted, depth: 0, parent_row: None, family: String::new(), family_first: false, on_path: false });
    Layout { rows, collapsed, max_depth, path_root_row }
}

/// A family key for display: famkey keys are "task: words"; tabular ones have no task.
pub fn family_name(key: &str) -> String {
    key.strip_prefix(": ").unwrap_or(key).to_string()
}

/// An experiment in words (the hover line and the table).
pub fn describe(n: &TreeNode, prec: &str) -> String {
    let mut s = format!("{} · {}", n.exp, crate::ui::overview::status_of(&n.outcome).word());
    if let Some(h) = n.holdout {
        s.push_str(&format!(" · {}", crate::fmt::score(h, prec)));
    }
    if let Some(l) = n.lb {
        s.push_str(&format!(" · LB {}", crate::fmt::score(l, prec)));
    }
    s.push_str(&format!(" · {}", family_name(&n.family)));
    if let Some(p) = &n.parent {
        s.push_str(&format!(" · from {p}"));
    }
    let pivots: Vec<String> = n.waypoints.iter().filter(|w| w.kind != "debug").map(|w| format!("{}: {}", w.kind, w.text)).collect();
    if !pivots.is_empty() {
        s.push_str(&format!(" · pivots: {}", pivots.join("; ")));
    }
    let debug = n.waypoints.iter().filter(|w| w.kind == "debug").count();
    if debug > 0 {
        s.push_str(&format!(" · {debug} debug round{}", if debug == 1 { "" } else { "s" }));
    }
    s
}

/// The summary line (text twin of the whole tree).
pub fn summary(t: &ExpTree, l: &Layout) -> String {
    let promoted = t.nodes.iter().filter(|n| n.outcome == "promoted").count();
    let refuted = t.nodes.iter().filter(|n| n.outcome == "refuted").count();
    let running = t.nodes.iter().filter(|n| n.outcome == "running").count();
    let mut s = format!("{} experiments · {} families", t.nodes.len(), t.families.len());
    if !l.collapsed.is_empty() {
        s.push_str(&format!(" ({} collapsed)", l.collapsed.len()));
    }
    s.push_str(&format!(" · {promoted} promoted · {refuted} refuted"));
    if running > 0 {
        s.push_str(&format!(" · {running} running"));
    }
    if !t.champion_path.is_empty() {
        s.push_str(&format!(" · champion path {}", t.champion_path.join(" → ")));
    }
    s
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use hk_proto::{TreeFamily, Waypoint};

    /// A synthetic tree: `n` experiments over `fams` families, each a chain of parents within its
    /// family, every 7th refuted with a pivot, a champion path in family 0.
    pub fn synthetic(n: usize, fams: usize) -> ExpTree {
        let mut nodes = vec![];
        let mut last_in: Vec<Option<String>> = vec![None; fams];
        for i in 0..n {
            let f = i % fams;
            let exp = format!("e{:04}", i + 1);
            let outcome = if i % 7 == 6 { "refuted" } else if i % 11 == 0 { "promoted" } else { "no_gain" };
            nodes.push(TreeNode {
                exp: exp.clone(),
                ts: format!("2026-11-{:02}T{:02}:{:02}:00Z", 1 + i / 1440, (i / 60) % 24, i % 60),
                family: format!("fam {f}"),
                parent: last_in[f].clone(),
                idea: format!("idea {i}"),
                outcome: outcome.into(),
                holdout: Some(0.8 + i as f64 * 1e-4),
                lb: None,
                waypoints: if outcome == "refuted" { vec![Waypoint { kind: "refuted".into(), text: "no".into() }] } else { vec![] },
            });
            last_in[f] = Some(exp);
        }
        let path: Vec<String> = nodes.iter().filter(|n| n.family == "fam 0").take(3).map(|n| n.exp.clone()).collect();
        ExpTree { slug: "t".into(), goal: "top 10%".into(), target: Some(0.9), direction: "max".into(), champion: path.last().cloned(), champion_path: path, families: (0..fams).map(|f| TreeFamily { key: format!("fam {f}"), ..Default::default() }).collect(), nodes, ..Default::default() }
    }

    #[test]
    fn rows_depths_and_path() {
        let t = synthetic(12, 3);
        let l = layout(&t, &BTreeMap::new(), AUTO_COLLAPSE);
        assert_eq!(l.rows.len(), 14, "goal + 12 + wanted");
        assert_eq!(l.rows[0].kind, RowKind::Goal);
        assert_eq!(l.rows[13].kind, RowKind::Wanted);
        // e0004 (fam 0) follows e0001: depth 1, its parent's row 1.
        assert_eq!((l.rows[4].depth, l.rows[4].parent_row), (1, Some(1)));
        assert!(l.rows[1].family_first && !l.rows[4].family_first);
        assert_eq!(l.path_root_row, Some(1));
        assert!(l.rows[7].on_path && !l.rows[2].on_path);
    }

    /// Appending an experiment never moves a row already drawn.
    #[test]
    fn append_is_stable() {
        let mut t = synthetic(40, 4);
        let before = layout(&t, &BTreeMap::new(), AUTO_COLLAPSE);
        let mut more = synthetic(41, 4);
        more.champion_path = t.champion_path.clone();
        more.champion = t.champion.clone();
        let after = layout(&more, &BTreeMap::new(), AUTO_COLLAPSE);
        let exp_rows = |l: &Layout| l.rows.iter().filter(|r| matches!(r.kind, RowKind::Exp(_))).cloned().collect::<Vec<_>>();
        let (b, a) = (exp_rows(&before), exp_rows(&after));
        assert_eq!(&a[..b.len()], &b[..], "every existing row keeps its place, depth and parent");
        assert_eq!(a.len(), b.len() + 1);
        // The same holds with a running experiment added last.
        t.nodes.push(TreeNode { exp: "e9999".into(), family: "fam 1".into(), outcome: "running".into(), ..Default::default() });
        let run = layout(&t, &BTreeMap::new(), AUTO_COLLAPSE);
        assert_eq!(&exp_rows(&run)[..b.len()], &b[..]);
    }

    #[test]
    fn auto_collapse_above_the_limit() {
        let mut t = synthetic(150, 9);
        t.nodes[149].outcome = "running".into();
        let l = layout(&t, &BTreeMap::new(), AUTO_COLLAPSE);
        let exps = l.rows.iter().filter(|r| matches!(r.kind, RowKind::Exp(_))).count();
        assert!(exps <= AUTO_COLLAPSE, "{exps}");
        assert!(!l.collapsed.contains("fam 0"), "the champion's family stays open");
        assert!(!l.collapsed.contains(&t.nodes[149].family), "a family with a run in flight stays open");
        // A collapsed family is one row with every outcome, at its first experiment's place.
        let fam_rows: Vec<&Row> = l.rows.iter().filter(|r| matches!(r.kind, RowKind::Family { .. })).collect();
        assert_eq!(fam_rows.len(), l.collapsed.len());
        if let RowKind::Family { count, outcomes, .. } = &fam_rows[0].kind {
            assert_eq!(*count, outcomes.len());
            assert!(*count >= 16);
        }
        // The user's choice wins: expanding a collapsed family keeps it open.
        let k = l.collapsed.iter().next().unwrap().clone();
        let l2 = layout(&t, &[(k.clone(), true)].into(), AUTO_COLLAPSE);
        assert!(!l2.collapsed.contains(&k));
        // Below the limit nothing collapses unless asked.
        let small = synthetic(30, 3);
        assert!(layout(&small, &BTreeMap::new(), AUTO_COLLAPSE).collapsed.is_empty());
        assert!(layout(&small, &[("fam 2".to_string(), false)].into(), AUTO_COLLAPSE).collapsed.contains("fam 2"));
    }

    /// The bench: 150 experiments (and 5,000) lay out well inside a frame.
    #[test]
    fn layout_bench() {
        for (n, budget_ms) in [(150usize, 5.0f64), (5000, 60.0)] {
            let t = synthetic(n, 9);
            let t0 = std::time::Instant::now();
            let runs = 20;
            for _ in 0..runs {
                std::hint::black_box(layout(&t, &BTreeMap::new(), AUTO_COLLAPSE));
            }
            let ms = t0.elapsed().as_secs_f64() * 1000.0 / runs as f64;
            println!("tree layout: {n} experiments in {ms:.3} ms");
            assert!(ms < budget_ms, "{n} experiments took {ms:.2} ms (budget {budget_ms} ms, debug build)");
        }
    }

    #[test]
    fn words() {
        let t = synthetic(8, 2);
        let l = layout(&t, &BTreeMap::new(), AUTO_COLLAPSE);
        let d = describe(&t.nodes[6], "4");
        assert!(d.starts_with("e0007 · Refuted · 0.8006 · fam 0 · from e0005 · pivots: refuted: no"), "{d}");
        assert!(summary(&t, &l).starts_with("8 experiments · 2 families · 1 promoted · 1 refuted"));
    }
}
