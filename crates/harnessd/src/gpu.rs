//! GPU experiments (docs/mechanics.md §1): who gets a GPU, which accelerator and timeout, the
//! weekly quota ledger, admission, pacing and reconciliation against `kaggle quota`.
//!
//! - A model says whether an idea needs a GPU and estimates hours (0.25–9 h): idea refs
//!   `gpu:<hours>h` (and `cpu_ok` when it may also run on CPU). This code decides.
//! - A GPU is used only when the competition's `gpu_hours_week` > 0, a code scan finds
//!   GPU-capable training, and the reservation fits.
//! - Ledger `<hk_home>/gpu_ledger.jsonl` (shared by every competition): `reserve` at push,
//!   `settle` after the run (reconciled against `kaggle quota`), `cancel` if the push failed.
//! - Pool = Kaggle's weekly total − the user's reserve (`gpu.json`, default 0 h by the user's
//!   decision). Per-competition caps are the kickoff numbers, scaled down when they add up to more
//!   than the pool (competitions in ensemble or endgame count double).
//! - Admission: reserve min(estimate × 1.3, 9 h); it must fit the competition's remainder and
//!   leave max(1 h, 10%) of Kaggle's remaining quota free. Pacing: use so far ≤ cap ×
//!   min(1, 1.5 × share of the week elapsed), plus one run.
//! - Timeout = the reservation (in wall-clock hours, through the learned billing multiplier); the
//!   kit's budget is 0.85 × timeout minus the predict time.
//! - Accelerators: CPU by default; T4×2 for GPU training (P100 is retired); a competition-only
//!   pool only for that competition's own package kernels.

use crate::kjobs::Accel;
use crate::model::*;
use crate::paths;
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Duration as CDuration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Kaggle's per-session wall-clock cap.
pub const SESSION_MAX_H: f64 = 12.0;
pub const RESERVE_FACTOR: f64 = 1.3;
pub const RESERVE_MAX_H: f64 = 9.0;
pub const EST_MIN_H: f64 = 0.25;
pub const PACE_FACTOR: f64 = 1.5;
/// The kit's share of the timeout (the rest is margin for loading, scoring and output).
pub const KIT_SHARE: f64 = 0.85;
/// Default weekly package reserve of code competitions (rehearsals).
pub const PACKAGE_RESERVE_H: f64 = 1.5;
/// rows × columns from which gradient-boosted trees with GPU parameters count as GPU training.
pub const GBDT_GPU_CELLS: f64 = 1e7;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GpuCfg {
    /// Weekly GPU hours the harness leaves to the user (user decision 2026-11-29: 0).
    #[serde(default)]
    pub user_reserve_h: f64,
}

impl Default for GpuCfg {
    fn default() -> Self {
        GpuCfg { user_reserve_h: 0.0 }
    }
}

pub fn cfg_path() -> PathBuf {
    paths::hk_home().join("gpu.json")
}

pub fn load_cfg() -> GpuCfg {
    store::load_json(&cfg_path()).unwrap_or_default()
}

/// What an idea says about its GPU needs (refs `gpu:<h>h`, `cpu_ok`, `cpu`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Need {
    pub gpu: bool,
    pub hours: f64,
    pub cpu_ok: bool,
}

/// Parse an idea's GPU tags. Pure.
pub fn need_of(d: &IdeaDraft) -> Need {
    let mut n = Need::default();
    for r in &d.refs {
        let l = r.trim().to_lowercase();
        if l == "cpu_ok" || l == "cpu-ok" {
            n.cpu_ok = true;
        } else if let Some(h) = l.strip_prefix("gpu:").or_else(|| l.strip_prefix("gpu=")) {
            let h = h.trim().trim_end_matches('h').trim();
            if let Ok(x) = h.parse::<f64>() {
                n.gpu = x > 0.0;
                n.hours = x.clamp(EST_MIN_H, RESERVE_MAX_H);
            }
        }
    }
    if d.refs.iter().any(|r| r == "cpu") {
        n.gpu = false;
    }
    n
}

/// Does the code have GPU-capable training? torch / TensorFlow / JAX, or gradient-boosted trees
/// with GPU parameters at rows × columns ≥ 1e7. Returns the reason. Pure.
pub fn gpu_capable(src: &str, rows: u64, cols: u64) -> Option<String> {
    let code: String = src.lines().map(|l| l.split('#').next().unwrap_or("")).collect::<Vec<_>>().join("\n");
    let dl = regex::Regex::new(r"(?m)^\s*(?:import|from)\s+(torch|tensorflow|jax|keras|flax|transformers|timm|lightning|pytorch_lightning)\b").unwrap();
    if let Some(c) = dl.captures(&code) {
        return Some(format!("imports {}", &c[1]));
    }
    let gbdt = regex::Regex::new(r"(?m)^\s*(?:import|from)\s+(xgboost|lightgbm|catboost)\b").unwrap();
    let gpu_param = regex::Regex::new(r#"tree_method\s*=\s*["']gpu_hist["']|device\s*=\s*hk\.DEVICE|["']device["']\s*:\s*hk\.DEVICE|task_type\s*=\s*["']GPU["']|device_type\s*=\s*["']gpu["']|["']task_type["']\s*:\s*["']GPU["']|["']device_type["']\s*:\s*["']gpu["']"#).unwrap();
    if let (Some(g), true) = (gbdt.captures(&code), gpu_param.is_match(&code)) {
        let cells = rows as f64 * cols as f64;
        if cells >= GBDT_GPU_CELLS {
            return Some(format!("{} with GPU parameters on {rows} × {cols} cells", &g[1]));
        }
    }
    None
}

// ---------------------------------------------------------------- quota and ledger

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    pub total_h: f64,
    pub used_h: f64,
    pub remaining_h: f64,
    pub refresh_at: DateTime<Utc>,
}

fn hours(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().trim_end_matches('h').trim().parse().ok(),
        _ => None,
    }
}

/// The GPU row of `kaggle quota --format json`. Pure.
pub fn parse_quota(v: &Value) -> Option<Quota> {
    let row = v.as_array()?.iter().find(|r| r["resource"].as_str().map(|s| s.eq_ignore_ascii_case("gpu")).unwrap_or(false))?;
    let refresh_at = row["refreshAt"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok())?.with_timezone(&Utc);
    Some(Quota { total_h: hours(&row["total"])?, used_h: hours(&row["used"])?, remaining_h: hours(&row["remaining"])?, refresh_at })
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LedgerRec {
    pub ts: DateTime<Utc>,
    /// "reserve" | "settle" | "cancel"
    pub kind: String,
    /// Workspace slug.
    pub comp: String,
    pub exp: String,
    #[serde(default)]
    pub kref: Option<String>,
    pub accel: String,
    #[serde(default)]
    pub reserved_h: f64,
    /// Billed hours (settle).
    #[serde(default)]
    pub used_h: Option<f64>,
    #[serde(default)]
    pub elapsed_h: Option<f64>,
    #[serde(default)]
    pub quota_used_before: Option<f64>,
    #[serde(default)]
    pub quota_used_after: Option<f64>,
    /// "package" for code-competition rehearsals (drawn from the package reserve).
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub note: Option<String>,
}

pub fn ledger_path() -> PathBuf {
    paths::hk_home().join("gpu_ledger.jsonl")
}

pub fn load_ledger_at(p: &std::path::Path) -> Vec<LedgerRec> {
    store::read_jsonl(p).unwrap_or_default()
}

/// Per competition this week: (settled hours, open reservations), and the open reservations of
/// every competition. Pure.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Use {
    pub used_h: f64,
    pub open_h: f64,
    pub package_h: f64,
}

/// How long past its reserved hours an open reservation still counts: older ones are abandoned
/// (the kernel was never settled or cancelled) and expire.
pub const RESERVE_EXPIRY_GRACE_H: f64 = 2.0;

/// Open = a reserve row without a later settle/cancel for the same kernel (or exp+purpose).
pub fn usage(rows: &[LedgerRec], week_start: DateTime<Utc>) -> BTreeMap<String, Use> {
    usage_at(rows, week_start, Utc::now())
}

/// Is an open reservation abandoned at `now`: older than its hours + 2 h, or made before this
/// week began? Pure.
pub fn reserve_expired(r: &LedgerRec, week_start: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let life = CDuration::seconds(((r.reserved_h + RESERVE_EXPIRY_GRACE_H) * 3600.0) as i64);
    r.ts < week_start || r.ts + life < now
}

/// `usage` at `now` (open reservations past `reserve_expired` don't count). Pure.
pub fn usage_at(rows: &[LedgerRec], week_start: DateTime<Utc>, now: DateTime<Utc>) -> BTreeMap<String, Use> {
    // A kernel's rows match by kernel ref (a `cancel` row doesn't carry the reserve's purpose).
    let key = |r: &LedgerRec| match &r.kref {
        Some(k) if !k.is_empty() => format!("{}|k|{k}", r.comp),
        _ => format!("{}|{}|{}|", r.comp, r.exp, r.purpose),
    };
    let mut open: BTreeMap<String, &LedgerRec> = BTreeMap::new();
    let mut out: BTreeMap<String, Use> = BTreeMap::new();
    for r in rows {
        match r.kind.as_str() {
            "reserve" => {
                open.insert(key(r), r);
            }
            "settle" | "cancel" => {
                open.remove(&key(r));
                if r.kind == "settle" && r.ts >= week_start {
                    let u = out.entry(r.comp.clone()).or_default();
                    let h = r.used_h.unwrap_or(r.reserved_h);
                    u.used_h += h;
                    if r.purpose == "package" {
                        u.package_h += h;
                    }
                }
            }
            _ => {}
        }
    }
    for r in open.values().filter(|r| !reserve_expired(r, week_start, now)) {
        out.entry(r.comp.clone()).or_default().open_h += r.reserved_h;
    }
    out
}

/// Caps scaled to the pool: if they add up to more, each is scaled down by weight (competitions
/// in ensemble or endgame count double). Pure.
pub fn effective_caps(caps: &[(String, f64, bool)], pool: f64) -> BTreeMap<String, f64> {
    let total: f64 = caps.iter().map(|c| c.1.max(0.0)).sum();
    if total <= pool || total <= 0.0 {
        return caps.iter().map(|c| (c.0.clone(), c.1.max(0.0))).collect();
    }
    let w: f64 = caps.iter().map(|c| c.1.max(0.0) * if c.2 { 2.0 } else { 1.0 }).sum();
    caps.iter().map(|c| (c.0.clone(), (pool * c.1.max(0.0) * if c.2 { 2.0 } else { 1.0 } / w).min(c.1))).collect()
}

pub fn reservation(est_h: f64) -> f64 {
    (est_h.clamp(EST_MIN_H, RESERVE_MAX_H) * RESERVE_FACTOR).min(RESERVE_MAX_H)
}

pub fn week_start(refresh_at: DateTime<Utc>) -> DateTime<Utc> {
    refresh_at - CDuration::days(7)
}

pub fn share_elapsed(refresh_at: DateTime<Utc>, t: DateTime<Utc>) -> f64 {
    ((t - week_start(refresh_at)).num_seconds() as f64 / (7.0 * 86400.0)).clamp(0.0, 1.0)
}

pub fn pace_limit(cap: f64, share: f64) -> f64 {
    cap * (PACE_FACTOR * share).min(1.0)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Admission {
    Admit { reserve_h: f64, timeout_s: u64 },
    /// Not now: quota, cap or pacing. GPU ideas wait; CPU ideas continue.
    Wait { why: String, until: Option<DateTime<Utc>> },
    /// Never on GPU (cap 0).
    Refuse(String),
}

#[derive(Clone, Debug)]
pub struct AdmitInput {
    pub est_h: f64,
    /// This competition's effective cap (after scaling, minus an unspent package reserve).
    pub cap_h: f64,
    pub used_h: f64,
    pub open_h: f64,
    pub quota: Quota,
    /// Open reservations of every competition.
    pub all_open_h: f64,
    pub multiplier: f64,
    pub now: DateTime<Utc>,
}

/// Admission and pacing. Pure.
pub fn admit(i: &AdmitInput) -> Admission {
    if i.cap_h <= 0.0 {
        return Admission::Refuse("this competition has no GPU hours (gpu_hours_week = 0)".into());
    }
    let reserve = reservation(i.est_h);
    let remaining = i.quota.remaining_h - i.all_open_h;
    let keep = (0.10 * i.quota.remaining_h).max(1.0);
    if remaining - reserve < keep {
        return Admission::Wait {
            why: format!("Kaggle GPU quota: {:.2} h left after open reservations; a {reserve:.2} h reservation must leave {keep:.2} h free", remaining.max(0.0)),
            until: Some(i.quota.refresh_at),
        };
    }
    if i.used_h + i.open_h + reserve > i.cap_h + 1e-9 {
        return Admission::Wait {
            why: format!("weekly cap: {:.2} h used + {:.2} h reserved + {reserve:.2} h > cap {:.2} h", i.used_h, i.open_h, i.cap_h),
            until: Some(i.quota.refresh_at),
        };
    }
    let share = share_elapsed(i.quota.refresh_at, i.now);
    let pace = pace_limit(i.cap_h, share);
    if i.used_h + i.open_h > pace + 1e-9 {
        // When will the pacing line reach today's use? cap·1.5·share = used → share = used/(1.5·cap).
        let need = ((i.used_h + i.open_h) / (PACE_FACTOR * i.cap_h)).min(1.0);
        let until = week_start(i.quota.refresh_at) + CDuration::seconds((need * 7.0 * 86400.0) as i64);
        return Admission::Wait { why: format!("pacing: {:.2} h used this week, the pacing line allows {pace:.2} h now ({:.0}% of the week gone)", i.used_h + i.open_h, share * 100.0), until: Some(until) };
    }
    let wall_h = (reserve / i.multiplier.max(0.5)).min(SESSION_MAX_H);
    Admission::Admit { reserve_h: reserve, timeout_s: (wall_h * 3600.0).round() as u64 }
}

/// The kit's budget for a kernel of `timeout_s`: 0.85 × timeout minus the predict time, so
/// training stops in time to still predict. Pure.
pub fn kit_budget(timeout_s: u64, predict_s: f64) -> u64 {
    ((KIT_SHARE * timeout_s as f64) - predict_s.max(0.0)).max(60.0) as u64
}

/// Predict-time reserve: 1.5 × a measured predict time, else 5% of the timeout (≥ 60 s). Pure.
pub fn predict_reserve(timeout_s: u64, measured: Option<f64>) -> f64 {
    match measured {
        Some(p) if p > 0.0 => (p * 1.5).max(30.0),
        _ => (0.05 * timeout_s as f64).max(60.0),
    }
}

// ---------------------------------------------------------------- state: multipliers

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GpuState {
    /// Billed hours per wall-clock hour, per accelerator (learned from `kaggle quota`).
    #[serde(default)]
    pub multipliers: BTreeMap<String, f64>,
    #[serde(default)]
    pub samples: BTreeMap<String, u32>,
    #[serde(default)]
    pub last_quota: Option<Quota>,
    #[serde(default)]
    pub last_quota_at: Option<DateTime<Utc>>,
}

pub fn state_path() -> PathBuf {
    paths::hk_home().join("gpu_state.json")
}

pub fn load_state() -> GpuState {
    store::load_json(&state_path()).unwrap_or_default()
}

pub fn multiplier(st: &GpuState, accel: &str) -> f64 {
    st.multipliers.get(accel).copied().unwrap_or(1.0)
}

/// Runs shorter than this don't teach the multiplier (`kaggle quota` reports 0.01 h steps).
pub const LEARN_MIN_WALL_H: f64 = 0.25;

/// Learn the multiplier from one run: billed / wall-clock, as a running mean. Pure.
pub fn learn(st: &mut GpuState, accel: &str, billed_h: f64, wall_h: f64) {
    if wall_h < LEARN_MIN_WALL_H || billed_h < 0.0 {
        return;
    }
    let m = (billed_h / wall_h).clamp(0.25, 4.0);
    let n = st.samples.get(accel).copied().unwrap_or(0);
    let cur = multiplier(st, accel);
    let new = if n == 0 { m } else { (cur * n as f64 + m) / (n as f64 + 1.0) };
    st.multipliers.insert(accel.into(), new);
    st.samples.insert(accel.into(), n + 1);
}

// ---------------------------------------------------------------- decisions with I/O

/// The cap in force for `comp`, scaled over every workspace's caps.
pub fn comp_cap(slug: &str, comp: &Comp, pool: f64) -> f64 {
    let mut caps: Vec<(String, f64, bool)> = vec![];
    if let Ok(rd) = std::fs::read_dir(paths::hk_home().join("comps")) {
        for e in rd.flatten() {
            let s = e.file_name().to_string_lossy().to_string();
            let ws = paths::Ws { slug: s.clone(), root: e.path() };
            let Ok(c) = crate::ops::load_comp(&ws) else { continue };
            if !c.approved || c.gpu_hours_week <= 0.0 {
                continue;
            }
            let late = crate::context::load_state(&ws).map(|st| matches!(st.deadline_phase.as_deref(), Some("ensemble" | "endgame"))).unwrap_or(false);
            caps.push((s, c.gpu_hours_week, late));
        }
    }
    if !caps.iter().any(|c| c.0 == slug) {
        caps.push((slug.into(), comp.gpu_hours_week, false));
    }
    effective_caps(&caps, pool).get(slug).copied().unwrap_or(0.0)
}

/// Read `kaggle quota` (and cache it in gpu_state.json).
pub async fn quota(kg: &crate::kjobs::Kaggle) -> Result<Quota> {
    let v = kg.quota().await?;
    let q = parse_quota(&v).ok_or_else(|| anyhow::anyhow!("no GPU row in `kaggle quota`: {v}"))?;
    let mut st = load_state();
    st.last_quota = Some(q.clone());
    st.last_quota_at = Some(Utc::now());
    let _ = store::save_json(&state_path(), &st);
    Ok(q)
}

/// Admission for one GPU run of `ws`'s competition (purpose "train" or "package").
pub fn admit_for(ws: &paths::Ws, comp: &Comp, est_h: f64, q: &Quota, purpose: &str) -> Admission {
    let cfg = load_cfg();
    let pool = (q.total_h - cfg.user_reserve_h).max(0.0);
    let mut cap = comp_cap(&ws.slug, comp, pool);
    let rows = load_ledger_at(&ledger_path());
    let u = usage(&rows, week_start(q.refresh_at));
    let mine = u.get(&ws.slug).cloned().unwrap_or_default();
    // Code competitions keep a weekly package reserve for rehearsals.
    if comp.code.is_some() {
        let pr = comp.code.as_ref().map(|c| c.package_reserve_h).unwrap_or(PACKAGE_RESERVE_H);
        let left = (pr - mine.package_h).max(0.0);
        if purpose != "package" {
            cap = (cap - left).max(0.0);
        }
    }
    let all_open: f64 = u.values().map(|x| x.open_h).sum();
    let st = load_state();
    admit(&AdmitInput { est_h, cap_h: cap, used_h: mine.used_h, open_h: mine.open_h, quota: q.clone(), all_open_h: all_open, multiplier: multiplier(&st, "T4x2"), now: Utc::now() })
}

pub fn record(r: &LedgerRec) -> Result<()> {
    store::append_jsonl(&ledger_path(), r)
}

pub fn reserve(ws: &paths::Ws, exp: &str, kref: &str, accel: &Accel, reserved_h: f64, quota_used: Option<f64>, purpose: &str) -> Result<()> {
    reserve_in(&paths::hk_home(), ws, exp, kref, accel, reserved_h, quota_used, purpose)
}

#[allow(clippy::too_many_arguments)]
pub fn reserve_in(home: &std::path::Path, ws: &paths::Ws, exp: &str, kref: &str, accel: &Accel, reserved_h: f64, quota_used: Option<f64>, purpose: &str) -> Result<()> {
    store::append_jsonl(&home.join("gpu_ledger.jsonl"), &LedgerRec { ts: Utc::now(), kind: "reserve".into(), comp: ws.slug.clone(), exp: exp.into(), kref: Some(kref.into()), accel: accel.label(), reserved_h, used_h: None, elapsed_h: None, quota_used_before: quota_used, quota_used_after: None, purpose: purpose.into(), note: None })
}

/// After a GPU run: settle its reservation against `kaggle quota`. The billed hours are the quota
/// delta when no other GPU run overlapped (and the multiplier is learned), else the wall-clock
/// hours × the multiplier.
pub async fn settle(ws: &paths::Ws, exp: &str, kref: &str, elapsed_s: f64, kg: &crate::kjobs::Kaggle) -> Result<LedgerRec> {
    settle_in(&paths::hk_home(), ws, exp, kref, elapsed_s, kg).await
}

pub async fn settle_in(home: &std::path::Path, ws: &paths::Ws, exp: &str, kref: &str, elapsed_s: f64, kg: &crate::kjobs::Kaggle) -> Result<LedgerRec> {
    let lp = home.join("gpu_ledger.jsonl");
    let sp = home.join("gpu_state.json");
    let rows = load_ledger_at(&lp);
    let res = rows.iter().rev().find(|r| r.kind == "reserve" && r.kref.as_deref() == Some(kref)).cloned();
    let Some(res) = res else { anyhow::bail!("no GPU reservation for {kref}") };
    if rows.iter().any(|r| r.kind != "reserve" && r.kref.as_deref() == Some(kref) && r.ts >= res.ts) {
        anyhow::bail!("{kref} is already settled");
    }
    let q = kg.quota().await.ok().and_then(|v| parse_quota(&v));
    let wall_h = elapsed_s / 3600.0;
    let mut st: GpuState = store::load_json(&sp).unwrap_or_default();
    let overlapped = overlaps(&rows, &res, Utc::now());
    let delta = match (res.quota_used_before, q.as_ref()) {
        (Some(b), Some(q)) => Some((q.used_h - b).max(0.0)),
        _ => None,
    };
    let billed = match delta {
        Some(d) if !overlapped => {
            learn(&mut st, &res.accel, d, wall_h);
            let _ = store::save_json(&sp, &st);
            d
        }
        _ => wall_h * multiplier(&st, &res.accel),
    };
    let rec = LedgerRec {
        ts: Utc::now(),
        kind: "settle".into(),
        comp: ws.slug.clone(),
        exp: exp.into(),
        kref: Some(kref.into()),
        accel: res.accel.clone(),
        reserved_h: res.reserved_h,
        used_h: Some(billed),
        elapsed_h: Some(wall_h),
        quota_used_before: res.quota_used_before,
        quota_used_after: q.as_ref().map(|q| q.used_h),
        purpose: res.purpose.clone(),
        note: if overlapped { Some("another GPU run overlapped: billed = wall-clock × multiplier".into()) } else { None },
    };
    store::append_jsonl(&lp, &rec)?;
    crate::ops::event(ws, "gpu_settled", json!({"exp": exp, "kref": kref, "billed_h": billed, "wall_h": wall_h, "reserved_h": res.reserved_h, "multiplier": multiplier(&st, &res.accel)}))?;
    Ok(rec)
}

/// Did another GPU run's [reserve, settle/cancel or now] interval overlap `res`'s [reserve, t]?
/// Then the quota delta isn't attributable to one run. Pure.
pub fn overlaps(rows: &[LedgerRec], res: &LedgerRec, t: DateTime<Utc>) -> bool {
    rows.iter().filter(|r| r.kind == "reserve" && r.kref != res.kref).any(|r| {
        let close = rows.iter().filter(|x| x.kind != "reserve" && x.kref == r.kref && x.ts >= r.ts).map(|x| x.ts).min().unwrap_or(t);
        r.ts < t && close > res.ts
    })
}

pub fn cancel(ws: &paths::Ws, exp: &str, kref: &str, why: &str) -> Result<()> {
    record(&LedgerRec { ts: Utc::now(), kind: "cancel".into(), comp: ws.slug.clone(), exp: exp.into(), kref: Some(kref.into()), accel: "T4x2".into(), reserved_h: 0.0, used_h: None, elapsed_h: None, quota_used_before: None, quota_used_after: None, purpose: String::new(), note: Some(why.into()) })
}

/// The accelerator for one kernel. CPU by default; T4×2 for GPU training; a competition-only pool
/// only for that competition's own package kernels (`kind` = "package") and only when the
/// contract quotes it. Pure.
pub fn choose_accel(comp: &Comp, kind: &str, use_gpu: bool, competition_source: &str) -> Accel {
    if !use_gpu {
        return Accel::Cpu;
    }
    if kind == "package" && competition_source == comp.competition {
        if let Some(p) = comp.code.as_ref().and_then(|c| c.pools.first()) {
            return Accel::Pool(p.clone());
        }
    }
    Accel::T4x2
}

/// Summary for `hk gpu status`.
pub async fn status_text(kg: &crate::kjobs::Kaggle) -> Result<String> {
    let q = quota(kg).await?;
    let cfg = load_cfg();
    let rows = load_ledger_at(&ledger_path());
    let u = usage(&rows, week_start(q.refresh_at));
    let st = load_state();
    let mut s = format!(
        "Kaggle GPU quota: {:.2} h used of {:.2} h ({:.2} h left), resets {}\nuser reserve {:.1} h → pool {:.1} h; {:.0}% of the week gone\nbilling multipliers: {}\n",
        q.used_h, q.total_h, q.remaining_h, q.refresh_at.format("%Y-%m-%d %H:%M UTC"), cfg.user_reserve_h, (q.total_h - cfg.user_reserve_h).max(0.0), share_elapsed(q.refresh_at, Utc::now()) * 100.0,
        if st.multipliers.is_empty() { "none learned yet (1.0)".to_string() } else { st.multipliers.iter().map(|(k, v)| format!("{k} {v:.2} ({} runs)", st.samples.get(k).copied().unwrap_or(0))).collect::<Vec<_>>().join(", ") }
    );
    for (c, x) in &u {
        s.push_str(&format!("- {c}: {:.2} h billed this week, {:.2} h reserved (package {:.2} h)\n", x.used_h, x.open_h, x.package_h));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(remaining: f64, refresh_in_days: f64) -> Quota {
        Quota { total_h: 30.0, used_h: 30.0 - remaining, remaining_h: remaining, refresh_at: Utc::now() + CDuration::seconds((refresh_in_days * 86400.0) as i64) }
    }

    fn input(est: f64, cap: f64, used: f64, open: f64, quota: Quota) -> AdmitInput {
        AdmitInput { est_h: est, cap_h: cap, used_h: used, open_h: open, quota, all_open_h: open, multiplier: 1.0, now: Utc::now() }
    }

    #[test]
    fn quota_parse_and_needs() {
        let v = serde_json::json!([{"resource": "GPU", "used": "1.50h", "remaining": "43.50h", "total": "45.00h", "refreshAt": "2026-12-05T00:00:00+00:00"}, {"resource": "TPU", "used": "0h", "remaining": "20h", "total": "20h", "refreshAt": "2026-12-05T00:00:00+00:00"}]);
        let q = parse_quota(&v).unwrap();
        assert_eq!((q.total_h, q.used_h, q.remaining_h), (45.0, 1.5, 43.5));
        let d = IdeaDraft { refs: vec!["gpu:2.5h".into(), "cpu_ok".into()], ..Default::default() };
        assert_eq!(need_of(&d), Need { gpu: true, hours: 2.5, cpu_ok: true });
        let d = IdeaDraft { refs: vec!["gpu=40".into()], ..Default::default() };
        assert_eq!(need_of(&d).hours, 9.0, "clamped to 9 h");
        assert!(!need_of(&IdeaDraft::default()).gpu);
        assert!(!need_of(&IdeaDraft { refs: vec!["gpu:2h".into(), "cpu".into()], ..Default::default() }).gpu, "harness reruns run on CPU");
    }

    #[test]
    fn code_scan() {
        assert!(gpu_capable("import torch\n", 10, 10).unwrap().contains("torch"));
        assert!(gpu_capable("from tensorflow import keras\n", 10, 10).is_some());
        assert!(gpu_capable("# import torch\nimport numpy\n", 10, 10).is_none());
        let lgb = "import lightgbm as lgb\nm = lgb.LGBMRegressor(device_type='gpu')\n";
        assert!(gpu_capable(lgb, 1_000, 100).is_none(), "small data stays on CPU");
        assert!(gpu_capable(lgb, 200_000, 100).unwrap().contains("lightgbm"));
        assert!(gpu_capable("import xgboost as xgb\nm = xgb.XGBRegressor()\n", 1_000_000, 100).is_none(), "no GPU parameters");
        assert!(gpu_capable("import xgboost as xgb\nm = xgb.XGBRegressor(device=hk.DEVICE)\n", 1_000_000, 100).is_some());
    }

    #[test]
    fn admission_rules() {
        // Fits: reserve 2 × 1.3 = 2.6 h.
        match admit(&input(2.0, 20.0, 0.0, 0.0, q(40.0, 3.5))) {
            Admission::Admit { reserve_h, timeout_s } => {
                assert!((reserve_h - 2.6).abs() < 1e-9);
                assert_eq!(timeout_s, (2.6f64 * 3600.0).round() as u64);
            }
            a => panic!("{a:?}"),
        }
        assert!(matches!(admit(&input(20.0, 30.0, 0.0, 0.0, q(40.0, 3.5))), Admission::Admit { reserve_h, .. } if reserve_h == 9.0), "capped at 9 h");
        assert!(matches!(admit(&input(1.0, 0.0, 0.0, 0.0, q(40.0, 3.0))), Admission::Refuse(_)));
        // Leaves max(1 h, 10%) of Kaggle's remaining quota: 5 h left, a 2.6 h reservation leaves 2.4 ≥ 1 → ok; 3 h left → wait.
        assert!(matches!(admit(&input(2.0, 20.0, 0.0, 0.0, q(5.0, 3.5))), Admission::Admit { .. }));
        assert!(matches!(admit(&input(2.0, 20.0, 0.0, 0.0, q(3.0, 3.5))), Admission::Wait { why, until: Some(_) } if why.contains("quota")));
        // 10% rule with a big remainder: 40 h left, 36 h open → 4 - 2.6 = 1.4 < 4 → wait.
        let mut i = input(2.0, 50.0, 0.0, 0.0, q(40.0, 3.5));
        i.all_open_h = 36.0;
        assert!(matches!(admit(&i), Admission::Wait { .. }));
        // Competition cap: 8 used + 2.6 > 10.
        assert!(matches!(admit(&input(2.0, 10.0, 8.0, 0.0, q(40.0, 0.5))), Admission::Wait { why, .. } if why.contains("cap")));
        // Pacing: day 1 of 7 (share 1/7): limit = 10 × 1.5/7 = 2.14 h. 0 used: one run may start.
        assert!(matches!(admit(&input(2.0, 10.0, 0.0, 0.0, q(40.0, 6.0))), Admission::Admit { .. }), "plus one run");
        // 3 h already used on day 1: wait until the pacing line reaches 3 h.
        match admit(&input(2.0, 10.0, 3.0, 0.0, q(40.0, 6.0))) {
            Admission::Wait { why, until } => {
                assert!(why.contains("pacing"), "{why}");
                let u = until.unwrap();
                let share = share_elapsed(Utc::now() + CDuration::days(6), u);
                assert!((share - 3.0 / 15.0).abs() < 0.01, "{share}");
            }
            a => panic!("{a:?}"),
        }
        // Late in the week the pacing line is the cap.
        assert!(matches!(admit(&input(2.0, 10.0, 6.0, 0.0, q(40.0, 1.0))), Admission::Admit { .. }));
        // A learned multiplier shortens the wall-clock timeout.
        let mut i = input(2.0, 20.0, 0.0, 0.0, q(40.0, 3.5));
        i.multiplier = 2.0;
        assert!(matches!(admit(&i), Admission::Admit { timeout_s, .. } if timeout_s == (1.3f64 * 3600.0).round() as u64));
    }

    #[test]
    fn caps_scale_and_ledger_usage() {
        let caps = vec![("a".to_string(), 30.0, false), ("b".to_string(), 30.0, true)];
        let e = effective_caps(&caps, 45.0);
        assert!((e["a"] - 15.0).abs() < 1e-9 && (e["b"] - 30.0).abs() < 1e-9, "endgame counts double: {e:?}");
        let e = effective_caps(&[("a".into(), 10.0, false)], 45.0);
        assert_eq!(e["a"], 10.0, "under the pool: unchanged");
        let t = Utc::now();
        let r = |kind: &str, comp: &str, kref: &str, h: f64, used: Option<f64>, purpose: &str| LedgerRec { ts: t, kind: kind.into(), comp: comp.into(), exp: "e1".into(), kref: Some(kref.into()), accel: "T4x2".into(), reserved_h: h, used_h: used, elapsed_h: None, quota_used_before: None, quota_used_after: None, purpose: purpose.into(), note: None };
        let rows = vec![r("reserve", "a", "k1", 2.6, None, ""), r("settle", "a", "k1", 2.6, Some(1.7), ""), r("reserve", "a", "k2", 3.0, None, ""), r("reserve", "b", "k3", 1.0, None, "package"), r("cancel", "b", "k3", 0.0, None, "package"), r("reserve", "b", "k4", 1.3, None, "package"), r("settle", "b", "k4", 1.3, Some(0.5), "package")];
        let u = usage(&rows, t - CDuration::days(1));
        assert_eq!(u["a"], Use { used_h: 1.7, open_h: 3.0, package_h: 0.0 });
        assert_eq!(u["b"], Use { used_h: 0.5, open_h: 0.0, package_h: 0.5 });
        assert!(usage(&rows, t + CDuration::days(1)).get("a").map(|u| u.used_h).unwrap_or(0.0) == 0.0, "last week's settles don't count");
    }

    /// Reconcile against `kaggle quota` (a fake CLI): a lone run learns the billing multiplier from
    /// the quota delta; an overlapping run is billed wall-clock × multiplier.
    #[tokio::test]
    async fn reconcile_learns_the_multiplier() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let ws = paths::Ws { slug: "g".into(), root: home.join("ws") };
        std::fs::create_dir_all(&ws.root).unwrap();
        let used = home.join("used");
        std::fs::write(&used, "10.00").unwrap();
        let script = home.join("fake-kaggle");
        std::fs::write(&script, format!("#!/bin/sh\nprintf '[{{\"resource\": \"GPU\", \"used\": \"%sh\", \"remaining\": \"20h\", \"total\": \"30h\", \"refreshAt\": \"2030-01-01T00:00:00+00:00\"}}]\\n' \"$(cat {})\"\n", used.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let kg = crate::kjobs::Kaggle::with_bin("u", script.to_str().unwrap());
        assert_eq!(parse_quota(&kg.quota().await.unwrap()).unwrap().used_h, 10.0);
        reserve_in(home, &ws, "e1", "u/k1", &Accel::T4x2, 2.6, Some(10.0), "train").unwrap();
        std::fs::write(&used, "12.40").unwrap();
        let r = settle_in(home, &ws, "e1", "u/k1", 2.0 * 3600.0, &kg).await.unwrap();
        assert!((r.used_h.unwrap() - 2.4).abs() < 1e-9 && r.note.is_none(), "{r:?}");
        let st: GpuState = store::load_json(&home.join("gpu_state.json")).unwrap();
        assert!((multiplier(&st, "T4x2") - 1.2).abs() < 1e-9);
        assert!(settle_in(home, &ws, "e1", "u/k1", 1.0, &kg).await.is_err(), "settled once");
        // Two runs overlap: the quota delta can't be split, so wall-clock × multiplier.
        reserve_in(home, &ws, "e2", "u/k2", &Accel::T4x2, 2.0, Some(12.4), "train").unwrap();
        reserve_in(home, &ws, "e3", "u/k3", &Accel::T4x2, 2.0, Some(12.4), "train").unwrap();
        std::fs::write(&used, "15.00").unwrap();
        let r = settle_in(home, &ws, "e2", "u/k2", 3600.0, &kg).await.unwrap();
        assert!((r.used_h.unwrap() - 1.2).abs() < 1e-9 && r.note.is_some(), "{r:?}");
        let rows = load_ledger_at(&home.join("gpu_ledger.jsonl"));
        let u = usage(&rows, Utc::now() - CDuration::days(1));
        assert!((u["g"].used_h - 3.6).abs() < 1e-9 && (u["g"].open_h - 2.0).abs() < 1e-9, "{:?}", u["g"]);
    }

    #[test]
    fn budget_multiplier_and_accelerators() {
        assert_eq!(kit_budget(3 * 3600, 300.0), (0.85 * 10800.0 - 300.0) as u64);
        assert_eq!(kit_budget(30 * 60, predict_reserve(30 * 60, None)), (0.85 * 1800.0 - 90.0) as u64);
        assert!(kit_budget(60, 1000.0) >= 60);
        let mut st = GpuState::default();
        learn(&mut st, "T4x2", 1.0, 1.0);
        learn(&mut st, "T4x2", 2.2, 2.0);
        learn(&mut st, "T4x2", 0.01, 0.02);
        assert!((multiplier(&st, "T4x2") - 1.05).abs() < 1e-9);
        assert_eq!(multiplier(&st, "Pool"), 1.0);
        let mut c = Comp { competition: "comp-x".into(), ..Default::default() };
        assert_eq!(choose_accel(&c, "train", false, "comp-x"), Accel::Cpu);
        assert_eq!(choose_accel(&c, "train", true, "comp-x"), Accel::T4x2);
        c.code = Some(crate::package::CodeCfg { pools: vec!["NvidiaH100".into()], ..Default::default() });
        assert_eq!(choose_accel(&c, "train", true, "comp-x"), Accel::T4x2, "pools only for package kernels");
        assert_eq!(choose_accel(&c, "package", true, "other-comp"), Accel::T4x2, "only that competition's");
        assert_eq!(choose_accel(&c, "package", true, "comp-x"), Accel::Pool("NvidiaH100".into()));
    }
}

#[cfg(test)]
mod audit_fix_tests {
    use super::*;

    fn rec(kind: &str, kref: &str, h: f64, purpose: &str, ts: DateTime<Utc>) -> LedgerRec {
        LedgerRec { ts, kind: kind.into(), comp: "a".into(), exp: "e1".into(), kref: Some(kref.into()), accel: "T4x2".into(), reserved_h: h, used_h: None, elapsed_h: None, quota_used_before: None, quota_used_after: None, purpose: purpose.into(), note: None }
    }

    #[test]
    fn open_reservations_expire() {
        let now = Utc::now();
        let week = now - CDuration::days(3);
        let rows = vec![
            rec("reserve", "k1", 2.0, "train", now - CDuration::hours(5)),
            rec("reserve", "k2", 2.0, "train", now - CDuration::hours(3)),
            rec("reserve", "k3", 9.0, "train", now - CDuration::days(4)),
        ];
        let u = usage_at(&rows, week, now);
        assert_eq!(u["a"].open_h, 2.0, "k1 is past 2 h + 2 h; k3 predates the week: {:?}", u["a"]);
        assert!(reserve_expired(&rows[0], week, now) && !reserve_expired(&rows[1], week, now) && reserve_expired(&rows[2], week, now));
    }

    #[test]
    fn cancel_closes_a_package_reservation() {
        let now = Utc::now();
        let rows = vec![rec("reserve", "k1", 1.0, "package", now), rec("cancel", "k1", 0.0, "", now)];
        assert_eq!(usage_at(&rows, now - CDuration::days(1), now).get("a").map(|u| u.open_h).unwrap_or(0.0), 0.0);
    }
}
