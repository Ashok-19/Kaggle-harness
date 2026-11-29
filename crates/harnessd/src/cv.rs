//! Time-series and grouped CV (docs/mechanics.md §3).
//!
//! - The scheme (`Comp.cv`): random, stratified, group, stratified_group, time or group_time, with
//!   its columns, gap, horizon, purge and embargo. The split job (`kit/split_job.py`) builds the
//!   holdout and folds from it and records the measured values plus a time or group key per row.
//! - Choosing it: the probe's adversarial validation (a GBDT separating train from test) and its
//!   time/group flags go through `choose_scheme` (the table in the doc). It is confirmed at kickoff.
//! - Later changes only through `propose_change` (the auditor on a transfer break, or the
//!   strategist): a `cv_change` gate that never auto-applies. Approval starts a new split epoch
//!   once the lanes have drained; acceptance, champion, bank and blends stay within one epoch, and
//!   the champion plus the top 5 banked runs are rerun on CPU under the new split.
//! - The lint refuses KFold / ShuffleSplit / a shuffled `train_test_split` under a time or group
//!   scheme (`lint_cv`), and hard-coded CUDA devices always (`lint_device`).

use crate::model::*;
use crate::ops;
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scheme {
    Random,
    #[default]
    Stratified,
    Group,
    StratifiedGroup,
    Time,
    GroupTime,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Scheme::Random => "random",
            Scheme::Stratified => "stratified",
            Scheme::Group => "group",
            Scheme::StratifiedGroup => "stratified_group",
            Scheme::Time => "time",
            Scheme::GroupTime => "group_time",
        }
    }
    pub fn parse(s: &str) -> Option<Scheme> {
        Some(match s.trim() {
            "random" => Scheme::Random,
            "stratified" => Scheme::Stratified,
            "group" => Scheme::Group,
            "stratified_group" => Scheme::StratifiedGroup,
            "time" => Scheme::Time,
            "group_time" => Scheme::GroupTime,
            _ => return None,
        })
    }
    pub fn is_time(self) -> bool {
        matches!(self, Scheme::Time | Scheme::GroupTime)
    }
    pub fn is_group(self) -> bool {
        matches!(self, Scheme::Group | Scheme::StratifiedGroup | Scheme::GroupTime)
    }
    /// Rows aren't independent: block bootstrap, `hk.cv_splits`, the CV lint.
    pub fn structured(self) -> bool {
        self.is_time() || self.is_group()
    }
}

/// The CV contract (`Comp.cv`). Measured values (gap, test span, unseen-group share) are filled
/// by the split job when left empty.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CvSpec {
    pub scheme: Scheme,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_col: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_col: Option<String>,
    /// Train→test gap in time units (seconds for datetimes); None = measured by the split job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<f64>,
    /// Label horizon (how far ahead a label looks), same units. Default 0.
    #[serde(default)]
    pub horizon: f64,
    /// Purge and embargo; None = max(gap, horizon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purge: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embargo: Option<f64>,
    /// Group schemes: held-out group share; None = the unseen-group share of test (clamped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holdout_share: Option<f64>,
    /// Random schemes only, offered when adversarial AUC ≥ 0.7 with no structure: hold out the
    /// train rows that look most like test.
    #[serde(default)]
    pub adversarial: bool,
    /// Gateway competitions: the gateway's batch size (the holdout is predicted in time order in
    /// batches of this size).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_rows: Option<u64>,
    /// Why this scheme (probe evidence / the user's answer / the approved change).
    #[serde(default)]
    pub why: String,
}

impl CvSpec {
    pub fn simple(scheme: Scheme) -> CvSpec {
        CvSpec { scheme, ..Default::default() }
    }

    /// The config the split job reads (`HK_CONFIG.cv`).
    pub fn job_config(&self) -> Value {
        json!({
            "scheme": self.scheme.as_str(), "time_col": self.time_col, "group_col": self.group_col,
            "gap": self.gap, "horizon": self.horizon, "purge": self.purge, "embargo": self.embargo,
            "holdout_share": self.holdout_share, "adversarial": self.adversarial, "batch_rows": self.batch_rows,
        })
    }

    pub fn check(&self) -> Result<()> {
        if self.scheme.is_time() && self.time_col.as_deref().unwrap_or("").is_empty() {
            bail!("a {} scheme needs a time column", self.scheme.as_str());
        }
        if self.scheme.is_group() && self.group_col.as_deref().unwrap_or("").is_empty() {
            bail!("a {} scheme needs a group column", self.scheme.as_str());
        }
        if self.adversarial && self.scheme.structured() {
            bail!("the adversarial holdout is only for random/stratified schemes");
        }
        Ok(())
    }
}

/// The scheme in force: `Comp.cv`, else stratified for classification and random otherwise.
pub fn spec_of(comp: &Comp) -> CvSpec {
    comp.cv.clone().unwrap_or_else(|| CvSpec::simple(if matches!(comp.task, Task::Binary | Task::Multiclass) { Scheme::Stratified } else { Scheme::Random }))
}

// ---------------------------------------------------------------- choosing the scheme

/// The probe's adversarial validation (train vs test), see `onboard::PROBE_PY`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Adversarial {
    pub auc: f64,
    /// Most distinguishing features first: (column, importance share).
    #[serde(default)]
    pub top: Vec<(String, f64)>,
    #[serde(default)]
    pub n_train: u64,
    #[serde(default)]
    pub n_test: u64,
    /// Mimic: AUC of the classifier separating each candidate holdout from test (lower = more
    /// test-like). Keys: "random", "time:<col>", "group:<col>", "adversarial".
    #[serde(default)]
    pub mimic: std::collections::BTreeMap<String, f64>,
}

/// Probe flags (onboard `cv_flags`, parsed): time columns where test follows train, group columns
/// with test values unseen in train (with that unseen share).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Flags {
    pub time: Vec<String>,
    pub group: Vec<(String, f64)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub spec: CvSpec,
    /// Offered as an option only (never the default): the adversarial holdout.
    pub offered: Option<CvSpec>,
    /// Ask the user to confirm from the data page (tiny visible test).
    pub ask: bool,
    pub why: String,
}

pub const AUC_CLEAN: f64 = 0.6;
pub const AUC_SHIFTED: f64 = 0.7;
/// Below this many visible test rows, test-derived statistics are ignored.
pub const SMALL_TEST: u64 = 1000;

/// The choice table (docs/mechanics.md §3 "Choosing the scheme"). Pure.
///
/// | Signal | Scheme |
/// | AUC < 0.6 and no time or group flags | stratified (random for regression) |
/// | time or group flags, or a time/group column is the top distinguishing feature | that scheme |
/// | AUC ≥ 0.7 with no structure | stratified, with the most-test-like holdout offered only |
pub fn choose_scheme(adv: Option<&Adversarial>, flags: &Flags, classification: bool, time_cols: &[String], group_cols: &[String]) -> Choice {
    let base = if classification { Scheme::Stratified } else { Scheme::Random };
    let small = adv.map(|a| a.n_test > 0 && a.n_test < SMALL_TEST).unwrap_or(false);
    // A tiny visible test (code competitions): its statistics say little; confirm from the data page.
    let adv = if small { None } else { adv };
    let top = adv.and_then(|a| a.top.first().map(|t| t.0.clone()));
    let top_time = top.as_ref().filter(|t| time_cols.contains(t)).cloned();
    let top_group = top.as_ref().filter(|t| group_cols.contains(t)).cloned();
    let time = flags.time.first().cloned().or(top_time);
    let group = flags.group.first().map(|g| g.0.clone()).or(top_group);
    let share = flags.group.first().map(|g| g.1);
    let auc = adv.map(|a| a.auc);
    let auc_s = auc.map(|a| format!("adversarial AUC {a:.3}")).unwrap_or_else(|| "no adversarial validation".into());
    let mut c = match (time, group) {
        (Some(t), Some(g)) => Choice {
            spec: CvSpec { scheme: Scheme::GroupTime, time_col: Some(t.clone()), group_col: Some(g.clone()), holdout_share: share, ..Default::default() },
            offered: None,
            ask: false,
            why: format!("time order on `{t}` and unseen groups on `{g}` ({auc_s}): group_time"),
        },
        (Some(t), None) => Choice {
            spec: CvSpec { scheme: Scheme::Time, time_col: Some(t.clone()), ..Default::default() },
            offered: None,
            ask: false,
            why: format!("test follows train in time on `{t}` ({auc_s}): time"),
        },
        (None, Some(g)) => Choice {
            spec: CvSpec { scheme: if classification { Scheme::StratifiedGroup } else { Scheme::Group }, group_col: Some(g.clone()), holdout_share: share, ..Default::default() },
            offered: None,
            ask: false,
            why: format!("test has groups on `{g}` unseen in train ({auc_s}): whole groups held out"),
        },
        (None, None) => match auc {
            Some(a) if a >= AUC_SHIFTED => Choice {
                spec: CvSpec::simple(base),
                offered: Some(CvSpec { scheme: base, adversarial: true, ..Default::default() }),
                ask: false,
                why: format!("{auc_s} ≥ {AUC_SHIFTED} with no time or group structure: {} by default; a holdout of the most test-like train rows is offered", base.as_str()),
            },
            Some(a) if a < AUC_CLEAN => Choice { spec: CvSpec::simple(base), offered: None, ask: false, why: format!("{auc_s} < {AUC_CLEAN} and no time or group flags: {}", base.as_str()) },
            Some(_) => Choice { spec: CvSpec::simple(base), offered: None, ask: false, why: format!("{auc_s} (mild shift) and no time or group flags: {}", base.as_str()) },
            None => Choice { spec: CvSpec::simple(base), offered: None, ask: false, why: format!("no time or group flags ({auc_s}): {}", base.as_str()) },
        },
    };
    if small {
        c.ask = true;
        c.why = format!("the visible test has fewer than {SMALL_TEST} rows, so its statistics are ignored; confirm the scheme from the data page ({})", c.why);
    }
    c.spec.why = c.why.clone();
    c
}

/// Parse onboard's `cv_flags` strings ("time: … on `col` …", "group: `col` … N% of test values are unseen").
pub fn parse_flags(flags: &[String]) -> Flags {
    let col = |s: &str| s.split('`').nth(1).map(String::from);
    let mut f = Flags::default();
    for s in flags {
        if s.starts_with("time:") {
            if let Some(c) = col(s) {
                f.time.push(c);
            }
        } else if s.starts_with("group:") {
            if let Some(c) = col(s) {
                let share = s.split('%').next().and_then(|x| x.rsplit(' ').next()).and_then(|n| n.parse::<f64>().ok()).map(|p| p / 100.0).unwrap_or(0.2);
                f.group.push((c, share));
            }
        }
    }
    f
}

/// One line for the kickoff screen: the mimic score of the chosen holdout vs a random one.
pub fn mimic_line(adv: &Adversarial, spec: &CvSpec) -> Option<String> {
    let key = match spec.scheme {
        Scheme::Time | Scheme::GroupTime => format!("time:{}", spec.time_col.clone().unwrap_or_default()),
        Scheme::Group | Scheme::StratifiedGroup => format!("group:{}", spec.group_col.clone().unwrap_or_default()),
        _ if spec.adversarial => "adversarial".into(),
        _ => "random".into(),
    };
    let r = adv.mimic.get("random").copied();
    let m = adv.mimic.get(&key).copied();
    match (m, r) {
        (Some(m), Some(r)) if key != "random" => Some(format!("mimic: the {key} holdout separates from test at AUC {m:.3} vs {r:.3} for a random holdout (lower = more test-like)")),
        (_, Some(r)) => Some(format!("mimic: a random holdout separates from test at AUC {r:.3} (0.5 = indistinguishable)")),
        _ => None,
    }
}

// ---------------------------------------------------------------- lint

fn code_lines(src: &str) -> impl Iterator<Item = (usize, &str)> {
    src.lines().enumerate().map(|(i, l)| (i + 1, l.split('#').next().unwrap_or(""))).filter(|(_, l)| !l.trim().is_empty())
}

/// Under a time or group scheme: no KFold, ShuffleSplit or shuffled train_test_split (use
/// `hk.cv_splits(df)`). Pure; line-based on code with comments stripped.
pub fn lint_cv(src: &str, scheme: Scheme) -> Vec<String> {
    if !scheme.structured() {
        return vec![];
    }
    let re = regex::Regex::new(r"\b(KFold|StratifiedKFold|RepeatedKFold|RepeatedStratifiedKFold|ShuffleSplit|StratifiedShuffleSplit)\s*\(").unwrap();
    let tts = regex::Regex::new(r"\btrain_test_split\s*\(").unwrap();
    let mut out = vec![];
    for (n, l) in code_lines(src) {
        if let Some(m) = re.captures(l) {
            out.push(format!("line {n}: {} ignores the {} CV scheme; use `hk.cv_splits(df)` for train/validation index pairs", &m[1], scheme.as_str()));
        }
        if tts.is_match(l) && !l.replace(' ', "").contains("shuffle=False") {
            out.push(format!("line {n}: a shuffled train_test_split ignores the {} CV scheme; use `hk.cv_splits(df)`", scheme.as_str()));
        }
    }
    out
}

/// Hard-coded CUDA devices: kernels may run on CPU, so devices come from `hk.DEVICE`. Pure.
pub fn lint_device(src: &str) -> Vec<String> {
    let re = regex::Regex::new(r#"\.cuda\s*\(|device\s*=\s*["']cuda(:\d+)?["']|torch\.device\s*\(\s*["']cuda(:\d+)?["']|\.to\s*\(\s*["']cuda(:\d+)?["']"#).unwrap();
    code_lines(src)
        .filter(|(_, l)| re.is_match(l))
        .map(|(n, _)| format!("line {n}: hard-coded CUDA device; use `hk.DEVICE` (and `hk.N_GPU`, `hk.amp()`) so the code runs on CPU and GPU kernels"))
        .collect()
}

// ---------------------------------------------------------------- split epochs

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Epoch {
    pub epoch: u32,
    /// sha256 of split.json in force.
    #[serde(default)]
    pub split_sha: Option<String>,
    #[serde(default)]
    pub scheme: Option<CvSpec>,
    pub started: Option<chrono::DateTime<chrono::Utc>>,
    /// An approved change waits for the lanes to drain.
    #[serde(default)]
    pub pending: Option<CvSpec>,
    #[serde(default)]
    pub pending_gate: Option<String>,
}

pub fn epoch_path(ws: &Ws) -> PathBuf {
    ws.split_dir().join("epoch.json")
}

pub fn load_epoch(ws: &Ws) -> Result<Epoch> {
    let p = epoch_path(ws);
    if p.exists() {
        return store::load_json(&p);
    }
    Ok(Epoch::default())
}

pub fn save_epoch(ws: &Ws, e: &Epoch) -> Result<()> {
    crate::paths::ensure_dir(&ws.split_dir())?;
    store::save_json(&epoch_path(ws), e)
}

/// `split_epochs.jsonl`: the split hash and epoch each experiment ran under (the ledger row's
/// split hash; a sidecar so the ledger schema stays unchanged).
pub fn exp_epochs_path(ws: &Ws) -> PathBuf {
    ws.root.join("split_epochs.jsonl")
}

pub fn record_exp(ws: &Ws, exp: &str) -> Result<()> {
    let e = load_epoch(ws)?;
    let sha = crate::context::load_state(ws).ok().and_then(|s| s.split_sha);
    store::append_jsonl(&exp_epochs_path(ws), &json!({"exp": exp, "epoch": e.epoch, "split_sha": sha, "ts": now()}))
}

/// Epoch of every experiment that recorded one (older rows: epoch 0).
pub fn exp_epochs(ws: &Ws) -> Result<std::collections::HashMap<String, u32>> {
    let rows: Vec<Value> = store::read_jsonl(&exp_epochs_path(ws))?;
    Ok(rows.into_iter().filter_map(|v| Some((v["exp"].as_str()?.to_string(), v["epoch"].as_u64().unwrap_or(0) as u32))).collect())
}

/// Is `exp` in the current split epoch?
pub fn in_current_epoch(ws: &Ws, exp: &str) -> bool {
    let cur = load_epoch(ws).map(|e| e.epoch).unwrap_or(0);
    let m = exp_epochs(ws).unwrap_or_default();
    m.get(exp).copied().unwrap_or(0) == cur
}

/// Open a `cv_change` gate (auditor on a transfer break, or the strategist). It never
/// auto-applies: there is no due date.
pub fn propose_change(ws: &Ws, spec: CvSpec, why: &str, by: &str) -> Result<String> {
    spec.check()?;
    if !matches!(by, "auditor" | "strategist" | "user") {
        bail!("CV changes come from the auditor or the strategist (got {by})");
    }
    for g in ops::gates(ws)?.values() {
        if g.kind == "cv_change" && g.status == GateStatus::Open {
            bail!("a CV change is already waiting for the user ({})", g.id);
        }
    }
    let comp = ops::load_comp(ws)?;
    let cur = spec_of(&comp);
    if cur == spec {
        bail!("that is the current scheme");
    }
    let id = ops::open_gate(
        ws,
        "cv_change",
        &format!("CV change {} → {} ({by}): {}", cur.scheme.as_str(), spec.scheme.as_str(), crate::kickoff::clip(why, 100)),
        json!({"from": cur, "to": spec, "why": why, "by": by, "never_auto_applies": true}),
    )?;
    ops::event(ws, "cv_change_proposed", json!({"gate": id, "by": by, "to": spec.scheme.as_str()}))?;
    Ok(id)
}

/// The user approved a `cv_change` gate: the change waits for the lanes to drain
/// (`maybe_start_epoch`), so no in-flight experiment straddles two splits.
pub fn approve_change(ws: &Ws, g: &Gate) -> Result<()> {
    let spec: CvSpec = serde_json::from_value(g.data["to"].clone()).context("cv_change gate without a scheme")?;
    spec.check()?;
    let mut e = load_epoch(ws)?;
    e.pending = Some(spec);
    e.pending_gate = Some(g.id.clone());
    save_epoch(ws, &e)?;
    ops::decide(ws, g, GateStatus::Approved, g.data.clone())?;
    ops::event(ws, "cv_change_approved", json!({"gate": g.id, "drain_first": true}))?;
    Ok(())
}

/// Dispatch stops while a new epoch waits for the lanes to drain.
pub fn draining(ws: &Ws) -> bool {
    load_epoch(ws).map(|e| e.pending.is_some()).unwrap_or(false)
}

/// Start the new epoch once nothing is in flight: install the scheme, archive the old split
/// (the next tick re-splits), clear the champion and queue CPU reruns of the old champion and the
/// top 5 banked runs. Returns the rerun ideas queued (None while still draining).
pub fn maybe_start_epoch(ws: &Ws, in_flight: usize) -> Result<Option<Vec<String>>> {
    let mut e = load_epoch(ws)?;
    let Some(spec) = e.pending.clone() else { return Ok(None) };
    if in_flight > 0 {
        return Ok(None);
    }
    let mut comp = ops::load_comp(ws)?;
    comp.cv = Some(spec.clone());
    store::save_json(&ws.comp_json(), &comp)?;
    let sd = ws.split_dir();
    let arch = sd.join(format!("epoch-{}", e.epoch));
    crate::paths::ensure_dir(&arch)?;
    for f in ["split.json", "holdout_labels.csv", "holdout_blocks.csv", "profile.json"] {
        if sd.join(f).exists() {
            std::fs::rename(sd.join(f), arch.join(f))?;
        }
    }
    let mut st = crate::context::load_state(ws)?;
    let old_champ = st.champion.take().map(|c| c.exp);
    st.prev_champion = None;
    st.split_sha = None;
    store::save_json(&ws.state_json(), &st)?;
    // Champion and top 5 banked of the old epoch, rerun unchanged on CPU under the new split.
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let mut banked: Vec<(String, f64)> = crate::bank::latest(ws)?.into_values().filter(|b| b.status == BankStatus::Kept).map(|b| (b.exp, b.holdout)).collect();
    banked.sort_by(|a, b| comp.direction.gain(b.1, a.1).partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut reruns: Vec<String> = old_champ.into_iter().collect();
    for (x, _) in banked {
        if reruns.len() >= 6 {
            break;
        }
        if !reruns.contains(&x) && rows.iter().any(|r| r.exp == x && r.status == ExpStatus::Scored) {
            reruns.push(x);
        }
    }
    let mut queued = vec![];
    for x in &reruns {
        let d = IdeaDraft {
            text: format!("rerun of {x} under split epoch {} (CV change)", e.epoch + 1),
            mechanism: "the CV scheme changed: scores of the old epoch are not comparable".into(),
            test: "holdout under the new split".into(),
            parent: Some(x.clone()),
            priority: Some(1),
            refs: vec![format!("rerun:{x}"), "cpu".into()],
            ..Default::default()
        };
        if let Ok(Ok(i)) = crate::ideas::add(ws, d, IdeaSource::Harness) {
            queued.push(i.id);
        }
    }
    e.epoch += 1;
    e.scheme = Some(spec);
    e.started = Some(now());
    e.pending = None;
    e.split_sha = None;
    save_epoch(ws, &e)?;
    ops::event(ws, "split_epoch", json!({"epoch": e.epoch, "reruns": reruns, "ideas": queued}))?;
    Ok(Some(queued))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adv(auc: f64, top: &str, n_test: u64) -> Adversarial {
        Adversarial { auc, top: vec![(top.into(), 0.5), ("x".into(), 0.1)], n_train: 10_000, n_test, mimic: Default::default() }
    }

    #[test]
    fn choice_table() {
        let none = Flags::default();
        let tc = vec!["date".to_string()];
        let gc = vec!["user_id".to_string()];
        // AUC < 0.6, no flags: stratified (random for regression).
        let c = choose_scheme(Some(&adv(0.52, "x", 5000)), &none, true, &tc, &gc);
        assert_eq!((c.spec.scheme, c.offered.is_none(), c.ask), (Scheme::Stratified, true, false));
        assert_eq!(choose_scheme(Some(&adv(0.52, "x", 5000)), &none, false, &tc, &gc).spec.scheme, Scheme::Random);
        // Time flag → time.
        let tf = Flags { time: vec!["date".into()], group: vec![] };
        let c = choose_scheme(Some(&adv(0.55, "x", 5000)), &tf, true, &tc, &gc);
        assert_eq!((c.spec.scheme, c.spec.time_col.as_deref()), (Scheme::Time, Some("date")));
        // No flag, but a time column is the top distinguishing feature → time.
        let c = choose_scheme(Some(&adv(0.8, "date", 5000)), &none, true, &tc, &gc);
        assert_eq!(c.spec.scheme, Scheme::Time);
        // Group column top feature → (stratified) group.
        let c = choose_scheme(Some(&adv(0.75, "user_id", 5000)), &none, true, &tc, &gc);
        assert_eq!((c.spec.scheme, c.spec.group_col.as_deref()), (Scheme::StratifiedGroup, Some("user_id")));
        assert_eq!(choose_scheme(Some(&adv(0.75, "user_id", 5000)), &none, false, &tc, &gc).spec.scheme, Scheme::Group);
        // Group flag with its unseen share.
        let gf = Flags { time: vec![], group: vec![("user_id".into(), 0.35)] };
        let c = choose_scheme(Some(&adv(0.5, "x", 5000)), &gf, false, &tc, &gc);
        assert_eq!((c.spec.scheme, c.spec.holdout_share), (Scheme::Group, Some(0.35)));
        // Both → group_time.
        let both = Flags { time: vec!["date".into()], group: vec![("store".into(), 0.1)] };
        assert_eq!(choose_scheme(Some(&adv(0.5, "x", 5000)), &both, false, &tc, &gc).spec.scheme, Scheme::GroupTime);
        // AUC ≥ 0.7 and no structure: stratified, the adversarial holdout only offered.
        let c = choose_scheme(Some(&adv(0.82, "x", 5000)), &none, true, &tc, &gc);
        assert_eq!(c.spec.scheme, Scheme::Stratified);
        assert!(!c.spec.adversarial && c.offered.as_ref().unwrap().adversarial, "offered as an option only");
        // Mild shift: stratified, nothing offered.
        let c = choose_scheme(Some(&adv(0.65, "x", 5000)), &none, true, &tc, &gc);
        assert!(c.offered.is_none() && c.why.contains("mild"));
        // A visible test under 1000 rows: test-derived stats ignored, the user confirms.
        let c = choose_scheme(Some(&adv(0.9, "date", 400)), &none, true, &tc, &gc);
        assert_eq!(c.spec.scheme, Scheme::Stratified, "the top-feature signal came from the tiny test");
        assert!(c.ask && c.why.contains("fewer than 1000"));
        // ... but probe flags from train still count.
        let c = choose_scheme(Some(&adv(0.9, "date", 400)), &tf, true, &tc, &gc);
        assert!(c.spec.scheme == Scheme::Time && c.ask);
    }

    #[test]
    fn flags_parse() {
        let f = parse_flags(&[
            "time: test starts after train ends on `date` (train max 2020, test min 2021)".into(),
            "group: `user_id` repeats (5 rows per value) and 40% of test values are unseen in train".into(),
        ]);
        assert_eq!(f.time, vec!["date".to_string()]);
        assert_eq!(f.group, vec![("user_id".to_string(), 0.4)]);
    }

    #[test]
    fn cv_and_device_lint() {
        let src = "import hk\nfrom sklearn.model_selection import KFold, train_test_split\n# KFold(5) in a comment is fine\ndef fit(train, u):\n    kf = KFold(5, shuffle=True)\n    a, b = train_test_split(train, test_size=0.2)\n    c, d = train_test_split(train, shuffle=False)\n    return 1\n";
        assert!(lint_cv(src, Scheme::Stratified).is_empty(), "random/stratified schemes may use KFold");
        let p = lint_cv(src, Scheme::Time);
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].starts_with("line 5") && p[0].contains("hk.cv_splits"));
        assert!(p[1].starts_with("line 6"));
        assert_eq!(lint_cv("x = GroupKFold(5)\n", Scheme::Group).len(), 0, "GroupKFold is fine");
        let d = "import torch\nm = m.cuda()\nx = x.to('cuda')\ny = torch.device(\"cuda:0\")\nz = Model(device=\"cuda\")\nok = x.to(hk.DEVICE)\n# m.cuda()\n";
        let p = lint_device(d);
        assert_eq!(p.len(), 4, "{p:?}");
        assert!(p.iter().all(|x| x.contains("hk.DEVICE")));
    }

    #[test]
    fn spec_checks_and_defaults() {
        assert!(CvSpec::simple(Scheme::Time).check().is_err());
        assert!(CvSpec { scheme: Scheme::Time, time_col: Some("d".into()), ..Default::default() }.check().is_ok());
        assert!(CvSpec { scheme: Scheme::Group, time_col: Some("d".into()), ..Default::default() }.check().is_err());
        assert!(CvSpec { scheme: Scheme::Time, time_col: Some("d".into()), adversarial: true, ..Default::default() }.check().is_err());
        let c = Comp { task: Task::Regression, ..Default::default() };
        assert_eq!(spec_of(&c).scheme, Scheme::Random);
        assert_eq!(spec_of(&Comp::default()).scheme, Scheme::Stratified);
        let a = Adversarial { mimic: [("random".to_string(), 0.71), ("time:date".to_string(), 0.55)].into_iter().collect(), ..Default::default() };
        let l = mimic_line(&a, &CvSpec { scheme: Scheme::Time, time_col: Some("date".into()), ..Default::default() }).unwrap();
        assert!(l.contains("0.550") && l.contains("0.710"), "{l}");
    }

    #[test]
    fn epochs_gate_drain_and_reruns() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "cv".into(), root: d.path().to_path_buf() };
        for dd in [ws.split_dir(), ws.work_dir(), ws.jobs_dir()] {
            std::fs::create_dir_all(dd).unwrap();
        }
        let comp = Comp { slug: "cv".into(), competition: "c".into(), metric: "auc".into(), id_col: "id".into(), target_cols: vec!["y".into()], approved: true, ..Default::default() };
        store::save_json(&ws.comp_json(), &comp).unwrap();
        store::save_json(&ws.state_json(), &State { champion: Some(Champion { exp: "e0002".into(), holdout: 0.8, lb: None }), split_sha: Some("s0".into()), ..Default::default() }).unwrap();
        std::fs::write(ws.split_dir().join("split.json"), "{}").unwrap();
        for (e, h) in [("e0001", 0.7), ("e0002", 0.8)] {
            store::append_jsonl(&ws.ledger(), &json!({"exp": e, "ts": now(), "idea": "i", "parent": null, "status": "scored", "holdout": h, "pred_hash": null, "runtime_s": null, "kernel_ref": null, "failure": null, "notes": "", "usage": Usage::default(), "debug_rounds": 0, "spot_check": null, "banked": true, "champion": false, "kit_sha": null})).unwrap();
            store::append_jsonl(&crate::bank::bank_path(&ws), &BankRec { ts: now(), exp: e.into(), holdout: h, holdout_preds: String::new(), test_preds: String::new(), holdout_bytes: 0, test_bytes: 0, holdout_sha: String::new(), test_sha: String::new(), status: BankStatus::Kept, note: None }).unwrap();
            record_exp(&ws, e).unwrap();
        }
        assert!(propose_change(&ws, CvSpec::simple(Scheme::Time), "x", "auditor").is_err(), "a time scheme needs a column");
        assert!(propose_change(&ws, CvSpec { scheme: Scheme::Time, time_col: Some("d".into()), ..Default::default() }, "x", "worker").is_err());
        let to = CvSpec { scheme: Scheme::Time, time_col: Some("d".into()), ..Default::default() };
        let id = propose_change(&ws, to.clone(), "transfer break: CV up, LB down twice", "auditor").unwrap();
        assert!(propose_change(&ws, to.clone(), "again", "strategist").is_err(), "one open change at a time");
        let g = ops::gates(&ws).unwrap()[&id].clone();
        assert!(g.data.get("due").is_none(), "never auto-applies");
        approve_change(&ws, &g).unwrap();
        assert!(draining(&ws));
        assert!(maybe_start_epoch(&ws, 1).unwrap().is_none(), "lanes drain first");
        assert!(ws.split_dir().join("split.json").exists());
        let q = maybe_start_epoch(&ws, 0).unwrap().unwrap();
        assert_eq!(q.len(), 2, "champion + banked reruns");
        assert!(!draining(&ws));
        assert_eq!(load_epoch(&ws).unwrap().epoch, 1);
        assert!(!ws.split_dir().join("split.json").exists() && ws.split_dir().join("epoch-0/split.json").exists());
        assert_eq!(ops::load_comp(&ws).unwrap().cv.unwrap().scheme, Scheme::Time);
        assert!(crate::context::load_state(&ws).unwrap().champion.is_none(), "champions stay within one epoch");
        let ideas = crate::ideas::list(&ws).unwrap();
        assert!(ideas[0].draft.text.starts_with("rerun of e0002"), "the champion first: {:?}", ideas[0].draft.text);
        assert!(ideas.iter().all(|i| i.draft.refs.iter().any(|r| r == "cpu")));
        assert!(!in_current_epoch(&ws, "e0001"));
        record_exp(&ws, "e0003").unwrap();
        assert!(in_current_epoch(&ws, "e0003"));
    }
}
