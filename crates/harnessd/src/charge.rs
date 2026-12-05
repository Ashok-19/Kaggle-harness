//! Per-competition token accounting (research item 10).
//!
//! Every Claude run goes through `engine::run_worker`, which calls [`record_run`] once the run
//! ends. The run is charged to the competition that owns its run dir (`<ws>/runs/...`) and to its
//! role (experimenter, strategist, auditor, researcher, digester, kickoff), and appended to
//! `<ws>/tokens.jsonl` (append-only, the source of truth). A small rollup (`<ws>/tokens_rollup.json`,
//! totals by role, model class and experiment) is updated under the same lock (locked
//! read-modify-write: two competitions, or two runs of one competition, never lose an update).
//!
//! **Weighted tokens.** A run's token *mass* is in input-equivalent tokens:
//! `uncached + 2 × cache write (1 h cache) + 0.1 × cache read + 5 × output`. The weighted
//! token count is `mass × weight(model class)`, in Sonnet-equivalent tokens. Weights are learned
//! from the subscription's five-hour utilisation (`rate_limit_event`): for runs that had the
//! process to themselves (no other Claude run started or ran meanwhile, [`Ticket`]) and whose
//! before/after readings are in the same window, the samples `(class, mass, Δutilisation)` go to
//! `<hk_home>/token_weight_samples.jsonl`. Per class the rate is Σ Δ / Σ mass over the last
//! [`LEARN_WINDOW`] samples (a ratio of sums, so the 1%-step rounding of utilisation averages
//! out); weight = rate / Sonnet's rate. A class needs [`LEARN_MIN_RUNS`] samples and
//! [`LEARN_MIN_DELTA`] summed utilisation, and Sonnet must be learned, else the default table
//! ([`DEFAULT_WEIGHTS`]) applies. The user's own Claude use in the same window only inflates
//! deltas; it biases a class only if the user is busier during that class's runs.
//!
//! **Default table** (API list prices relative to the current Sonnet, $2/$10 per MTok):
//! Opus $4/$20 → 2.0, Sonnet → 1.0, Haiku $0.10/$0.50 → 0.05, Fable $8/$40 → 4.0, unknown → 1.0.
//!
//! **Score gain** comes from the ledger: exact-objective competitions sum the positive
//! `log_gain` (ln champion cost / candidate cost) of promoted task rows; holdout competitions
//! take each promotion's gain over the previous champion's holdout score (the first champion is
//! the baseline, gain 0). Gains are in the competition's own units, so per-competition numbers
//! are comparable over time, not across competitions with different metrics.
//!
//! The report ([`report`]) merges the charges with the transcripts already on disk
//! (`tokens::collect`), so runs from before this ledger existed still count (without a
//! utilisation delta).

use crate::model::{ExpStatus, LedgerRow, LedgerTaskRow, RateLimit, Usage};
use crate::paths::Ws;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Model classes and their default weights (Sonnet-equivalent tokens per token).
pub const DEFAULT_WEIGHTS: &[(&str, f64)] = &[("opus", 2.0), ("sonnet", 1.0), ("haiku", 0.05), ("fable", 4.0), ("other", 1.0)];
pub const LEARN_WINDOW: usize = 400;
pub const LEARN_MIN_RUNS: usize = 5;
pub const LEARN_MIN_DELTA: f64 = 0.03;
/// Mass multipliers (input-equivalent tokens).
pub const CACHE_WRITE_X: f64 = 2.0;
pub const CACHE_READ_X: f64 = 0.1;
pub const OUTPUT_X: f64 = 5.0;

pub fn tokens_path(ws_root: &Path) -> PathBuf {
    ws_root.join("tokens.jsonl")
}
pub fn rollup_path(ws_root: &Path) -> PathBuf {
    ws_root.join("tokens_rollup.json")
}
pub fn samples_path(home: &Path) -> PathBuf {
    home.join("token_weight_samples.jsonl")
}

/// One charged Claude run.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Charge {
    pub ts: DateTime<Utc>,
    /// Run dir relative to `runs/`.
    pub run: String,
    /// Canonical role ([`canonical_role`]).
    pub role: String,
    /// The engine's role name (e.g. `interviewer`, `strategist_fresh`).
    #[serde(default)]
    pub raw_role: String,
    #[serde(default)]
    pub exp: Option<String>,
    pub model: String,
    pub class: String,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub cost_usd: f64,
    /// Input-equivalent tokens ([`mass`]).
    pub mass: f64,
    /// Weight used at record time and the weighted tokens it gave.
    pub weight: f64,
    pub weighted: f64,
    /// Five-hour utilisation delta over the run (same window, solo runs only).
    #[serde(default)]
    pub five_hour_delta: Option<f64>,
    #[serde(default)]
    pub solo: bool,
    #[serde(default)]
    pub subtype: String,
    /// Which loop ran it: "claude" (Claude Code's) or "own" (agent.rs), for the A/B.
    #[serde(default)]
    pub engine: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Tot {
    pub runs: u32,
    pub cost_usd: f64,
    pub weighted: f64,
}

impl Tot {
    fn add(&mut self, cost: f64, weighted: f64) {
        self.runs += 1;
        self.cost_usd += cost;
        self.weighted += weighted;
    }
}

/// `<ws>/tokens_rollup.json`: running totals, updated with every charge.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Rollup {
    pub total: Tot,
    pub by_role: BTreeMap<String, Tot>,
    pub by_class: BTreeMap<String, Tot>,
    pub by_exp: BTreeMap<String, Tot>,
    pub updated: Option<DateTime<Utc>>,
}

impl Rollup {
    pub fn add(&mut self, c: &Charge) {
        self.total.add(c.cost_usd, c.weighted);
        self.by_role.entry(c.role.clone()).or_default().add(c.cost_usd, c.weighted);
        self.by_class.entry(c.class.clone()).or_default().add(c.cost_usd, c.weighted);
        if let Some(e) = &c.exp {
            self.by_exp.entry(e.clone()).or_default().add(c.cost_usd, c.weighted);
        }
        self.updated = Some(c.ts);
    }

    /// One line for status views.
    pub fn line(&self) -> String {
        let roles: Vec<String> = self.by_role.iter().map(|(r, t)| format!("{r} ${:.2}", t.cost_usd)).collect();
        format!("{} Claude runs, ${:.2}, {:.2}M weighted tokens ({})", self.total.runs, self.total.cost_usd, self.total.weighted / 1e6, roles.join(", "))
    }
}

pub fn load_rollup(ws_root: &Path) -> Rollup {
    store::load_json(&rollup_path(ws_root)).unwrap_or_default()
}

/// Model class of a model name or alias.
pub fn class_of(model: &str) -> &'static str {
    let m = model.to_ascii_lowercase();
    for c in ["opus", "sonnet", "haiku", "fable"] {
        if m.contains(c) {
            return c;
        }
    }
    if m.contains("mythos") {
        return "fable";
    }
    "other"
}

/// The accounting role of an engine role name.
pub fn canonical_role(raw: &str) -> &'static str {
    match raw {
        "experimenter" => "experimenter",
        "strategist" | "strategist_fresh" => "strategist",
        "auditor" => "auditor",
        "researcher" => "researcher",
        "digester" => "digester",
        "interviewer" | "extractor" | "classifier" | "kickoff" => "kickoff",
        _ => "other",
    }
}

/// The engine role of a run dir relative to `runs/` (`e0005/r0` → experimenter,
/// `interviewer-20261128-...` → interviewer) and its experiment.
pub fn raw_role_of_run(run: &str) -> (String, Option<String>) {
    let first = run.split('/').next().unwrap_or(run);
    if first.len() == 5 && first.starts_with('e') && first[1..].bytes().all(|b| b.is_ascii_digit()) {
        return ("experimenter".into(), Some(first.to_string()));
    }
    (first.split('-').next().unwrap_or(first).to_string(), None)
}

pub fn mass(u: &Usage) -> f64 {
    u.input_tokens as f64 + CACHE_WRITE_X * u.cache_creation_tokens as f64 + CACHE_READ_X * u.cache_read_tokens as f64 + OUTPUT_X * u.output_tokens as f64
}

/// The workspace root and the run name of a run dir (`<root>/runs/<run>`), if it is one.
pub fn ws_of_run_dir(run_dir: &Path) -> Option<(PathBuf, String)> {
    let mut cur = run_dir;
    while let Some(parent) = cur.parent() {
        if parent.file_name().map(|n| n == "runs").unwrap_or(false) {
            let runs = parent;
            let rel = run_dir.strip_prefix(runs).ok()?.to_string_lossy().to_string();
            return Some((runs.parent()?.to_path_buf(), rel));
        }
        cur = parent;
    }
    None
}

/// Five-hour utilisation used by one run: both readings in the same window, never negative.
pub fn window_delta(before: Option<&RateLimit>, after: Option<&RateLimit>) -> Option<f64> {
    let (b, a) = (before?, after?);
    if b.resets_at.is_none() || b.resets_at != a.resets_at {
        return None;
    }
    let (x, y) = (b.five_hour?, a.five_hour?);
    (y >= x).then_some(y - x)
}

// ------------------------------------------------------------------------------------ solo runs

static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static STARTS: AtomicU64 = AtomicU64::new(0);

/// Held while one Claude run is in flight in this process. A run is *solo* when no other run
/// was in flight at its start and none started before its end; only solo runs teach weights.
pub struct Ticket {
    seq: u64,
    alone_at_start: bool,
}

impl Ticket {
    pub fn begin() -> Ticket {
        let seq = STARTS.fetch_add(1, Ordering::SeqCst) + 1;
        let prev = IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
        Ticket { seq, alone_at_start: prev == 0 }
    }
    pub fn solo(&self) -> bool {
        self.alone_at_start && STARTS.load(Ordering::SeqCst) == self.seq
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------------------- weights

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Sample {
    pub ts: DateTime<Utc>,
    pub class: String,
    pub mass: f64,
    pub delta: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Weights {
    /// class → weight (Sonnet = 1).
    pub w: BTreeMap<String, f64>,
    /// class → "learned (n runs)" or "default".
    pub source: BTreeMap<String, String>,
}

impl Weights {
    pub fn get(&self, class: &str) -> f64 {
        self.w.get(class).copied().unwrap_or_else(|| default_weight(class))
    }
    pub fn defaults() -> Weights {
        let mut w = Weights::default();
        for (c, x) in DEFAULT_WEIGHTS {
            w.w.insert(c.to_string(), *x);
            w.source.insert(c.to_string(), "default".into());
        }
        w
    }
}

pub fn default_weight(class: &str) -> f64 {
    DEFAULT_WEIGHTS.iter().find(|(c, _)| *c == class).map(|x| x.1).unwrap_or(1.0)
}

/// Learn weights from samples (pure). See the module docs.
pub fn learn(samples: &[Sample]) -> Weights {
    let start = samples.len().saturating_sub(LEARN_WINDOW);
    let mut acc: BTreeMap<&str, (usize, f64, f64)> = BTreeMap::new();
    for s in &samples[start..] {
        if s.mass <= 0.0 || !s.delta.is_finite() || s.delta < 0.0 {
            continue;
        }
        let e = acc.entry(s.class.as_str()).or_default();
        e.0 += 1;
        e.1 += s.mass;
        e.2 += s.delta;
    }
    let rate = |c: &str| acc.get(c).filter(|(n, m, d)| *n >= LEARN_MIN_RUNS && *d >= LEARN_MIN_DELTA && *m > 0.0).map(|(n, m, d)| (*n, d / m));
    let mut w = Weights::defaults();
    let Some((_, base)) = rate("sonnet") else { return w };
    for c in acc.keys() {
        if let Some((n, r)) = rate(c) {
            w.w.insert(c.to_string(), (r / base).clamp(0.01, 20.0));
            w.source.insert(c.to_string(), format!("learned ({n} runs)"));
        }
    }
    w
}

pub fn weights_in(home: &Path) -> Weights {
    learn(&store::read_jsonl::<Sample>(&samples_path(home)).unwrap_or_default())
}

// ---------------------------------------------------------------------------------------- record

/// Build the charge of one finished run (pure).
pub fn charge_of(run: &str, raw_role: &str, model: &str, usage: &Usage, subtype: &str, delta: Option<f64>, solo: bool, w: &Weights, ts: DateTime<Utc>) -> Charge {
    let (_, exp) = raw_role_of_run(run);
    let class = class_of(model).to_string();
    let m = mass(usage);
    let weight = w.get(&class);
    Charge {
        ts,
        run: run.into(),
        role: canonical_role(raw_role).into(),
        raw_role: raw_role.into(),
        exp,
        model: model.into(),
        class,
        input: usage.input_tokens,
        cache_read: usage.cache_read_tokens,
        cache_write: usage.cache_creation_tokens,
        output: usage.output_tokens,
        cost_usd: usage.cost_usd,
        mass: m,
        weight,
        weighted: m * weight,
        five_hour_delta: if solo { delta } else { None },
        solo,
        subtype: subtype.into(),
        engine: String::new(),
    }
}

/// Append a charge and fold it into the rollup, under one lock (locked read-modify-write).
pub fn append_in(ws_root: &Path, c: &Charge) -> Result<()> {
    let p = tokens_path(ws_root);
    let l = store::lock_exclusive(&p)?;
    store::append_jsonl_held(&l, &p, c)?;
    let mut r = load_rollup(ws_root);
    r.add(c);
    store::save_json(&rollup_path(ws_root), &r)
}

/// Charge one finished run (`home` holds the weight samples). Errors are the caller's to log.
pub fn record_in(home: &Path, run_dir: &Path, raw_role: &str, model: &str, usage: &Usage, subtype: &str, before: Option<&RateLimit>, after: Option<&RateLimit>, solo: bool) -> Result<Option<Charge>> {
    let Some((root, run)) = ws_of_run_dir(run_dir) else { return Ok(None) };
    if usage.input_tokens + usage.output_tokens + usage.cache_read_tokens + usage.cache_creation_tokens == 0 && usage.cost_usd == 0.0 {
        return Ok(None);
    }
    let delta = window_delta(before, after);
    let mut c = charge_of(&run, raw_role, model, usage, subtype, delta, solo, &weights_in(home), Utc::now());
    c.engine = crate::agent::engine_in(home, raw_role).to_string();
    append_in(&root, &c)?;
    if let (true, Some(d)) = (c.solo, c.five_hour_delta) {
        let sp = samples_path(home);
        let l = store::lock_exclusive(&sp)?;
        store::append_jsonl_held(&l, &sp, &Sample { ts: c.ts, class: c.class.clone(), mass: c.mass, delta: d })?;
    }
    Ok(Some(c))
}

/// The engine's hook: charge `spec`'s run, logging (never failing) on error.
pub fn record_run(spec: &crate::engine::WorkerSpec, o: &crate::engine::WorkerOutcome, before: Option<&RateLimit>, solo: bool) {
    if let Err(e) = record_in(&crate::paths::hk_home(), &spec.run_dir, &spec.role, &spec.model, &o.usage, &o.subtype, before, o.rate_limit.as_ref(), solo) {
        eprintln!("token charge not recorded: {e:#}");
    }
}

// ---------------------------------------------------------------------------------------- report

/// Score gain per experiment (pure). Exact objective: Σ positive `log_gain` of promoted task
/// rows. Holdout: each promotion's gain over the previous champion (first champion: 0).
pub fn exp_gains(rows: &[LedgerRow], task_rows: &[LedgerTaskRow], dir: crate::model::Direction, exact: bool) -> BTreeMap<String, f64> {
    let mut g: BTreeMap<String, f64> = BTreeMap::new();
    if exact {
        for t in task_rows.iter().filter(|t| t.promoted) {
            if let Some(x) = t.log_gain.filter(|x| *x > 0.0) {
                *g.entry(t.exp.clone()).or_default() += x;
            }
        }
        return g;
    }
    let mut sorted: Vec<&LedgerRow> = rows.iter().filter(|r| r.status == ExpStatus::Scored).collect();
    sorted.sort_by_key(|r| r.ts);
    let mut champ: Option<f64> = None;
    for r in sorted {
        if let (true, Some(h)) = (r.champion, r.holdout) {
            if let Some(prev) = champ {
                let x = dir.gain(h, prev);
                if x > 0.0 {
                    *g.entry(r.exp.clone()).or_default() += x;
                }
            }
            champ = Some(h);
        }
    }
    g
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct GainRow {
    pub key: String,
    pub runs: u32,
    pub cost_usd: f64,
    pub weighted: f64,
    pub gain: f64,
    /// Gain per dollar and per million weighted tokens (None without spend).
    pub per_usd: Option<f64>,
    pub per_mtok: Option<f64>,
}

impl GainRow {
    fn finish(mut self) -> GainRow {
        self.per_usd = (self.cost_usd > 0.0).then(|| self.gain / self.cost_usd);
        self.per_mtok = (self.weighted > 0.0).then(|| self.gain / (self.weighted / 1e6));
        self
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SpendReport {
    pub slug: String,
    /// What a unit of gain is.
    pub unit: String,
    pub weights: Weights,
    pub total: GainRow,
    /// Role spend against the competition's whole gain.
    pub by_role: Vec<GainRow>,
    /// Experiment-tagged spend (experimenter runs) against the family's own gain.
    pub by_family: Vec<GainRow>,
    pub by_class: Vec<GainRow>,
    /// Runs counted from transcripts only (before the ledger existed).
    pub backfilled: u32,
    /// Solo runs with a measured utilisation delta.
    pub measured: u32,
}

/// The charges of a workspace plus transcript-only runs not in the ledger (pure over inputs).
pub fn merged_charges(charges: Vec<Charge>, transcripts: &[crate::tokens::RunMetrics], w: &Weights) -> (Vec<Charge>, u32) {
    let seen: HashSet<String> = charges.iter().map(|c| c.run.clone()).collect();
    let mut out = charges;
    let mut n = 0;
    for r in transcripts.iter().filter(|r| !seen.contains(&r.run)) {
        let (raw, _) = raw_role_of_run(&r.run);
        let u = Usage { input_tokens: r.uncached, output_tokens: r.output, cache_read_tokens: r.cache_read, cache_creation_tokens: r.cache_write, cost_usd: r.cost_usd, turns: 0 };
        out.push(charge_of(&r.run, &raw, &r.model, &u, "", None, false, w, DateTime::<Utc>::default()));
        n += 1;
    }
    (out, n)
}

/// Build the report (pure over its inputs). `family_of` maps an experiment to its family.
pub fn build_report(slug: &str, unit: &str, charges: &[Charge], gains: &BTreeMap<String, f64>, family_of: &BTreeMap<String, String>, w: &Weights) -> SpendReport {
    let weighted = |c: &Charge| c.mass * w.get(&c.class);
    let total_gain: f64 = gains.values().sum();
    let mut total = GainRow { key: slug.into(), gain: total_gain, ..Default::default() };
    let mut roles: BTreeMap<String, GainRow> = BTreeMap::new();
    let mut fams: BTreeMap<String, GainRow> = BTreeMap::new();
    let mut classes: BTreeMap<String, GainRow> = BTreeMap::new();
    let bump = |r: &mut GainRow, c: &Charge, wt: f64| {
        r.runs += 1;
        r.cost_usd += c.cost_usd;
        r.weighted += wt;
    };
    for c in charges {
        let wt = weighted(c);
        bump(&mut total, c, wt);
        bump(roles.entry(c.role.clone()).or_insert_with(|| GainRow { key: c.role.clone(), gain: total_gain, ..Default::default() }), c, wt);
        bump(classes.entry(c.class.clone()).or_insert_with(|| GainRow { key: c.class.clone(), gain: total_gain, ..Default::default() }), c, wt);
        if let Some(e) = &c.exp {
            let f = family_of.get(e).cloned().unwrap_or_else(|| "(no ledger row)".into());
            bump(fams.entry(f.clone()).or_insert_with(|| GainRow { key: f, ..Default::default() }), c, wt);
        }
    }
    for (e, g) in gains {
        let f = family_of.get(e).cloned().unwrap_or_else(|| "(no ledger row)".into());
        fams.entry(f.clone()).or_insert_with(|| GainRow { key: f, ..Default::default() }).gain += g;
    }
    let sorted = |m: BTreeMap<String, GainRow>| {
        let mut v: Vec<GainRow> = m.into_values().map(GainRow::finish).collect();
        v.sort_by(|a, b| b.cost_usd.total_cmp(&a.cost_usd).then(a.key.cmp(&b.key)));
        v
    };
    SpendReport {
        slug: slug.into(),
        unit: unit.into(),
        weights: w.clone(),
        total: total.finish(),
        by_role: sorted(roles),
        by_family: sorted(fams),
        by_class: sorted(classes),
        backfilled: 0,
        measured: charges.iter().filter(|c| c.five_hour_delta.is_some()).count() as u32,
    }
}

/// The spend report of one workspace (reads ledger, charges, transcripts).
pub fn report(ws: &Ws, home: &Path, transcripts: &[crate::tokens::RunMetrics]) -> Result<SpendReport> {
    let comp = crate::ops::load_comp(ws).ok();
    let exact = comp.as_ref().map(crate::objective::is_objective).unwrap_or(false);
    let dir = comp.as_ref().map(|c| c.direction).unwrap_or(crate::model::Direction::Max);
    let unit = if exact { "ln(champion cost / new cost)".to_string() } else { format!("holdout {}", comp.as_ref().map(|c| c.metric.as_str()).unwrap_or("score")) };
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    let task_rows: Vec<LedgerTaskRow> = store::read_jsonl(&crate::objective::ledger_tasks_path(ws))?;
    let gains = exp_gains(&rows, &task_rows, dir, exact);
    let family_of: BTreeMap<String, String> = rows.iter().map(|r| (r.exp.clone(), crate::objective::family_of(r))).collect();
    let w = weights_in(home);
    let (charges, backfilled) = merged_charges(store::read_jsonl(&tokens_path(&ws.root))?, transcripts, &w);
    let mut rep = build_report(&ws.slug, &unit, &charges, &gains, &family_of, &w);
    rep.backfilled = backfilled;
    Ok(rep)
}

fn opt(v: Option<f64>, scale: f64) -> String {
    v.map(|x| format!("{:+.4}", x * scale)).unwrap_or_else(|| "-".into())
}

fn row_line(r: &GainRow) -> String {
    format!("{:<28} {:>4}  ${:<8.3} {:>8.3}M  {:>+9.4}  {:>10}  {:>10}", crate::cards::cut_head(&r.key, 28), r.runs, r.cost_usd, r.weighted / 1e6, r.gain, opt(r.per_usd, 1.0), opt(r.per_mtok, 1.0))
}

/// Compact text.
pub fn render(rep: &SpendReport) -> String {
    let ws: Vec<String> = rep.weights.w.iter().filter(|(c, _)| c.as_str() != "other").map(|(c, x)| format!("{c} {x:.3} ({})", rep.weights.source.get(c).map(String::as_str).unwrap_or("default"))).collect();
    let mut s = format!(
        "spend and gain for {} (gain unit: {}; weighted = Sonnet-equivalent input tokens; weights: {}; {} runs from transcripts only, {} with a measured usage delta)\n",
        rep.slug,
        rep.unit,
        ws.join(", "),
        rep.backfilled,
        rep.measured
    );
    let head = format!("{:<28} {:>4}  {:<9} {:>9}  {:>9}  {:>10}  {:>10}\n", "", "runs", "cost", "weighted", "gain", "gain/$", "gain/Mtok");
    s.push_str(&head);
    s.push_str(&row_line(&rep.total));
    s.push_str("\nby role (against the competition's whole gain):\n");
    for r in &rep.by_role {
        s.push_str(&row_line(r));
        s.push('\n');
    }
    s.push_str("by idea family (experimenter spend against the family's own gain):\n");
    for r in &rep.by_family {
        s.push_str(&row_line(r));
        s.push('\n');
    }
    s.push_str("by model class:\n");
    for r in &rep.by_class {
        s.push_str(&row_line(r));
        s.push('\n');
    }
    s.trim_end().to_string()
}

/// One line per competition (`hk tokens --all`).
pub fn render_all(reps: &[SpendReport]) -> String {
    let mut s = format!("{:<28} {:>4}  {:<9} {:>9}  {:>9}  {:>10}  {:>10}  unit\n", "competition", "runs", "cost", "weighted", "gain", "gain/$", "gain/Mtok");
    for r in reps {
        s.push_str(&format!("{}  {}\n", row_line(&r.total), r.unit));
    }
    s.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Direction;

    fn u(i: u64, cr: u64, cw: u64, o: u64, cost: f64) -> Usage {
        Usage { input_tokens: i, cache_read_tokens: cr, cache_creation_tokens: cw, output_tokens: o, cost_usd: cost, turns: 1 }
    }

    fn rl(five: f64, reset: i64) -> RateLimit {
        RateLimit { status: "allowed".into(), five_hour: Some(five), seven_day: None, resets_at: Some(reset), seven_day_resets_at: None }
    }

    #[test]
    fn roles_classes_and_run_dirs() {
        assert_eq!(class_of("claude-opus-5-5"), "opus");
        assert_eq!(class_of("sonnet"), "sonnet");
        assert_eq!(class_of("haiku"), "haiku");
        assert_eq!(class_of("gpt"), "other");
        assert_eq!(canonical_role("strategist_fresh"), "strategist");
        assert_eq!(canonical_role("interviewer"), "kickoff");
        assert_eq!(canonical_role("extractor"), "kickoff");
        assert_eq!(canonical_role("digester"), "digester");
        assert_eq!(raw_role_of_run("e0007/r2"), ("experimenter".into(), Some("e0007".into())));
        assert_eq!(raw_role_of_run("interviewer-20261128-060812123").0, "interviewer");
        let (root, run) = ws_of_run_dir(Path::new("/h/comps/gq/runs/e0003/r1")).unwrap();
        assert_eq!((root, run.as_str()), (PathBuf::from("/h/comps/gq"), "e0003/r1"));
        assert_eq!(ws_of_run_dir(Path::new("/tmp/x/y")), None);
    }

    #[test]
    fn mass_weights_and_window_delta() {
        assert_eq!(mass(&u(100, 1000, 10, 20, 0.0)), 100.0 + 100.0 + 20.0 + 100.0);
        assert_eq!(window_delta(Some(&rl(0.30, 10)), Some(&rl(0.36, 10))).map(|d| (d * 100.0).round()), Some(6.0));
        assert_eq!(window_delta(Some(&rl(0.90, 10)), Some(&rl(0.05, 20))), None, "window rolled over");
        assert_eq!(window_delta(None, Some(&rl(0.1, 1))), None);
        let w = Weights::defaults();
        let c = charge_of("e0001/r0", "experimenter", "opus", &u(100, 0, 0, 0, 0.5), "success", Some(0.01), false, &w, Utc::now());
        assert_eq!((c.weight, c.weighted, c.five_hour_delta, c.exp.as_deref()), (2.0, 200.0, None, Some("e0001")), "a shared run never keeps a delta");
    }

    #[test]
    fn weights_learned_from_utilisation_deltas() {
        let t = Utc::now();
        let s = |class: &str, mass: f64, delta: f64| Sample { ts: t, class: class.into(), mass, delta };
        // Too few samples: defaults.
        assert_eq!(learn(&[s("sonnet", 1e5, 0.01)]), Weights::defaults());
        // Sonnet: 0.01 per 100k; Opus: 0.03 per 100k (with 1%-rounding noise) -> 3.0.
        let mut v = vec![];
        for i in 0..10 {
            v.push(s("sonnet", 1e5, if i % 2 == 0 { 0.0 } else { 0.02 }));
            v.push(s("opus", 1e5, if i % 2 == 0 { 0.02 } else { 0.04 }));
        }
        v.push(s("haiku", 1e5, 0.0));
        let w = learn(&v);
        assert!((w.get("opus") - 3.0).abs() < 1e-9, "{w:?}");
        assert_eq!(w.get("sonnet"), 1.0);
        assert!(w.source["opus"].starts_with("learned"));
        assert_eq!((w.get("haiku"), w.source["haiku"].as_str()), (0.05, "default"), "one haiku sample is not enough");
        // Without a Sonnet reference nothing is learned.
        let only_opus: Vec<Sample> = v.iter().filter(|x| x.class == "opus").cloned().collect();
        assert_eq!(learn(&only_opus), Weights::defaults());
    }

    #[test]
    fn concurrent_appends_keep_every_charge() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("comps/a");
        std::fs::create_dir_all(&root).unwrap();
        let w = Weights::defaults();
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let root = root.clone();
                let w = w.clone();
                std::thread::spawn(move || {
                    for k in 0..5 {
                        let c = charge_of(&format!("e{:04}/r{k}", i), "experimenter", "sonnet", &u(10, 0, 0, 2, 0.01), "success", None, false, &w, Utc::now());
                        append_in(&root, &c).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let rows: Vec<Charge> = store::read_jsonl(&tokens_path(&root)).unwrap();
        let r = load_rollup(&root);
        assert_eq!((rows.len(), r.total.runs, r.by_exp.len()), (40, 40, 8));
        assert!((r.total.cost_usd - 0.4).abs() < 1e-9);
        assert!(r.line().contains("40 Claude runs"));
    }

    #[test]
    fn record_charges_the_workspace_and_learns_only_from_solo_runs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let run_dir = dir.path().join("comps/gq/runs/strategist-20261130-101010");
        std::fs::create_dir_all(&run_dir).unwrap();
        let us = u(1000, 0, 0, 100, 0.2);
        let c = record_in(&home, &run_dir, "strategist", "opus", &us, "success", Some(&rl(0.1, 5)), Some(&rl(0.12, 5)), true).unwrap().unwrap();
        assert_eq!((c.role.as_str(), c.class.as_str(), c.solo), ("strategist", "opus", true));
        assert!(c.five_hour_delta.is_some());
        record_in(&home, &run_dir, "strategist", "opus", &us, "success", Some(&rl(0.1, 5)), Some(&rl(0.12, 5)), false).unwrap();
        let samples: Vec<Sample> = store::read_jsonl(&samples_path(&home)).unwrap();
        assert_eq!(samples.len(), 1, "the shared run taught nothing");
        assert_eq!(load_rollup(&dir.path().join("comps/gq")).total.runs, 2);
        // Not a run dir, or nothing used: nothing charged.
        assert!(record_in(&home, dir.path(), "auditor", "sonnet", &us, "", None, None, false).unwrap().is_none());
        assert!(record_in(&home, &run_dir, "auditor", "sonnet", &Usage::default(), "", None, None, false).unwrap().is_none());
    }

    #[test]
    fn ticket_marks_overlapping_runs_shared() {
        // Other tests may run Tickets in parallel threads; only the overlap relation is checked.
        let a = Ticket::begin();
        let b = Ticket::begin();
        assert!(!b.solo(), "b started while a was in flight");
        assert!(!a.solo(), "b started before a ended");
        drop(b);
        drop(a);
    }

    fn lrow(exp: &str, mins: i64, holdout: f64, champion: bool, family: &str) -> LedgerRow {
        serde_json::from_value(serde_json::json!({
            "exp": exp, "ts": (Utc::now() + chrono::Duration::minutes(mins)), "idea": "t: x y", "parent": null, "status": "scored",
            "holdout": holdout, "pred_hash": null, "runtime_s": null, "kernel_ref": null, "failure": null, "notes": "",
            "usage": Usage::default(), "debug_rounds": 0, "spot_check": null, "banked": false, "champion": champion, "kit_sha": null, "family": family
        }))
        .unwrap()
    }

    #[test]
    fn gains_per_dollar_by_family_role_and_class() {
        let rows = vec![lrow("e0001", 0, 0.80, true, "gbdt/a"), lrow("e0002", 1, 0.79, false, "gbdt/a"), lrow("e0003", 2, 0.83, true, "nn/b"), lrow("e0004", 3, 0.84, true, "gbdt/a")];
        let g = exp_gains(&rows, &[], Direction::Max, false);
        assert_eq!(g.len(), 2, "the first champion is the baseline");
        assert!((g["e0003"] - 0.03).abs() < 1e-9 && (g["e0004"] - 0.01).abs() < 1e-9);
        let gmin = exp_gains(&rows, &[], Direction::Min, false);
        assert!(gmin.is_empty(), "under Min the later champions are worse");
        let t = |exp: &str, gain: f64, promoted: bool| LedgerTaskRow { exp: exp.into(), ts: Utc::now(), task: "t1".into(), log_ratios: Default::default(), log_gain: Some(gain), promoted, candidates: vec![] };
        let ge = exp_gains(&[], &[t("e0001", 0.2, true), t("e0002", 0.5, false), t("e0001", -0.1, true)], Direction::Max, true);
        assert_eq!(ge.get("e0001").copied(), Some(0.2));

        let w = Weights::defaults();
        let mk = |run: &str, role: &str, model: &str, cost: f64| charge_of(run, role, model, &u(1_000_000, 0, 0, 0, cost), "success", None, false, &w, Utc::now());
        let charges = vec![mk("e0003/r0", "experimenter", "sonnet", 1.0), mk("e0004/r0", "experimenter", "sonnet", 1.0), mk("e0002/r0", "experimenter", "sonnet", 2.0), mk("strategist-1", "strategist", "opus", 4.0)];
        let fam: BTreeMap<String, String> = rows.iter().map(|r| (r.exp.clone(), crate::objective::family_of(r))).collect();
        let rep = build_report("gq", "holdout auc", &charges, &g, &fam, &w);
        assert_eq!(rep.total.runs, 4);
        assert!((rep.total.per_usd.unwrap() - 0.04 / 8.0).abs() < 1e-12);
        let nn = rep.by_family.iter().find(|r| r.key == "nn/b").unwrap();
        assert!((nn.per_usd.unwrap() - 0.03).abs() < 1e-12 && (nn.per_mtok.unwrap() - 0.03).abs() < 1e-12);
        let gb = rep.by_family.iter().find(|r| r.key == "gbdt/a").unwrap();
        assert!((gb.cost_usd - 3.0).abs() < 1e-12 && (gb.gain - 0.01).abs() < 1e-12);
        let st = rep.by_role.iter().find(|r| r.key == "strategist").unwrap();
        assert!((st.weighted - 2e6).abs() < 1e-6, "opus weighs 2");
        assert_eq!(rep.by_class.len(), 2);
        let txt = render(&rep);
        assert!(txt.contains("by idea family") && txt.contains("nn/b") && txt.contains("gain/$"), "{txt}");
        assert!(render_all(&[rep]).contains("holdout auc"));
    }

    #[test]
    fn transcripts_backfill_runs_missing_from_the_ledger() {
        let w = Weights::defaults();
        let c = charge_of("e0001/r0", "experimenter", "sonnet", &u(10, 0, 0, 0, 0.1), "success", None, false, &w, Utc::now());
        let t = |run: &str| crate::tokens::RunMetrics { run: run.into(), model: "claude-haiku-5-5".into(), cost_usd: 0.01, uncached: 100, ..Default::default() };
        let (all, n) = merged_charges(vec![c], &[t("e0001/r0"), t("digester-20261128-1")], &w);
        assert_eq!((all.len(), n), (2, 1));
        assert_eq!((all[1].role.as_str(), all[1].class.as_str()), ("digester", "haiku"));
    }
}
