//! Colab compute lane (docs/colab.md): GPU overflow, bigger accelerators and high-RAM CPU on
//! Google Colab through google-colab-cli, under a monthly compute-unit (CU) budget enforced here.
//!
//! This file holds the pure parts: the config, the CLI output parsers, the accelerator
//! vocabulary, the CU ledger and admission. The job runner lives in `colab_job.rs`.

use anyhow::{bail, Result};
use chrono::{DateTime, Datelike, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// `<hk_home>/colab.json`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ColabCfg {
    /// Off until the user turns it on (and has logged in).
    #[serde(default)]
    pub enabled: bool,
    /// CU the harness may spend per calendar month (UTC).
    #[serde(default = "default_cap")]
    pub monthly_cap_cu: f64,
    /// Accelerators started without a gate.
    #[serde(default = "default_auto")]
    pub auto: Vec<String>,
    /// Harness VMs at the same time. Measured 30 Nov 2026: the account holds 4 sessions in all
    /// (the user's own count), so 3 leaves one for the user.
    #[serde(default = "three")]
    pub max_vms: usize,
    /// GPU/TPU VMs at the same time (measured: a second T4 was refused).
    #[serde(default = "one")]
    pub max_accel_vms: usize,
    /// CU per hour by machine key ("cpu", "cpu-hm", "T4", "A100-hm", "v6e1", ...), from the
    /// user's list. A key listed here replaces the built-in table; a learned reading can only
    /// raise it.
    #[serde(default)]
    pub rates: std::collections::BTreeMap<String, f64>,
    /// The balance a reservation must leave for the user's own notebooks.
    #[serde(default = "default_user_reserve")]
    pub user_reserve_cu: f64,
}

fn default_user_reserve() -> f64 {
    20.0
}

fn default_cap() -> f64 {
    180.0
}
fn default_auto() -> Vec<String> {
    vec!["cpu-hm".into(), "T4".into(), "L4".into()]
}
fn one() -> usize {
    1
}
fn three() -> usize {
    3
}

impl Default for ColabCfg {
    fn default() -> Self {
        ColabCfg { enabled: false, monthly_cap_cu: default_cap(), auto: default_auto(), max_vms: 3, max_accel_vms: 1, rates: Default::default(), user_reserve_cu: default_user_reserve() }
    }
}

pub fn cfg_path() -> PathBuf {
    cfg_path_in(&crate::paths::hk_home())
}
pub fn cfg_path_in(home: &std::path::Path) -> PathBuf {
    home.join("colab.json")
}

pub fn load_cfg() -> ColabCfg {
    load_cfg_in(&crate::paths::hk_home())
}
pub fn load_cfg_in(home: &std::path::Path) -> ColabCfg {
    crate::store::load_json(&cfg_path_in(home)).unwrap_or_default()
}

/// A Colab machine: an accelerator (or none) and a shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    /// "NONE" for CPU, else the CLI's spelling: T4, L4, G4, A100, H100, v5e1, v6e1.
    pub accel: String,
    pub high_mem: bool,
}

pub const GPUS: &[&str] = &["T4", "L4", "G4", "A100", "H100"];
pub const TPUS: &[&str] = &["v5e1", "v6e1"];

impl Machine {
    pub fn cpu_hm() -> Machine {
        Machine { accel: "NONE".into(), high_mem: true }
    }
    pub fn gpu(a: &str) -> Machine {
        Machine { accel: a.into(), high_mem: false }
    }
    /// The key used for rates, auto lists and labels: "cpu", "cpu-hm", "T4", "A100-hm", ...
    pub fn key(&self) -> String {
        let base = if self.accel == "NONE" { "cpu".to_string() } else { self.accel.clone() };
        if self.high_mem {
            format!("{base}-hm")
        } else {
            base
        }
    }
    pub fn is_tpu(&self) -> bool {
        TPUS.contains(&self.accel.as_str())
    }
    pub fn is_gpu(&self) -> bool {
        GPUS.contains(&self.accel.as_str())
    }
    /// `colab new` flags.
    pub fn flags(&self) -> Vec<String> {
        let mut v = vec![];
        if self.is_tpu() {
            v.extend(["--tpu".to_string(), self.accel.clone()]);
        } else if self.is_gpu() {
            v.extend(["--gpu".to_string(), self.accel.clone()]);
        }
        // L4 and TPUs have one shape; the CLI ignores --high-mem there.
        if self.high_mem {
            v.push("--high-mem".into());
        }
        v
    }
}

/// Normalise an accelerator name from an idea ref ("a100", "TPU v6e1", "v6e-1"). Pure.
pub fn norm_accel(s: &str) -> Option<String> {
    let l: String = s.trim().to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let l = l.trim_start_matches("tpu").to_string();
    for a in GPUS.iter().chain(TPUS) {
        if a.to_lowercase() == l {
            return Some(a.to_string());
        }
    }
    match l.as_str() {
        "v5e" => Some("v5e1".into()),
        "v6e" => Some("v6e1".into()),
        _ => None,
    }
}

/// What an idea asks of Colab: `accel:<name>` and `mem:high` refs. Pure.
pub fn request_of(refs: &[String]) -> Option<Machine> {
    let mut accel = None;
    let mut hm = false;
    for r in refs {
        let l = r.trim().to_lowercase();
        if let Some(a) = l.strip_prefix("accel:").or_else(|| l.strip_prefix("accel=")) {
            accel = norm_accel(a).or(accel);
        } else if l == "mem:high" || l == "mem=high" || l == "highmem" || l == "high-mem" {
            hm = true;
        }
    }
    match (accel, hm) {
        (Some(a), hm) => Some(Machine { accel: a, high_mem: hm }),
        (None, true) => Some(Machine::cpu_hm()),
        (None, false) => None,
    }
}

/// Placeholder CU/hour rates until the user's list is in `colab.json` `rates` (Colab doesn't
/// publish them); deliberately on the high side.
pub fn table_rate(key: &str) -> f64 {
    let base = key.trim_end_matches("-hm");
    let r = match base {
        "cpu" => 0.1,
        "T4" => 2.0,
        "L4" => 5.0,
        "G4" => 15.0,
        "A100" => 13.0,
        "H100" => 20.0,
        "v5e1" => 5.0,
        "v6e1" => 10.0,
        _ => 20.0,
    };
    if key.ends_with("-hm") {
        r * 2.0
    } else {
        r
    }
}

/// `colab usage` text: "Current balance: 187.25 compute units / Usage rate: 1.96/hr /
/// Active assignments: 1". Pure.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub balance: f64,
    pub rate: f64,
    pub assignments: u32,
}

pub fn parse_usage(text: &str) -> Option<Usage> {
    let num = |prefix: &str| -> Option<f64> {
        text.lines().find_map(|l| l.trim().strip_prefix(prefix)).and_then(|r| r.trim().split(|c: char| c == ' ' || c == '/').next()).and_then(|n| n.trim().parse().ok())
    };
    Some(Usage { balance: num("Current balance:")?, rate: num("Usage rate:")?, assignments: num("Active assignments:")? as u32 })
}

/// One `colab sessions` line: "[name] endpoint | Hardware: X | Shape: Y | Variant: Z".
#[derive(Clone, Debug, PartialEq)]
pub struct SessionLine {
    /// "?" for an assignment with no local state (the user's own, or one we lost).
    pub name: String,
    pub endpoint: String,
    pub hardware: String,
}

pub fn parse_sessions(text: &str) -> Vec<SessionLine> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            let rest = l.strip_prefix('[')?;
            let (name, rest) = rest.split_once(']')?;
            let mut parts = rest.split('|');
            let endpoint = parts.next()?.trim().to_string();
            // A real session line names its hardware; "[colab] No active sessions..." doesn't.
            let hardware = parts.find_map(|p| p.trim().strip_prefix("Hardware:").map(|h| h.trim().to_string()))?;
            Some(SessionLine { name: name.trim().into(), endpoint, hardware })
        })
        .collect()
}

/// The session name of an experiment: RFC-1034-ish, ≤ 63 chars. Pure.
pub fn session_name(slug: &str, exp: &str) -> String {
    let s: String = format!("hk-{slug}-{exp}").to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
    s.chars().take(63).collect()
}

pub fn is_ours(name: &str) -> bool {
    name.starts_with("hk-")
}

// ---------------------------------------------------------------- the CU ledger

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum LedgerKind {
    Reserve,
    Settle,
    Cancel,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LedgerRec {
    pub ts: DateTime<Utc>,
    pub kind: LedgerKind,
    pub comp: String,
    pub exp: String,
    pub session: String,
    pub machine: String,
    /// Reserve: the reservation; Settle: the CU charged.
    pub cu: f64,
    #[serde(default)]
    pub hours: Option<f64>,
    #[serde(default)]
    pub note: Option<String>,
}

pub fn ledger_path() -> PathBuf {
    ledger_path_in(&crate::paths::hk_home())
}
fn ledger_path_in(home: &std::path::Path) -> PathBuf {
    home.join("colab_ledger.jsonl")
}

pub fn load_ledger() -> Vec<LedgerRec> {
    load_ledger_in(&crate::paths::hk_home())
}
pub fn load_ledger_in(home: &std::path::Path) -> Vec<LedgerRec> {
    let p = ledger_path_in(home);
    if !p.exists() {
        return vec![];
    }
    crate::store::read_jsonl(&p).unwrap_or_default()
}

pub fn record(r: &LedgerRec) -> Result<()> {
    crate::store::append_jsonl(&ledger_path(), r)
}

pub fn month_start(t: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(t.year(), t.month(), 1, 0, 0, 0).single().unwrap_or(t)
}

/// CU of this month: settled charges plus open reservations (a session reserved and not yet
/// settled or cancelled counts at its reservation). Pure.
pub fn month_used(rows: &[LedgerRec], now: DateTime<Utc>) -> f64 {
    let m = month_start(now);
    let mut open: std::collections::BTreeMap<String, f64> = Default::default();
    let mut used = 0.0;
    for r in rows {
        match r.kind {
            LedgerKind::Reserve => {
                if r.ts >= m {
                    open.insert(r.session.clone(), r.cu);
                }
            }
            LedgerKind::Settle => {
                open.remove(&r.session);
                if r.ts >= m {
                    used += r.cu;
                }
            }
            LedgerKind::Cancel => {
                open.remove(&r.session);
            }
        }
    }
    used + open.values().sum::<f64>()
}

/// Share of the month elapsed (0–1). Pure.
pub fn month_share(now: DateTime<Utc>) -> f64 {
    let m = month_start(now);
    let next = if m.month() == 12 { Utc.with_ymd_and_hms(m.year() + 1, 1, 1, 0, 0, 0) } else { Utc.with_ymd_and_hms(m.year(), m.month() + 1, 1, 0, 0, 0) }.single().unwrap_or(m);
    ((now - m).num_seconds() as f64 / (next - m).num_seconds().max(1) as f64).clamp(0.0, 1.0)
}

/// Why a job of `reserve_cu` can't start (None = it can). Pure.
/// - the lane is on and not blocked, and fewer than `max_vms` harness VMs run;
/// - the month's used + reserved CU plus this one stays within the cap;
/// - pacing: what is used so far stays within cap × min(1, 1.5 × share of the month elapsed),
///   so one competition can't drain the month in its first week;
/// - a fresh balance reading, minus this reservation, leaves `user_reserve_cu` for the user.
pub fn admit(cfg: &ColabCfg, used: f64, reserve_cu: f64, balance: Option<f64>, running: (usize, usize), accel: bool, share: f64) -> Option<String> {
    if !cfg.enabled {
        return Some("the Colab lane is off (colab.json enabled=false)".into());
    }
    if running.0 >= cfg.max_vms {
        return Some(format!("{} harness Colab VM(s) already running (max {})", running.0, cfg.max_vms));
    }
    if accel && running.1 >= cfg.max_accel_vms {
        return Some(format!("{} harness GPU/TPU VM(s) already running (max {})", running.1, cfg.max_accel_vms));
    }
    if used + reserve_cu > cfg.monthly_cap_cu {
        return Some(format!("monthly cap: {used:.1} + {reserve_cu:.1} CU would pass {:.0} CU", cfg.monthly_cap_cu));
    }
    let pace = cfg.monthly_cap_cu * (1.5 * share).min(1.0);
    if used > pace {
        return Some(format!("pacing: {used:.1} CU used, {pace:.1} CU allowed so far this month"));
    }
    match balance {
        None => Some("no fresh compute-unit balance (`colab usage` failed)".into()),
        Some(b) if b - reserve_cu < cfg.user_reserve_cu => Some(format!("balance {b:.1} CU minus {reserve_cu:.1} CU would leave less than the {:.0} CU kept for you (the harness never buys units)", cfg.user_reserve_cu)),
        Some(_) => None,
    }
}

/// The reservation for `hours` on a machine at `rate`. Pure.
pub fn reservation(hours: f64, rate: f64) -> f64 {
    (hours * rate * 1.2 * 100.0).ceil() / 100.0
}

/// The learned rate: the higher of the table and every reading taken while ours was the only
/// assignment. Pure.
pub fn rate_for(cfg: &ColabCfg, key: &str, learned: &std::collections::BTreeMap<String, f64>) -> f64 {
    let base = cfg.rates.get(key).copied().unwrap_or_else(|| table_rate(key));
    base.max(learned.get(key).copied().unwrap_or(0.0))
}

pub fn check_auto(cfg: &ColabCfg, m: &Machine) -> bool {
    cfg.auto.iter().any(|a| a == &m.key() || (a == "cpu-hm" && m.accel == "NONE"))
}

/// Refuse anything that is not a known machine (defensive: refs are model-written). Pure.
pub fn validate(m: &Machine) -> Result<()> {
    if m.accel != "NONE" && !GPUS.contains(&m.accel.as_str()) && !TPUS.contains(&m.accel.as_str()) {
        bail!("unknown Colab accelerator {:?}", m.accel);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_and_sessions_parse() {
        let u = parse_usage("Current balance: 187.25 compute units\nUsage rate: 1.96/hr\nActive assignments: 1\n").unwrap();
        assert_eq!(u, Usage { balance: 187.25, rate: 1.96, assignments: 1 });
        assert_eq!(parse_usage("[colab] Warning: failed"), None);
        let s = parse_sessions("[hk-gq-e0031] abc-endpoint | Hardware: T4 | Shape: Standard | Variant: GPU\n[?] other | Hardware: CPU | Shape: Standard | Variant: DEFAULT\n[colab] No active sessions found on server.");
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].name.as_str(), s[0].endpoint.as_str(), s[0].hardware.as_str()), ("hk-gq-e0031", "abc-endpoint", "T4"));
        assert!(is_ours(&s[0].name) && !is_ours(&s[1].name));
    }

    #[test]
    fn refs_ask_for_machines() {
        assert_eq!(request_of(&["accel:a100".into()]), Some(Machine::gpu("A100")));
        assert_eq!(request_of(&["accel:TPU v6e1".into()]), Some(Machine::gpu("v6e1")));
        assert_eq!(request_of(&["mem:high".into()]), Some(Machine::cpu_hm()));
        assert_eq!(request_of(&["accel:t4".into(), "mem:high".into()]), Some(Machine { accel: "T4".into(), high_mem: true }));
        assert_eq!(request_of(&["accel:rtx9090".into()]), None);
        assert_eq!(request_of(&["gpu:3h".into()]), None);
        assert_eq!(Machine::gpu("v5e1").flags(), ["--tpu", "v5e1"]);
        assert_eq!(Machine::cpu_hm().flags(), ["--high-mem"]);
        assert_eq!(Machine::cpu_hm().key(), "cpu-hm");
    }

    #[test]
    fn ledger_counts_settled_and_open_this_month_only() {
        let t = Utc.with_ymd_and_hms(2026, 12, 10, 0, 0, 0).unwrap();
        let r = |ts: DateTime<Utc>, kind: LedgerKind, s: &str, cu: f64| LedgerRec { ts, kind, comp: "c".into(), exp: "e".into(), session: s.into(), machine: "T4".into(), cu, hours: None, note: None };
        let last_month = Utc.with_ymd_and_hms(2026, 11, 30, 23, 0, 0).unwrap();
        let rows = vec![
            r(last_month, LedgerKind::Reserve, "a", 5.0),
            r(last_month, LedgerKind::Settle, "a", 4.0),
            r(t, LedgerKind::Reserve, "b", 6.0),
            r(t, LedgerKind::Settle, "b", 3.5),
            r(t, LedgerKind::Reserve, "c", 2.4), // open
            r(t, LedgerKind::Reserve, "d", 9.0),
            r(t, LedgerKind::Cancel, "d", 0.0),
        ];
        assert!((month_used(&rows, t) - 5.9).abs() < 1e-9);
    }

    fn admit3(c: &ColabCfg, used: f64, r: f64, b: Option<f64>, running: usize, share: f64) -> Option<String> {
        admit(c, used, r, b, (running, 0), false, share)
    }

    #[test]
    fn admission_enforces_cap_balance_and_one_vm() {
        let mut c = ColabCfg::default();
        assert!(admit3(&c, 0.0, 1.0, Some(100.0), 0, 0.5).unwrap().contains("off"));
        c.enabled = true;
        assert_eq!(admit3(&c, 170.0, 9.0, Some(100.0), 0, 0.9), None);
        assert!(admit3(&c, 175.0, 9.0, Some(100.0), 0, 0.9).unwrap().contains("monthly cap"));
        assert!(admit3(&c, 50.0, 9.0, Some(100.0), 0, 0.1).unwrap().contains("pacing"), "27 CU allowed on day 3");
        assert_eq!(admit3(&c, 20.0, 9.0, Some(100.0), 0, 0.1), None);
        assert!(admit3(&c, 0.0, 9.0, Some(25.0), 0, 0.5).unwrap().contains("kept for you"));
        assert_eq!(admit3(&c, 0.0, 9.0, Some(29.5), 0, 0.5), None);
        assert!(admit3(&c, 0.0, 9.0, None, 0, 0.5).unwrap().contains("colab usage"));
        assert_eq!(admit3(&c, 0.0, 1.0, Some(100.0), 2, 0.5), None, "three VMs in all");
        assert!(admit3(&c, 0.0, 1.0, Some(100.0), 3, 0.5).unwrap().contains("already running"));
        assert!(admit(&c, 0.0, 1.0, Some(100.0), (1, 1), true, 0.5).unwrap().contains("GPU/TPU"), "one accelerator VM");
        assert_eq!(admit(&c, 0.0, 1.0, Some(100.0), (1, 1), false, 0.5), None, "a CPU VM beside it is fine");
        assert!((month_share(Utc.with_ymd_and_hms(2026, 12, 16, 12, 0, 0).unwrap()) - 0.5).abs() < 0.01);
        assert_eq!(reservation(3.0, 2.0), 7.2);
        assert!(check_auto(&c, &Machine::gpu("T4")) && check_auto(&c, &Machine::cpu_hm()) && !check_auto(&c, &Machine::gpu("A100")));
        let mut learned = std::collections::BTreeMap::new();
        learned.insert("T4".to_string(), 1.5);
        assert_eq!(rate_for(&c, "T4", &learned), 2.0, "a lower reading never lowers the floor");
        learned.insert("T4".to_string(), 2.4);
        assert_eq!(rate_for(&c, "T4", &learned), 2.4);
        c.rates.insert("A100".into(), 11.77);
        assert_eq!(rate_for(&c, "A100", &learned), 11.77, "the user's list replaces the table");
    }
}
