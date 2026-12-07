//! Prompt assembly: goal block, plan, briefs, system prompts.
//!
//! Order of a worker's context (architecture §6.1): system prompt (cache-stable) → stable
//! competition context → goal block (volatile) → one brief → state slice → closing restatement.

use crate::model::{Comp, Direction, LedgerRow, Plan, State};
use crate::paths::Ws;
use crate::store;
use anyhow::Result;

pub const EXPERIMENTER_SYSTEM: &str = include_str!("../../../prompts/experimenter.md");

/// Minimum holdout gain for a new champion in S1 (S2 replaces this with the acceptance rule).
pub const MIN_EFFECT: f64 = 0.0;

pub fn load_state(ws: &Ws) -> Result<State> {
    if ws.state_json().exists() {
        let st: State = store::load_json(&ws.state_json())?;
        if st.schema > crate::model::STATE_SCHEMA {
            anyhow::bail!("{} has schema {} but this hk knows only {} (written by a newer hk; upgrade)", ws.state_json().display(), st.schema, crate::model::STATE_SCHEMA);
        }
        Ok(st)
    } else {
        Ok(State { phase: "onboard".into(), ..Default::default() })
    }
}

/// Write state.json; the caller holds its file lock (G06). The pause fields are never taken
/// from `st`: they keep their on-disk value, so only `set_pause` changes them. There is no
/// public whole-state save: a writer that loaded the state, did slow work and saved its copy
/// undid every field others changed meanwhile (a champion promotion, a counter).
fn save_state_locked(ws: &Ws, st: &State) -> Result<()> {
    let mut st = st.clone();
    if let Ok(disk) = store::load_json::<State>(&ws.state_json()) {
        st.paused = disk.paused;
        st.pause_reason = disk.pause_reason;
    }
    st.schema = crate::model::STATE_SCHEMA;
    store::save_json(&ws.state_json(), &st)
}

/// Read-modify-write of state.json under its file lock: the only way to change the state (the
/// pause fields are kept; see `set_pause`). `f` runs under the lock: keep it to field changes,
/// with no IO, and never hold a loaded `State` across an `.await` to save it later.
pub fn update_state<T>(ws: &Ws, f: impl FnOnce(&mut State) -> T) -> Result<T> {
    let _l = store::lock_exclusive(&ws.state_json())?;
    let mut st = load_state(ws)?;
    let r = f(&mut st);
    save_state_locked(ws, &st)?;
    Ok(r)
}

/// The only writer of `paused` / `pause_reason`. Returns the state before the change.
pub fn set_pause(ws: &Ws, paused: bool, reason: Option<&str>) -> Result<State> {
    let _l = store::lock_exclusive(&ws.state_json())?;
    let before = load_state(ws)?;
    let mut st = before.clone();
    st.paused = paused;
    st.pause_reason = if paused { reason.map(String::from) } else { None };
    st.schema = crate::model::STATE_SCHEMA;
    store::save_json(&ws.state_json(), &st)?;
    Ok(before)
}

pub fn load_plan(ws: &Ws) -> Result<Plan> {
    if ws.plan_json().exists() {
        store::load_json(&ws.plan_json())
    } else {
        Ok(Plan::default())
    }
}

fn fmt(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.5}")).unwrap_or_else(|| "none yet".into())
}

fn dir_word(d: Direction) -> &'static str {
    match d {
        Direction::Max => "higher is better",
        Direction::Min => "lower is better",
    }
}

/// Full goal block (multi-line): objective, champion, frontier, gap, phase, next acceptance criterion.
pub fn goal_block(ws: &Ws, comp: &Comp) -> Result<String> {
    if crate::objective::is_objective(comp) {
        return crate::objective::goal_block(ws, comp);
    }
    let st = load_state(ws)?;
    let champ_holdout = st.champion.as_ref().map(|c| c.holdout);
    let champ_lb = st.champion.as_ref().and_then(|c| c.lb);
    let top3 = st.frontier.top3_lb;
    let gap = match (champ_lb, top3) {
        (Some(lb), Some(t)) => format!("{:+.5} (LB vs top-3; positive = ahead)", comp.direction.gain(lb, t)),
        _ => "unknown until the champion has an LB probe".into(),
    };
    let next = match &st.champion {
        Some(c) => format!(
            "beat the champion {} holdout {:.5} ({}), with a gain > {MIN_EFFECT}",
            c.exp,
            c.holdout,
            dir_word(comp.direction)
        ),
        None => "produce the first valid, scored solution".into(),
    };
    let transfer = if st.transfer.is_empty() {
        "no CV/LB points yet".to_string()
    } else {
        st.transfer
            .iter()
            .rev()
            .take(3)
            .map(|t| format!("{} holdout {:.5} → LB {:.5}", t.exp, t.holdout, t.lb))
            .collect::<Vec<_>>()
            .join("; ")
    };
    Ok(format!(
        "GOAL BLOCK\n\
         - Objective: {target} in Kaggle competition `{c}`. Metric: {m} ({d}).\n\
         - Real progress = holdout gain that transfers to the leaderboard. Selection is by holdout only; the public LB is noisy calibration. {public}\n\
         - Champion: {champ} | holdout {h} | LB {lb}\n\
         - Frontier: top-3 LB {t3}{alarm}\n\
         - Gap to top-3: {gap}\n\
         - CV→LB transfer: {transfer}\n\
         - {proportional}{strata}\n\
         - Phase: {phase}\n\
         - Next acceptance criterion: {next}",
        target = comp.target,
        public = if crate::provenance::ideas_only(comp) {
            "Public notebooks are ideas only: their scores fit the public split and are not a target."
        } else {
            "Public notebooks may be used as a base and blended (credit the source); their public scores fit the public split, so judge them on our holdout."
        },
        c = comp.competition,
        m = comp.metric,
        d = dir_word(comp.direction),
        champ = st.champion.as_ref().map(|c| c.exp.as_str()).unwrap_or("none"),
        h = fmt(champ_holdout),
        lb = fmt(champ_lb),
        t3 = fmt(top3),
        alarm = match (st.frontier.best_public, champ_lb) {
            (Some(p), Some(l)) if comp.direction.better(p, l) => format!(
                "\n- ALARM: the public floor {p:.5} beats our LB {l:.5}: a known mechanism is missing ({})",
                if crate::provenance::ideas_only(comp) { "find it and re-implement it; never fork public code" } else { "find it: re-implement it, or start from that notebook" }
            ),
            _ => String::new(),
        },
        phase = st.phase,
        proportional = crate::transfer::goal_line(ws, comp, champ_holdout),
        strata = Some(crate::transfer::strata_line(ws, st.champion.as_ref().map(|c| c.exp.as_str()))).filter(|s| !s.is_empty()).map(|s| format!("\n- {s}")).unwrap_or_default(),
    ))
}

/// One-line goal reminder for hooks.
pub fn goal_line(ws: &Ws, comp: &Comp) -> Result<String> {
    let st = load_state(ws)?;
    let champ = match &st.champion {
        Some(c) => format!("champion {} holdout {:.5}", c.exp, c.holdout),
        None => "no champion yet".into(),
    };
    Ok(format!(
        "GOAL: {} on `{}` ({}, {}); {champ}; top-3 LB {}. Stay on the brief; real progress is holdout gain that transfers to LB.",
        comp.target,
        comp.competition,
        comp.metric,
        dir_word(comp.direction),
        fmt(st.frontier.top3_lb)
    ))
}

/// The live plan as text.
pub fn plan_text(ws: &Ws) -> Result<String> {
    let p = load_plan(ws)?;
    if p.bet.is_empty() {
        return Ok("PLAN: none set yet (S1). Work from the brief.".into());
    }
    // A plan change waiting at its gate: later runs must reason against it, not the old plan.
    let pending = crate::ops::gates(ws)
        .ok()
        .and_then(|gs| gs.into_values().filter(|g| g.kind == "plan_diff" && g.status == crate::model::GateStatus::Open).max_by_key(|g| g.ts))
        .and_then(|g| {
            let d: crate::model::PlanDiff = serde_json::from_value(g.data.get("diff")?.clone()).ok()?;
            Some(format!("\nPENDING PLAN CHANGE (gate {}, applies on its own unless vetoed): bet \"{}\"; kill criterion \"{}\"; why: {}", g.id, d.proposed.bet, d.proposed.kill_criterion, crate::cards::cut_head(&d.rationale, 300)))
        })
        .unwrap_or_default();
    Ok(format!(
        "PLAN\n- Current bet: {}\n- Champion family: {}\n- Kill criterion: {}\n- Next review: {}{pending}",
        p.bet,
        p.champion_family,
        p.kill_criterion,
        p.review_at.as_deref().unwrap_or("not set")
    ))
}

/// Stable competition context (contract digest). Cache-stable within a phase.
pub fn contract_digest(comp: &Comp) -> String {
    let oos = if comp.out_of_scope.is_empty() { "none listed".into() } else { comp.out_of_scope.join("; ") };
    if comp.scorer == crate::model::ScorerType::Adapter {
        return format!(
            "COMPETITION CONTRACT\n\
             - Kaggle competition: `{}` | metric: {} ({}), scored by the pinned adapter\n\
             - Data: only what the adapter's loaders give `fit`/`predict` (see the ADAPTER DATA CARD); never read competition files directly.\n\
             - Holdout: {:.0}% of train units (whole groups), hidden from you and scored by the harness.\n\
             - Kernel limits: CPU {:.0} h, GPU {:.0} h, internet off.\n\
             {}\n\
             - Out of scope: {}",
            comp.competition,
            comp.metric,
            dir_word(comp.direction),
            comp.holdout_frac * 100.0,
            comp.code.as_ref().map(|c| c.cpu_limit_h).unwrap_or(9.0),
            comp.code.as_ref().map(|c| c.gpu_limit_h).unwrap_or(9.0),
            sources_line(comp),
            oos
        );
    }
    format!(
        "COMPETITION CONTRACT\n\
         - Kaggle competition: `{}` | task: {:?} | metric: {} ({})\n\
         - Columns: id `{}`, target(s) `{}`\n\
         - Files (read only through the kit, never directly): {}, {}, {}\n\
         - Holdout: {:.0}% of train, hidden from you; {} folds over the rest (`hk.folds`).\n\
         {}\n\
         - Out of scope: {}",
        comp.competition,
        comp.task,
        comp.metric,
        dir_word(comp.direction),
        comp.id_col,
        comp.target_cols.join(", "),
        comp.train_file,
        comp.test_file,
        comp.sample_submission,
        comp.holdout_frac * 100.0,
        comp.n_folds,
        sources_line(comp),
        oos
    )
}

// ---------------------------------------------------------------------------------------------
// Stable competition context (goes into the cached system-prompt file)
// ---------------------------------------------------------------------------------------------

/// Python modules probed for the environment line (import specs only; nothing is imported).
const PROBE_PKGS: &[&str] = &["numpy", "pandas", "sklearn", "scipy", "lightgbm", "xgboost", "catboost", "torch", "statsmodels", "optuna", "polars"];

/// The interpreter for local checks: `$HK_PY` if set, else the one workers get as `$HK_PY`
/// (`py::resolve`, the harness venv), else `python3`. The service never has `$HK_PY` itself, so
/// without the resolve step the environment line described the system python3 (no numpy, no
/// pandas) and told workers to guard imports they actually have.
pub fn local_python() -> String {
    std::env::var("HK_PY").ok().filter(|s| !s.trim().is_empty()).or_else(|| crate::py::resolve().map(|p| p.python.to_string_lossy().to_string())).unwrap_or_else(|| "python3".into())
}

fn probe_env() -> String {
    let py = local_python();
    let script = format!(
        "import sys, importlib.util as u\nm={PROBE_PKGS:?}\nprint(sys.version.split()[0])\nprint(' '.join(x for x in m if u.find_spec(x)))\nprint(' '.join(x for x in m if not u.find_spec(x)))"
    );
    let out = crate::limits::job_command(crate::limits::JobClass::Ast, &py, &["-I".into(), "-c".into(), script.clone()]).and_then(|mut c| Ok(c.output()?));
    let (ver, have, miss) = match out {
        Ok(o) if o.status.success() => {
            let t = String::from_utf8_lossy(&o.stdout).to_string();
            let mut l = t.lines();
            (l.next().unwrap_or("?").to_string(), l.next().unwrap_or("").to_string(), l.next().unwrap_or("").to_string())
        }
        _ => ("unavailable".into(), String::new(), PROBE_PKGS.join(" ")),
    };
    format!(
        "ENVIRONMENT\n\
         - Local checks: `{shown}` (Python {ver}). Installed: {have}. Not installed locally: {miss}. Guard imports of the missing ones (try/except) so local checks still run.\n\
         - Kaggle kernels: the standard Kaggle Python image (numpy, pandas, scikit-learn, scipy, lightgbm, xgboost, catboost, torch, statsmodels and more); internet off.",
        shown = if py != "python3" { "$HK_PY" } else { "python3" },
        have = if have.trim().is_empty() { "-".to_string() } else { have.trim().to_string() },
        miss = if miss.trim().is_empty() { "none of the probed packages".to_string() } else { miss.trim().to_string() },
    )
}

/// Environment line (probed once per process, so it is byte-stable across spawns).
pub fn env_line() -> String {
    static E: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    E.get_or_init(probe_env).clone()
}

fn cell(s: &str, max: usize) -> String {
    let t: String = s.chars().take(max).collect();
    if s.chars().count() > max { format!("{t}…") } else { t }
}

/// Data card from `split/profile.json` and 3 rows of `work/_sample/train.csv`.
pub fn data_card(ws: &Ws, comp: &Comp) -> String {
    if comp.scorer == crate::model::ScorerType::Adapter {
        return crate::adapter::card_text(ws).unwrap_or_else(|| "ADAPTER DATA CARD\n- (being built by the data kernel; experiments start once it is ready)\n".into());
    }
    let p: Option<serde_json::Value> = std::fs::read_to_string(ws.split_dir().join("profile.json")).ok().and_then(|t| serde_json::from_str(&t).ok());
    let mut out = String::from("DATA CARD (harness profile of the full data; holdout rows are hidden from you)\n");
    match &p {
        None => out.push_str("- (no data profile yet)\n"),
        Some(p) => {
            let g = |k: &str| p.get(k).and_then(|v| v.as_u64());
            out.push_str(&format!(
                "- Rows: train {} (holdout {} of them, hidden; {} visible to fit), test {}. Id `{}`.\n",
                g("n_train").map_or("?".into(), |n| n.to_string()),
                g("n_holdout").map_or("?".into(), |n| n.to_string()),
                match (g("n_train"), g("n_holdout")) {
                    (Some(a), Some(b)) => (a.saturating_sub(b)).to_string(),
                    _ => "?".into(),
                },
                g("n_test").map_or("?".into(), |n| n.to_string()),
                comp.id_col
            ));
            if let Some(td) = p.get("target_distribution").and_then(|v| v.as_object()) {
                for (t, d) in td {
                    if let Some(o) = d.as_object() {
                        let total: f64 = o.values().filter_map(|v| v.as_f64()).sum();
                        let parts: Vec<String> = o
                            .iter()
                            .take(12)
                            .map(|(k, v)| {
                                let n = v.as_f64().unwrap_or(0.0);
                                format!("{k}: {} ({:.1}%)", crate::cards::num(v), if total > 0.0 { 100.0 * n / total } else { 0.0 })
                            })
                            .collect();
                        out.push_str(&format!("- Target `{t}`: {}{}\n", parts.join(", "), if o.len() > 12 { format!(" … {} classes", o.len()) } else { String::new() }));
                    }
                }
            }
            let nt = p.get("null_counts_train").and_then(|v| v.as_object());
            let ns = p.get("null_counts_test").and_then(|v| v.as_object());
            if let Some(cols) = p.get("columns").and_then(|v| v.as_array()) {
                out.push_str("- Columns (name dtype nunique [nulls train/test]):");
                for (i, c) in cols.iter().enumerate() {
                    if i >= 200 {
                        out.push_str(&format!(" … {} more", cols.len() - 200));
                        break;
                    }
                    let name = c.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                    let a = nt.and_then(|m| m.get(name)).and_then(|v| v.as_u64()).unwrap_or(0);
                    let b = ns.and_then(|m| m.get(name)).and_then(|v| v.as_u64()).unwrap_or(0);
                    out.push_str(&format!(
                        "{} {} {} {}",
                        if i == 0 { " " } else { " | " },
                        name,
                        c.get("dtype").and_then(|v| v.as_str()).unwrap_or("?"),
                        c.get("nunique").map(crate::cards::num).unwrap_or_else(|| "?".into())
                    ));
                    if a > 0 || b > 0 {
                        out.push_str(&format!(" [{a}/{b}]"));
                    }
                }
                out.push('\n');
            }
            if let Some(more) = p.get("columns_more").filter(|m| m.get("n").and_then(|n| n.as_u64()).unwrap_or(0) > 0) {
                out.push_str(&columns_more_line(more));
            }
            if let Some(m) = p.get("test_cols_missing_vs_train").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
                out.push_str(&format!("- Train-only columns (absent from test): {}\n", m.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(", ")));
            }
        }
    }
    out.push_str(&schema_lines(ws, comp));
    let sample = ws.sample_dir().join("train.csv");
    if let Ok(t) = std::fs::read_to_string(&sample) {
        let n = t.lines().count().saturating_sub(1);
        let nt = std::fs::read_to_string(ws.sample_dir().join("test.csv")).map(|s| s.lines().count().saturating_sub(1)).unwrap_or(0);
        out.push_str(&format!("- Local sample: `_sample/train.csv` {n} labelled rows (holdout excluded), `_sample/test.csv` {nt} rows. First 3 rows:\n"));
        for l in t.lines().take(4) {
            out.push_str("    ");
            out.push_str(&cell(l, 400));
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

/// The data card's line for the columns past the first 80 (`split_job.py` summarises them:
/// dtype counts, the 20 highest-nunique names, a name-prefix histogram). Pure.
pub fn columns_more_line(m: &serde_json::Value) -> String {
    let n = m.get("n").and_then(|v| v.as_u64()).unwrap_or(0);
    let pairs = |k: &str, max: usize| -> String {
        let Some(o) = m.get(k).and_then(|v| v.as_object()) else { return String::new() };
        let mut v: Vec<(&String, u64)> = o.iter().map(|(a, b)| (a, b.as_u64().unwrap_or(0))).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v.iter().take(max).map(|(a, b)| format!("{a} {b}")).collect::<Vec<_>>().join(", ")
    };
    let top: Vec<String> = m.get("top_nunique").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    format!(
        "- Columns past the first 80 ({n} more, summarised): dtypes {}; highest nunique: {}; name prefixes: {}\n",
        pairs("dtype_counts", 8),
        if top.is_empty() { "?".to_string() } else { top.join(", ") },
        pairs("prefixes", 12)
    )
}

/// Cap on the data dictionary in the strategist's prompt (characters, about 3,000 tokens).
pub const DICTIONARY_CAP: usize = 12_000;

/// The competition schema line of every role's data card (docs/ontology.md): the excluded
/// columns. Wave 2 (T1): the quoted data dictionary is no longer here; it goes only to the
/// strategist ([`dictionary_lines`] in its system prompt) and the restart brief.
pub fn schema_lines(_ws: &Ws, comp: &Comp) -> String {
    let mut out = String::new();
    if !comp.exclude_features.is_empty() {
        let parts: Vec<String> = comp.exclude_features.iter().map(|e| format!("`{}` ({})", e.column, e.reason)).collect();
        out.push_str(&format!("- Excluded columns (removed before your code runs, everywhere): {}\n", parts.join("; ")));
    }
    out
}

/// The column meanings quoted from the competition pages (kickoff facts), capped: for the
/// strategist (system prompt) and the no-parent restart brief only (T1; live_bench_schema
/// measured no effect of the dictionary on the experimenter, arms A vs B).
pub fn dictionary_lines(ws: &Ws) -> String {
    let dict: Vec<serde_json::Value> = crate::onboard::load_facts(ws).ok().flatten().and_then(|f| f.get("data_dictionary").and_then(|x| x.value.as_array().cloned())).unwrap_or_default();
    if dict.is_empty() {
        return String::new();
    }
    let mut s = String::from("- Column meanings (quoted from the competition pages):");
    let mut shown = 0;
    for e in &dict {
        let item = format!(" `{}`: {};", e["name"].as_str().unwrap_or("?"), e["meaning"].as_str().unwrap_or(""));
        if s.len() + item.len() > DICTIONARY_CAP {
            s.push_str(&format!(" … {} more (`kaggle_read` the data page)", dict.len() - shown));
            break;
        }
        s.push_str(&item);
        shown += 1;
    }
    let mut out = s.trim_end_matches(';').to_string();
    out.push('\n');
    out
}

/// Roles whose system prompt carries the data dictionary (T1): the strategist and the
/// fresh-eyes strategist (which `run_role` builds as "strategist").
fn gets_dictionary(role: &str) -> bool {
    matches!(role, "strategist" | "strategist_fresh")
}

/// Competition-stable context for a role's system-prompt file: contract digest + data card
/// (+ environment for the experimenter). No experiment ids, scores or other volatile values,
/// so the prompt prefix stays byte-identical across spawns (prompt cache).
#[allow(dead_code)] // integration: engine/step
pub fn stable_system_suffix(ws: &Ws, comp: &Comp, role: &str) -> String {
    let mut s = format!("\n\n---\nCOMPETITION CONTEXT (stable for this competition)\n\n{}\n\n{}", contract_digest(comp), data_card(ws, comp));
    if gets_dictionary(role) {
        let d = dictionary_lines(ws);
        if !d.is_empty() {
            s.push('\n');
            s.push_str(d.trim_end());
        }
    }
    if comp.scorer == crate::model::ScorerType::ExactObjective {
        let extra = match role {
            "experimenter" => include_str!("../../../prompts/objective_experimenter.md"),
            "auditor" => include_str!("../../../prompts/objective_auditor.md"),
            _ => include_str!("../../../prompts/objective_strategist.md"),
        };
        s.push_str("\n\n");
        s.push_str(extra.trim_end());
    }
    if role == "experimenter" {
        s.push_str("\n\n");
        s.push_str(&env_line());
    }
    // The user's directions (kickoff, `hk directions`): every role, the experimenter included
    // (T2). Changes only when the user edits them, so the cached prefix stays stable.
    let d = crate::directions::prompt_block(ws, role);
    if !d.is_empty() {
        s.push_str("\n\n");
        s.push_str(&d);
    }
    s
}

/// The full system prompt of a role: its instructions plus [`stable_system_suffix`].
#[allow(dead_code)] // integration: engine/step
pub fn system_prompt(ws: &Ws, comp: &Comp, role: &str) -> String {
    let base = match role {
        "experimenter" => EXPERIMENTER_SYSTEM,
        "auditor" => AUDITOR_SYSTEM,
        "researcher" => RESEARCHER_SYSTEM,
        _ => STRATEGIST_SYSTEM,
    };
    let base = if role == "experimenter" && comp.scorer == crate::model::ScorerType::Adapter { adapter_experimenter(ws, base) } else { base.to_string() };
    format!("{}{}", base.trim_end(), stable_system_suffix(ws, comp, role))
}

/// The tabular kit bullets (`_sample/train.csv`, `import hk`, the fit/predict contract) do not
/// hold in an adapter competition: replace them with the adapter's. Pure but for the path.
fn adapter_experimenter(ws: &Ws, base: &str) -> String {
    const TABULAR: &[&str] = &["- The real data lives on Kaggle.", "- Kit (`import hk`)", "- `fit(train, unlabeled)`", "- Optional for accuracy/F1", "- Smoke runs use a small subsample", "- Report internal CV with `hk.report"];
    let mut extra = include_str!("../../../prompts/adapter_experimenter.md").replace("{intel}", &ws.root.join("intel").join("kernels").display().to_string());
    if crate::provenance::ideas_only(&crate::ops::load_comp(ws).unwrap_or_default()) {
        extra = extra.replace("reuse their ideas and code inside `fit`/`predict`", "learn from their ideas, but write your own code: this competition's policy is ideas only, and copied code is refused");
    }
    let mut out = String::new();
    for l in base.lines() {
        if TABULAR.iter().any(|t| l.starts_with(t)) {
            continue;
        }
        out.push_str(l);
        out.push('\n');
        if l.starts_with("- Your cwd is the competition's") {
            out.push_str(extra.trim_end());
            out.push('\n');
        }
    }
    out.push_str("- Put internal CV numbers and surprises in your submit notes. They become new ideas.\n");
    out
}

// ---------------------------------------------------------------------------------------------
// Code maps (AST only; the code is never executed)
// ---------------------------------------------------------------------------------------------

const OUTLINE_PY: &str = r#"
import ast, json, sys
src = open(sys.argv[1], encoding="utf-8", errors="replace").read()
try:
    t = ast.parse(src)
except SyntaxError as e:
    print(json.dumps({"error": "syntax error line %s: %s" % (e.lineno, e.msg)})); sys.exit(0)
funcs, cols, imps = [], [], []
def args(n):
    a = [x.arg for x in n.args.args]
    if n.args.vararg: a.append("*" + n.args.vararg.arg)
    if n.args.kwarg: a.append("**" + n.args.kwarg.arg)
    return a
for n in t.body:
    if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)):
        funcs.append([n.name, n.lineno, getattr(n, "end_lineno", n.lineno), args(n)])
    elif isinstance(n, ast.ClassDef):
        funcs.append(["class " + n.name, n.lineno, getattr(n, "end_lineno", n.lineno), []])
        for m in n.body:
            if isinstance(m, (ast.FunctionDef, ast.AsyncFunctionDef)):
                funcs.append([n.name + "." + m.name, m.lineno, getattr(m, "end_lineno", m.lineno), args(m)[1:]])
def addcol(s):
    if isinstance(s, ast.Constant) and isinstance(s.value, str) and s.value not in cols and len(s.value) <= 60:
        cols.append(s.value)
for n in ast.walk(t):
    tg = []
    if isinstance(n, ast.Assign): tg = n.targets
    elif isinstance(n, (ast.AugAssign, ast.AnnAssign)): tg = [n.target]
    for x in tg:
        for s in ast.walk(x):
            if isinstance(s, ast.Subscript):
                sl = s.slice
                if isinstance(sl, ast.Tuple):
                    for e in sl.elts: addcol(e)
                else:
                    addcol(sl)
    if isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and n.func.attr == "assign":
        for k in n.keywords:
            if k.arg and k.arg not in cols: cols.append(k.arg)
    if isinstance(n, ast.Import):
        for a in n.names:
            if a.name.split(".")[0] not in imps: imps.append(a.name.split(".")[0])
    if isinstance(n, ast.ImportFrom) and n.module and n.level == 0:
        if n.module.split(".")[0] not in imps: imps.append(n.module.split(".")[0])
print(json.dumps({"functions": funcs, "columns": cols, "imports": imps, "lines": len(src.splitlines())}))
"#;

#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct Outline {
    #[serde(default)]
    pub functions: Vec<(String, u32, u32, Vec<String>)>,
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub imports: Vec<String>,
    #[serde(default)]
    pub lines: u32,
    #[serde(default)]
    pub error: Option<String>,
}

impl Outline {
    pub fn function_lines(&self) -> Vec<String> {
        self.functions.iter().map(|(n, a, b, args)| format!("{n}({}) L{a}-{b}", args.join(", "))).collect()
    }
}

/// Parse a Python file with `python3 -I` + `ast` (never executed): top-level functions and
/// methods with line ranges, engineered column names (string subscripts assigned to, `.assign`
/// keywords) and imported top-level modules.
pub fn py_outline(path: &std::path::Path) -> Result<Outline> {
    let t0 = std::time::Instant::now();
    let out = crate::limits::job_command(crate::limits::JobClass::Ast, "python3", &["-I".into(), "-c".into(), OUTLINE_PY.into(), path.to_string_lossy().into()])?.output()?;
    crate::limits::check_job(crate::limits::JobClass::Ast, "outline", &out.status, t0.elapsed())?;
    anyhow::ensure!(out.status.success(), "outline failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(300).collect::<String>());
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Compact code map of a solution file.
pub fn code_map(path: &std::path::Path) -> String {
    match py_outline(path) {
        Err(e) => format!("(code map unavailable: {e:#})"),
        Ok(o) if o.error.is_some() => format!("(code map unavailable: {})", o.error.unwrap_or_default()),
        Ok(o) => {
            let mut s = format!("{} lines. Functions: {}", o.lines, if o.functions.is_empty() { "none".into() } else { o.function_lines().join("; ") });
            if !o.columns.is_empty() {
                s.push_str(&format!("\nColumns it creates: {}", o.columns.iter().take(80).cloned().collect::<Vec<_>>().join(", ")));
            }
            if !o.imports.is_empty() {
                s.push_str(&format!("\nImports: {}", o.imports.join(", ")));
            }
            s
        }
    }
}

/// Copy the parent's modules (`work/<parent>/*.py`) into `work/<exp>/` so the experimenter edits
/// instead of re-reading and re-typing. Existing files in `<exp>/` are never overwritten.
#[allow(dead_code)] // integration: engine/step
pub fn prepare_parent_copy(ws: &Ws, exp: &str, parent: &str) -> Result<()> {
    let src = ws.exp_dir(parent);
    anyhow::ensure!(src.join("solution.py").exists(), "parent {parent} has no solution.py");
    let dst = ws.exp_dir(exp);
    crate::paths::ensure_dir(&dst)?;
    for e in std::fs::read_dir(&src)?.flatten() {
        let p = e.path();
        if p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("py") {
            let to = dst.join(e.file_name());
            if !to.exists() {
                std::fs::copy(&p, &to)?;
            }
        }
    }
    Ok(())
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

fn parent_slice(ws: &Ws, exp: &str, parent: Option<&str>) -> Result<String> {
    let Some(p) = parent else {
        return Ok("PARENT: none (fresh solution).".into());
    };
    let psol = ws.exp_dir(p).join("solution.py");
    let mine = ws.exp_dir(exp).join("solution.py");
    let where_ = if same_file(&psol, &mine) {
        format!("`{exp}/solution.py` already contains a copy of {p}'s code (and its sibling modules): edit it in place; the code map below is accurate, so read only the parts you change.")
    } else {
        format!("its code is at `{p}/solution.py`; copy it into `{exp}/` and build on it (don't restart).")
    };
    Ok(format!(
        "PARENT {p}: {where_}\nCode map of {p}/solution.py:\n{map}\nResult card of {p}:\n{card}",
        map = code_map(&psol),
        card = crate::cards::render_file(&ws.cards_dir().join(format!("{p}.json")), crate::cards::BRIEF_CARD_CHARS),
    ))
}

fn recent_ledger(ws: &Ws, n: usize) -> Result<String> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    if rows.is_empty() {
        return Ok("LEDGER: empty.".into());
    }
    let mut out = format!("RECENT LEDGER (newest first, {} of {}):\n", n.min(rows.len()), rows.len());
    for r in rows.iter().rev().take(n) {
        out.push_str(&ledger_line(r));
        out.push('\n');
    }
    Ok(out.trim_end().to_string())
}

fn status_str(s: crate::model::ExpStatus) -> String {
    serde_json::to_value(s).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

fn ledger_line(r: &LedgerRow) -> String {
    let idea: String = r.idea.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut flags = vec![];
    if r.champion {
        flags.push("champion".to_string());
    }
    if r.banked {
        flags.push("banked".into());
    }
    if let Some(f) = &r.family {
        flags.push(format!("family {}", crate::cards::cut_head(f, 30)));
    }
    if let Some(p) = &r.parent {
        flags.push(format!("parent {p}"));
    }
    // Why a run failed or what its worker concluded: the strategist needs it to not repeat it.
    let why = r
        .failure
        .as_deref()
        .filter(|f| !f.trim().is_empty())
        .map(|f| format!(" | failed: {}", crate::cards::cut_head(&f.split_whitespace().collect::<Vec<_>>().join(" "), 140)))
        .or_else(|| (r.holdout.is_none() && !r.notes.trim().is_empty()).then(|| format!(" | worker: {}", crate::cards::cut_head(&r.notes.split_whitespace().collect::<Vec<_>>().join(" "), 140))))
        .unwrap_or_default();
    format!(
        "- {} {} holdout {}{}: {}{why}",
        r.exp,
        status_str(r.status),
        r.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()),
        if flags.is_empty() { String::new() } else { format!(" [{}]", flags.join(", ")) },
        crate::cards::cut_head(&idea, 90)
    )
}

/// What kernels can attach, for every role's contract: ideas that need more cannot run. Pure.
fn sources_line(comp: &Comp) -> String {
    let allowed: Vec<String> = comp.allowed_sources.iter().map(|a| a.reference.clone()).collect();
    format!(
        "- Kernels attach only the competition's data (through the harness) and these allowed outside sources: {}. Internet is off. An idea that needs other Kaggle datasets, model weights or downloads cannot run as is: plan the version that runs without them.",
        if allowed.is_empty() { "none".to_string() } else { allowed.join(", ") }
    )
}

/// Ledger rollup for the strategist: counts per status and family, champion history and lineage.
pub fn ledger_rollup(ws: &Ws) -> Result<String> {
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    if rows.is_empty() {
        return Ok("LEDGER ROLLUP: no experiments yet.".into());
    }
    let mut by_status: std::collections::BTreeMap<String, usize> = Default::default();
    let mut by_family: std::collections::BTreeMap<String, (usize, Option<f64>)> = Default::default();
    for r in &rows {
        *by_status.entry(status_str(r.status)).or_default() += 1;
        let e = by_family.entry(r.family.clone().unwrap_or_else(|| "unlabelled".into())).or_default();
        e.0 += 1;
        if let Some(h) = r.holdout {
            e.1 = Some(e.1.map_or(h, |b: f64| b.max(h)));
        }
    }
    let champs: Vec<String> = rows.iter().filter(|r| r.champion).map(|r| format!("{} {}", r.exp, r.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()))).collect();
    let st = load_state(ws)?;
    let lineage = match &st.champion {
        None => "none".to_string(),
        Some(c) => {
            let mut chain = vec![format!("{} ({:.5})", c.exp, c.holdout)];
            let mut cur = rows.iter().rev().find(|r| r.exp == c.exp).and_then(|r| r.parent.clone());
            let mut guard = 0;
            while let (Some(p), true) = (cur.clone(), guard < 20) {
                guard += 1;
                let row = rows.iter().rev().find(|r| r.exp == p);
                chain.push(format!("{p} ({})", row.and_then(|r| r.holdout).map(|h| format!("{h:.5}")).unwrap_or("-".into())));
                cur = row.and_then(|r| r.parent.clone());
            }
            chain.join(" ← ")
        }
    };
    Ok(format!(
        "LEDGER ROLLUP ({} experiments)\n- By status: {}\n- By family (runs, best holdout): {}\n- Champions over time: {}\n- Current champion lineage: {}",
        rows.len(),
        by_status.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", "),
        by_family.iter().map(|(k, (n, b))| format!("{} {n}{}", crate::cards::cut_head(k, 40), b.map(|b| format!(" best {b:.5}")).unwrap_or_default())).collect::<Vec<_>>().join("; "),
        if champs.is_empty() { "none".into() } else { champs.join(" → ") },
        lineage
    ))
}

fn queued_ideas(ws: &Ws, max: usize) -> Result<String> {
    let mut q: Vec<crate::model::Idea> = crate::ideas::list(ws)?.into_iter().filter(|i| i.status == crate::model::IdeaStatus::Queued).collect();
    if q.is_empty() {
        return Ok("QUEUED IDEAS: none.".into());
    }
    q.sort_by(|a, b| a.draft.priority.unwrap_or(3).cmp(&b.draft.priority.unwrap_or(3)).then(a.ts.cmp(&b.ts)));
    let mut out = format!("QUEUED IDEAS ({}; user ideas have a reserved share):\n", q.len());
    for i in q.iter().take(max) {
        let src = serde_json::to_value(i.source).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        out.push_str(&format!(
            "- {} {src} p{} [{}]{}: {} | test: {}\n",
            i.id,
            i.draft.priority.unwrap_or(3),
            i.draft.family.as_deref().unwrap_or("-"),
            i.draft.parent.as_deref().map(|p| format!(" parent {p}")).unwrap_or_default(),
            crate::cards::cut_head(&i.draft.text.split_whitespace().collect::<Vec<_>>().join(" "), 140),
            crate::cards::cut_head(&i.draft.test.split_whitespace().collect::<Vec<_>>().join(" "), 100),
        ));
    }
    if q.len() > max {
        out.push_str(&format!("- … {} more (ideas_list)\n", q.len() - max));
    }
    Ok(out.trim_end().to_string())
}

fn tombstones_text(ws: &Ws, max: usize) -> Result<String> {
    let ts = crate::ideas::tombstones(ws)?;
    if ts.is_empty() {
        return Ok("TOMBSTONES: none.".into());
    }
    let mut out = format!("TOMBSTONES (falsified; matching proposals are refused) {}:\n", ts.len());
    for t in ts.iter().rev().take(max) {
        out.push_str(&format!("- {}: {} | {}\n", t.id, crate::cards::cut_head(&t.claim, 120), crate::cards::cut_head(&t.reason, 120)));
    }
    Ok(out.trim_end().to_string())
}

/// The experimenter's first message (volatile parts only; the contract, data card and
/// environment are in the system prompt): plan → goal → brief → parent → facts → ledger.
/// Workers' line about imported prior work: its rules, and where its copy is (read-only).
/// Strategist tombstones (T3): this many newest as one-liners, older ones rolled up per key.
pub const TOMB_LINES_MAX: usize = 80;
/// The claim part of a tombstone one-liner, in characters.
pub const TOMB_CLAIM_CHARS: usize = 80;
/// Roll-up keys shown for tombstones past [`TOMB_LINES_MAX`].
const TOMB_ROLLUP_KEYS: usize = 20;

/// A claim cut to at most `max` characters (whitespace collapsed; `…` marks a cut). Pure.
fn one_line(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max {
        return s;
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

/// The roll-up key of an old tombstone: the first three head words of its claim (bracketed
/// parts and stop words out, as `famkey::head_words`). Pure.
pub fn tomb_key(claim: &str) -> String {
    let w = crate::famkey::head_words(claim);
    if w.is_empty() {
        "unlabelled".into()
    } else {
        w.into_iter().take(3).collect::<Vec<_>>().join(" ")
    }
}

/// Every live tombstone for the strategist (T3): the newest [`TOMB_LINES_MAX`] as
/// `id: claim≤80`, older ones as `key: n tombstones`. Pure over the list.
pub fn tombstone_lines(ts: &[crate::model::Tombstone]) -> String {
    if ts.is_empty() {
        return "TOMBSTONES: none.".into();
    }
    let mut v: Vec<&crate::model::Tombstone> = ts.iter().collect();
    v.sort_by(|a, b| b.ts.cmp(&a.ts).then(b.id.cmp(&a.id)));
    let mut out = format!("TOMBSTONES (falsified; matching proposals are refused; full text: tombstones_list) {}:\n", ts.len());
    for t in v.iter().take(TOMB_LINES_MAX) {
        out.push_str(&format!("- {}: {}\n", t.id, one_line(&t.claim, TOMB_CLAIM_CHARS)));
    }
    if v.len() > TOMB_LINES_MAX {
        let mut keys: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for t in &v[TOMB_LINES_MAX..] {
            *keys.entry(tomb_key(&t.claim)).or_insert(0) += 1;
        }
        let mut kv: Vec<(String, usize)> = keys.into_iter().collect();
        kv.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        out.push_str(&format!("Older ({}), by key:\n", v.len() - TOMB_LINES_MAX));
        for (k, n) in kv.iter().take(TOMB_ROLLUP_KEYS) {
            out.push_str(&format!("- {k}: {n} tombstone{}\n", if *n == 1 { "" } else { "s" }));
        }
        if kv.len() > TOMB_ROLLUP_KEYS {
            let rest: usize = kv[TOMB_ROLLUP_KEYS..].iter().map(|(_, n)| n).sum();
            out.push_str(&format!("- … {rest} more under {} other keys\n", kv.len() - TOMB_ROLLUP_KEYS));
        }
    }
    out.trim_end().to_string()
}

fn prior_work_line(ws: &Ws) -> String {
    if !crate::prior_work::enabled(ws) {
        return String::new();
    }
    format!(
        "\n{}{}EARLIER WORK: a read-only copy is at {} (reuse pieces that help; a solution that is mostly an old pipeline file is refused once).\n",
        crate::prior_work::rules_section(ws),
        crate::prior_work::brief_section(ws, "experimenter", 200),
        crate::prior_work::src_dir(ws).display()
    )
}

pub fn experimenter_brief(ws: &Ws, comp: &Comp, exp: &str, idea: &str, parent: Option<&str>) -> Result<String> {
    use crate::facts::FactKind;
    let lib = format!("{}{}{}", crate::hklib::brief_section(ws, 6), prior_work_line(ws), crate::discussions::worker_section(ws));
    Ok(format!(
        "{plan}\n\n{goal}\n\n\
         BRIEF ({exp})\n\
         Idea to test: {idea}\n\n{card}\
         {deliver}\n\
         When it runs cleanly, call the `experiment_submit` tool with notes: what you built, internal CV if\n\
         you measured it, and any observations or surprises (these feed the idea queue).\n\
         If experiment_submit returns lint problems, fix them and call it again.\n\
         Stop right after an accepted submit. The harness runs the smoke and full kernels and scores the holdout;\n\
         if the run fails you will be resumed with the log tail.\n\
         {runtime}\n\n\
         {limits}\n\n{parent}\n\n{lib}{facts}\n\n{ledger}\n\n\
         Your task now: implement and submit `{exp}` for the idea above.",
        limits = {
            let (n, l) = crate::limits::active_now(&crate::limits::load()?);
            crate::limits::brief_line(&n, &l)
        },
        deliver = deliverable(ws, comp, exp),
        runtime = crate::lanes::runtime_line(ws, comp, exp),
        plan = plan_text(ws)?,
        goal = goal_block(ws, comp)?,
        card = crate::research::memory::card_for_idea_text(ws, idea).map(|c| format!("{c}\n\n")).unwrap_or_default(),
        parent = parent_slice(ws, exp, parent)?,
        lib = if lib.is_empty() { String::new() } else { format!("{lib}\n\n") },
        facts = crate::facts::brief_section(ws, &[FactKind::Data, FactKind::Cv, FactKind::Metric, FactKind::Env], 10),
        ledger = recent_ledger(ws, 5)?,
    ))
}

/// The brief's deliverable lines: the kit contract, or the adapter's for an adapter competition.
fn deliverable(ws: &Ws, comp: &Comp, exp: &str) -> String {
    // Public notebook inputs mounted in this experiment's kernels (nbinputs.rs).
    let inputs = crate::step::load_meta(ws, exp).map(|m| format!("{}{}{}", crate::nbinputs::brief_section(ws, &m) + &crate::ops::load_comp(ws).map(|c| crate::nbinputs::allowed_section(&c, &m)).unwrap_or_default(), crate::xdata::brief_section(ws, &m), crate::prior_work::datasets_brief_section(&m))).unwrap_or_default();
    format!("{}{inputs}", deliverable_base(ws, comp, exp))
}

fn deliverable_base(ws: &Ws, comp: &Comp, exp: &str) -> String {
    if comp.scorer == crate::model::ScorerType::Adapter {
            format!("Deliverable: write `{exp}/solution.py` (relative to your cwd) defining `fit(train, unlabeled)` → model and `predict(model, inputs)` → one prediction per unit, on what the adapter's loaders return (ADAPTER DATA CARD; source `_sample/adapter.py`). No `import hk` here.\nCheck it locally with `$HK_PY _sample/run_local.py {exp}/solution.py` when `_sample/data` exists, else `python3 -m py_compile {exp}/solution.py`.\nIf the idea names a public notebook, its source is in `{}`; the inputs it declares that you were allowed are mounted in your kernels (PUBLIC INPUTS below, when there are any); anything else it needs that the kernel cannot attach (other datasets, weights, internet): build the strongest version that runs without it and say what is missing in your notes. Never stop at a placeholder.", ws.root.join("intel").join("kernels").display())
        } else {
            format!("Deliverable: write `{exp}/solution.py` (relative to your cwd) defining\n`fit(train, unlabeled)` → model and `predict(model, features)` → predictions, using `import hk` for\ncolumns, folds, metric and seeding (see the kit API in your instructions).\nThe data card and environment in your instructions are current: do not re-inspect `_sample/` to learn the layout.\nCheck it locally with `python3 _sample/run_local.py {exp}/solution.py` (small labelled sample, no holdout).")
        }
}

/// Follow-up message when a kernel run fails and the same session is resumed to debug.
pub fn debug_message(exp: &str, stage: &str, error: &str, log_tail: &str) -> String {
    format!(
        "The {stage} kernel for `{exp}` failed.\n\nError:\n{}\n\nLog tail (known kernel noise removed):\n{}\n\n\
         Find the cause, fix `{exp}/solution.py`, re-check it locally, and call `experiment_submit` again.\n\
         If the idea itself cannot work, say so in the submit notes instead of patching around it.",
        crate::cards::cut_tail(&crate::cards::clean_log(error), 3000),
        crate::cards::cut_tail(&crate::cards::clean_log(log_tail), 4000)
    )
}

pub const STRATEGIST_SYSTEM: &str = include_str!("../../../prompts/strategist.md");
pub const RESEARCHER_SYSTEM: &str = include_str!("../../../prompts/researcher.md");
pub const AUDITOR_SYSTEM: &str = include_str!("../../../prompts/auditor.md");

/// The strategist's brief. `reason` is the wake trigger.
#[allow(dead_code)]
pub fn strategist_brief(ws: &Ws, comp: &Comp, reason: &str, diverge: bool) -> Result<String> {
    strategist_brief_mode(ws, comp, reason, if diverge { "diverge" } else { "normal" })
}

/// Text added to the strategist brief in gap mode (docs/m1-s3.md "Public gap mode").
pub const GAP_MODE_TEXT: &str = "\nGAP MODE: a public notebook's leaderboard score has beaten ours by more than twice the LB noise for 24 h. \
Public work has a mechanism ours lacks. Name at least two concrete mechanisms the public work has and our pipeline \
lacks (a feature, a validation choice, a target treatment, a post-processing step...), each as an idea that \
re-implements it in our own pipeline. You may also propose an analysis experiment that ablates the public notebook \
to find what carries its score. Unless the GOAL BLOCK allows public notebooks as a base, the output is ideas, never a parent: no idea may port or fork public code.\n";

/// Strategist brief by mode: "normal", "diverge" or "gap". Carries the state the strategist
/// used to fetch with tools (ledger, cards, ideas, tombstones, facts, earlier reads).
pub fn strategist_brief_mode(ws: &Ws, comp: &Comp, reason: &str, mode: &str) -> Result<String> {
    let diverge = mode == "diverge";
    let diverge_txt = if diverge {
        "\nDIVERGE: propose at least two ideas from outside the current champion family.\n"
    } else if mode == "gap" {
        GAP_MODE_TEXT
    } else {
        ""
    };
    let st = load_state(ws)?;
    let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
    // Cards: the champion and the newest scored non-champion run.
    let mut cards = vec![];
    if let Some(c) = &st.champion {
        cards.push(c.exp.clone());
    }
    if let Some(r) = rows.iter().rev().find(|r| r.holdout.is_some() && Some(&r.exp) != st.champion.as_ref().map(|c| &c.exp)) {
        cards.push(r.exp.clone());
    }
    let cards_txt: Vec<String> = cards
        .iter()
        .map(|e| format!("CARD {e}:\n{}", crate::cards::render_file(&ws.cards_dir().join(format!("{e}.json")), 1400)))
        .collect();
    let prereg = crate::facts::prereg_section(ws, 8);
    Ok(format!(
        "{plan}\n\n{goal}\n\n\
         STRATEGIST BRIEF\n\
         Why you were woken: {reason}.{diverge_txt}\n\
         Task: the state below is current and complete (ledger rollup, recent runs, the champion's card, queued ideas,\n\
         tombstones, verified facts, earlier Kaggle reads with your notes): do not re-fetch it with ledger_query, ideas_list,\n\
         tombstones_list, profile_show or goal_show. Use result_card only for a card not shown here, and kaggle_read for public\n\
         work you have not read (record what you take from each read with read_note). Then add the ideas the evidence\n\
         supports with `idea_propose` (aim for 3-6 strong ones, each with mechanism, pre-registered test, family and refs),\n\
         and propose a plan diff only if the evidence says the plan is wrong or missing. Then stop with a short summary.\n\n\
         {rollup}\n\n{ledger}\n\n{cards}\n\n{queued}\n\n{tombs}\n\n{untapped}{drift}{prereg}{facts}\n\n{reads}\n\n{research}\n\n\
         Your task now: decide what is worth testing next, and why.",
        plan = plan_text(ws)?,
        goal = goal_block(ws, comp)?,
        rollup = ledger_rollup(ws)?,
        ledger = recent_ledger(ws, 8)?,
        cards = if cards_txt.is_empty() { "CARDS: none yet.".to_string() } else { cards_txt.join("\n\n") },
        queued = queued_ideas(ws, 15)?,
        tombs = tombstone_lines(&crate::ideas::tombstones(ws)?),
        untapped = blank_or(crate::signal::untapped(ws, comp)),
        drift = blank_or(crate::drift::brief_block(ws)),
        prereg = if prereg.is_empty() { String::new() } else { format!("{prereg}\n\n") },
        facts = crate::facts::brief_section_ranked(ws, 15),
        reads = format!("{}{}{}", crate::reads::brief_section(ws, 12), crate::discussions::brief_section(ws, 12), crate::prior_work::brief_section(ws, "strategist", 200)) + &crate::xdata::planner_section(ws) + &crate::prior_work::datasets_planner_section(ws),
        research = research_section(ws, &st),
    ))
}

/// A brief section followed by a blank line, or nothing.
fn blank_or(s: String) -> String {
    if s.trim().is_empty() {
        String::new()
    } else {
        format!("{}\n\n", s.trim_end())
    }
}

/// The first message of a no-parent restart (wave2-C N1): no plan, parent slice, code map or
/// component library; the data dictionary, the untapped signal and the tombstones instead.
pub fn restart_brief(ws: &Ws, comp: &Comp, exp: &str, idea: &str) -> Result<String> {
    use crate::facts::FactKind;
    Ok(format!(
        "{goal}\n\n\
         RESTART BRIEF ({exp})\n\
         Idea to test: {idea}\n\n\
         This is a restart. Design a complete pipeline (representation, model, objective, validation-aware choices,\n\
         post-processing) from the data, the metric and the falsified claims below. There is no parent: do not read,\n\
         copy or import earlier experiments' code (`e*/` folders, `hklib`); the lint refuses hklib imports here.\n\n\
         {deliver}\n\
         When it runs cleanly, call the `experiment_submit` tool with notes: what you built, internal CV if\n\
         you measured it, and any observations or surprises. If experiment_submit returns lint problems, fix them\n\
         and call it again. Stop right after an accepted submit.\n\n\
         {limits}\n\n{dict}{untapped}{tombs}\n\n{facts}\n\n\
         Your task now: implement and submit `{exp}` from scratch.",
        goal = goal_block(ws, comp)?,
        limits = {
            let (n, l) = crate::limits::active_now(&crate::limits::load()?);
            crate::limits::brief_line(&n, &l)
        },
        deliver = deliverable(ws, comp, exp),
        dict = blank_or(dictionary_lines(ws)),
        untapped = blank_or(crate::signal::untapped(ws, comp)),
        tombs = tombstones_text(ws, 20)?,
        facts = crate::facts::brief_section(ws, &[FactKind::Data, FactKind::Cv, FactKind::Metric, FactKind::Env], 10),
    ))
}

/// The strategist's RESEARCH section (deterministic, ~800 tokens) plus the onboarding priors card.
fn research_section(ws: &Ws, st: &crate::model::State) -> String {
    let fam = load_plan(ws).ok().map(|p| p.champion_family).filter(|f| !f.is_empty());
    let mut s = crate::research::memory::brief_section(ws, fam.as_deref(), st.deadline_phase.as_deref());
    if let Ok(v) = store::load_json::<serde_json::Value>(&crate::research::memory::dir(ws).join("priors_card.json")) {
        if let Some(t) = v["text"].as_str() {
            s.push_str(&format!("\nPRIORS CARD (researcher, onboarding): {}", crate::research::guards::cut(t, 900)));
        }
    }
    s
}

/// The researcher's first message: the question, its trigger-specific task, what the research
/// memory already holds, and the end-of-run contract.
pub fn researcher_brief(ws: &Ws, comp: &Comp, q: &crate::research::memory::Question) -> Result<String> {
    let st = load_state(ws)?;
    let ls = crate::research::lane::load(ws);
    let domain = crate::research::priors::domain_of(comp, ls.domain.as_deref());
    let global = crate::research::store::global_root(ws);
    let task = match q.trigger.as_str() {
        "onboarding" => format!(
            "ONBOARDING PRIORS. Search past competition write-ups of this domain (kaggle_read kind=writeups with terms from the data, metric and task; then kind=writeup for the 2-4 most relevant podium posts) and use the priors library below. \
             Output: 3-6 ideas with sources (idea_propose; refs = kaggle:<topic id> you read, or recorded papers), plus a priors card (research_record kind=priors_card: which priors apply here and why, which do not).\n\n{}",
            crate::research::priors::onboarding_block(&global, domain)
        ),
        "trap" => format!(
            "STALL / MINOR-GAIN TRAP. The harness wrote this question from the champion family and the stalled lever. Find a method that changes the lever or the family, with released code or a podium writeup first and papers second. \
             Check applicability on our data with analysis_run when it is cheap.\n\nCHAMPION CARD:\n{}",
            st.champion.as_ref().map(|c| crate::cards::render_file(&ws.cards_dir().join(format!("{}.json", c.exp)), 1200)).unwrap_or_else(|| "none yet".into())
        ),
        "sweep" => format!(
            "POST-CLOSE SWEEP. Read this competition's top-3 write-ups (kaggle_read kind=topics sort=top, kind=writeups with the competition's name, then kind=writeup). Compare them with our ledger below. \
             Record each thing the podium did that we did not try (or dropped) as research_record kind=missed (text, topic), and each transferable technique as kind=prior (technique, conditions, podium_topics, our_delta): technique text only, never competition data. The user approves the priors diff.\n\n{}",
            ledger_rollup(ws)?
        ),
        _ => "QUESTION FROM THE STRATEGIST. Answer it for the decision it hooks. Released code and podium writeups first, papers second.".to_string(),
    };
    let hook = if q.hook == "plan" {
        format!("the plan bet: {}", plan_text(ws)?.lines().take(3).collect::<Vec<_>>().join(" "))
    } else {
        crate::ideas::get(ws, &q.hook)?.map(|i| format!("{} \"{}\"", i.id, crate::cards::cut_head(&i.draft.text, 200))).unwrap_or_else(|| q.hook.clone())
    };
    let fam = load_plan(ws).ok().map(|p| p.champion_family).filter(|f| !f.is_empty());
    Ok(format!(
        "{goal}\n\n\
         RESEARCH BRIEF ({qid}, trigger {trig})\n\
         Question: {question}\n\
         It decides: {hook}\n\n\
         {task}\n\n\
         {state}{memory}\n\n{tombs}\n\n{facts}\n\n{reads}\n\n\
         No per-tool budget: search, read and check as much as the question needs. Pass ids only.\n\
         END-OF-RUN CONTRACT (checked by the harness): end with at least one accepted research idea with verified refs (idea_propose), or a tombstone (research_record kind=tombstone), \
         or a no_fit record naming at least 2 candidates each with the fact that rules it out (research_record kind=no_fit). Anything else counts as an empty run; two empty runs close the question for good.\n\
         Your task now: answer {qid}.",
        goal = goal_block(ws, comp)?,
        qid = q.id,
        trig = q.trigger,
        question = q.question,
        // What we already did (so the answer is new): the ledger rollup and the queue.
        state = if q.trigger == "sweep" { String::new() } else { format!("WHAT WE ALREADY HAVE (do not re-propose it):\n{}\n\n{}\n\n", ledger_rollup(ws)?, queued_ideas(ws, 10)?) },
        memory = crate::research::memory::brief_section(ws, fam.as_deref(), st.deadline_phase.as_deref()),
        tombs = tombstones_text(ws, 8)?,
        facts = crate::facts::brief_section(ws, &[], 10),
        reads = format!("{}{}{}", crate::reads::brief_section(ws, 8), crate::discussions::brief_section(ws, 8), crate::prior_work::brief_section(ws, "researcher", 200)) + &crate::xdata::planner_section(ws) + &crate::prior_work::datasets_planner_section(ws),
    ))
}

/// The fresh-eyes strategist's brief: the mission, the CV scheme, the tombstone claims and the
/// champion's score (the data card is in the system prompt). Never the champion's code, the plan,
/// the idea list or public notebooks (docs/m1-s3.md "Fresh-eyes strategist").
pub fn fresh_eyes_brief(ws: &Ws, comp: &Comp, reason: &str) -> Result<String> {
    let st = load_state(ws)?;
    let tombs: Vec<String> = crate::ideas::tombstones(ws)?.iter().map(|t| format!("- {}", t.claim.chars().take(160).collect::<String>())).collect();
    let champ = match &st.champion {
        Some(c) => format!("holdout {:.5}{} ({})", c.holdout, c.lb.map(|l| format!(", LB {l:.5}")).unwrap_or_default(), dir_word(comp.direction)),
        None => "no champion yet".into(),
    };
    Ok(format!(
        "MISSION: {target}\n\
         CV SCHEME: {cv}\n\
         CHAMPION SCORE: {champ}\n\n\
         FALSIFIED CLAIMS (tombstones; do not re-propose them):\n{tombs}\n\n\
         FRESH-EYES BRIEF\n\
         Why you were woken: {reason}.\n\
         The data card is in your instructions. You deliberately see nothing of how the current pipeline works. From the mission,\n\
         the data and the metric alone, design 2 complete-pipeline bets: each a whole pipeline (representation/features, model,\n\
         training objective, validation-aware choices, post-processing) that could plausibly beat the champion's score by a wide margin.\n\
         Propose them with `idea_propose` (no parent; set `family`; mechanism and pre-registered test required), then stop.",
        target = comp.target,
        cv = if comp.scorer == crate::model::ScorerType::Adapter {
            format!("a hidden holdout of {:.0}% of train units (whole groups), scored by the pinned adapter's metric.", comp.holdout_frac * 100.0)
        } else {
            format!("a hidden holdout of {:.0}% of train scores every run; {} folds over the rest for internal CV.", comp.holdout_frac * 100.0, comp.n_folds)
        },
        tombs = if tombs.is_empty() { "(none)".to_string() } else { tombs.join("\n") },
    ))
}

/// The end of a solution diff (or of the whole file) the auditor sees.
pub const SOLUTION_TAIL_CHARS: usize = 40_000;

/// Unified diff of an experiment's solution against its parent's (bounded), or the full file.
pub fn solution_diff(ws: &Ws, exp: &str, parent: Option<&str>) -> String {
    let cur = ws.exp_dir(exp).join("solution.py");
    if let Some(p) = parent {
        let prev = ws.exp_dir(p).join("solution.py");
        if let Ok(out) = std::process::Command::new("diff").arg("-u").arg(&prev).arg(&cur).output() {
            let d = String::from_utf8_lossy(&out.stdout).to_string();
            return format!("DIFF {p} → {exp}:\n{}", store::tail(&d, SOLUTION_TAIL_CHARS));
        }
    }
    let src = std::fs::read_to_string(&cur).unwrap_or_else(|e| format!("(unreadable: {e})"));
    format!("SOLUTION {exp} (no parent):\n{}", store::tail(&src, SOLUTION_TAIL_CHARS))
}

/// Pre-registered test status of the idea an experiment ran (recorded closings, or a live
/// evaluation when none is recorded yet).
fn prereg_for_exp(ws: &Ws, exp: &str) -> String {
    let cs: Vec<crate::facts::Closing> = crate::facts::closings(ws).unwrap_or_default().into_iter().filter(|c| c.exp == exp).collect();
    if !cs.is_empty() {
        let lines: Vec<String> = cs.iter().map(|c| format!("- {} {:?} by {exp}: {}", c.idea, c.status, crate::cards::cut_head(&c.detail, 240))).collect();
        return format!("PRE-REGISTERED TEST (closed by the harness):\n{}\n\n", lines.join("\n"));
    }
    let card = crate::facts::load_card(ws, exp);
    let idea_id = card.as_ref().and_then(|c| c.get("idea_id")).and_then(|v| v.as_str()).map(String::from);
    let ideas = crate::ideas::list(ws).unwrap_or_default();
    let idea = match idea_id {
        Some(id) => ideas.iter().find(|i| i.id == id).cloned(),
        None => ideas.iter().rev().find(|i| i.exp.as_deref() == Some(exp)).cloned(),
    };
    match idea.filter(|i| !i.draft.test.trim().is_empty()) {
        Some(i) => {
            let (s, d) = crate::facts::decide(ws, exp, &i.draft.test);
            format!(
                "PRE-REGISTERED TEST of {}: \"{}\"\nHarness evaluation: {:?} — {}{}\n\n",
                i.id,
                crate::cards::cut_head(&i.draft.test.split_whitespace().collect::<Vec<_>>().join(" "), 300),
                s,
                crate::cards::cut_head(&d, 240),
                if s == crate::facts::TestStatus::Open { " Decide it in your notes." } else { "" }
            )
        }
        None => String::new(),
    }
}

/// The auditor's brief for one scored experiment.
pub fn auditor_brief(ws: &Ws, comp: &Comp, exp: &str, parent: Option<&str>) -> Result<String> {
    let card = crate::cards::render_file(&ws.cards_dir().join(format!("{exp}.json")), 3500);
    Ok(format!(
        "{goal}\n\n\
         AUDIT BRIEF ({exp})\n\
         Audit experiment `{exp}`. Its code is `{exp}/solution.py` (read-only for you; other experiments are\n\
         readable too). The harness result card (harness-computed scores, worker notes, cleaned log tail):\n{card}\n\n\
         {diff}\n\n{public}{prereg}{facts}\n\n\
         Check leakage, claims and outcome as your instructions say, then call `verdict_submit` once and stop.\n\
         Your task now: audit `{exp}`.",
        goal = goal_block(ws, comp)?,
        diff = solution_diff(ws, exp, parent),
        public = format!("{}{}", public_similarity_line(ws, exp), public_inputs_line(ws, exp)),
        prereg = format!("{}{}", crate::research::memory::card_for_exp(ws, exp).map(|c| format!("{c}\nCheck that the code implements this method as a single change and that the notes' claims match it.\n\n")).unwrap_or_default(), prereg_for_exp(ws, exp)),
        facts = format!("{}{}{}", crate::facts::brief_section(ws, &[], 10), crate::discussions::auditor_section(ws), crate::prior_work::rules_section(ws)),
    ))
}

/// Auditor line for an experiment whose kernels attached a public notebook's inputs (nbinputs.rs).
pub fn public_inputs_line(ws: &Ws, exp: &str) -> String {
    let Ok(m) = crate::step::load_meta(ws, exp) else { return String::new() };
    if m.public_inputs.is_empty() {
        return String::new();
    }
    format!(
        "PUBLIC INPUTS: its kernels attached {} (allowed by the user). Its score rests on that public work: check that none of them carries the competition's labels for our holdout units, and treat the gain as public work, not ours.\n\n",
        crate::nbinputs::labels(&m.public_inputs).join(", ")
    )
}

/// Auditor line for a candidate whose test predictions sit near a public submission.
pub fn public_similarity_line(ws: &Ws, exp: &str) -> String {
    match crate::family::analysis_of(ws, exp).ok().flatten().and_then(|a| a.twin) {
        Some(t) if t.class == "near" || t.class == "twin" => format!(
            "PUBLIC SIMILARITY ({}): its test predictions match public notebook `{}`'s submission at {:.4} ({} similarity). \
             Check whether the code re-implements that notebook (or blends its outputs) rather than our own pipeline; if it does, \
             say so in your notes and treat the gain as public work, not ours.\n\n",
            t.class, t.kref, t.sim, t.measure
        ),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comp() -> Comp {
        let real = crate::facts::tests::real_root().join("comp.json");
        std::fs::read_to_string(real).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| Comp {
            competition: "titanic".into(),
            id_col: "PassengerId".into(),
            target_cols: vec!["Survived".into()],
            holdout_frac: 0.2,
            n_folds: 5,
            ..Comp::default()
        })
    }

    fn with_real_sample(ws: &Ws) -> bool {
        let r = crate::facts::tests::real_root();
        let ok = r.join("work/_sample/train.csv").exists() && r.join("split/profile.json").exists();
        if ok {
            std::fs::create_dir_all(ws.sample_dir()).unwrap();
            for f in ["train.csv", "test.csv"] {
                std::fs::copy(r.join("work/_sample").join(f), ws.sample_dir().join(f)).unwrap();
            }
            std::fs::copy(r.join("split/profile.json"), ws.split_dir().join("profile.json")).unwrap();
            for e in ["e0004", "e0005"] {
                let src = r.join("work").join(e).join("solution.py");
                if src.exists() {
                    std::fs::create_dir_all(ws.exp_dir(e)).unwrap();
                    std::fs::copy(src, ws.exp_dir(e).join("solution.py")).unwrap();
                }
            }
        }
        ok
    }

    /// T1: every role's data card keeps the exclusions; the quoted dictionary goes to the
    /// strategist (and the fresh-eyes strategist) only, capped.
    #[test]
    fn data_card_has_exclusions_not_dictionary() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        let mut c = comp();
        assert_eq!(schema_lines(&ws, &c), "", "nothing to show: nothing added to the cached prompt");
        assert_eq!(dictionary_lines(&ws), "");
        c.exclude_features = vec![crate::model::Exclusion { column: "exit_code".into(), reason: "your answer: not known when predicting".into(), tag: "answer".into(), quote: String::new() }];
        let mut f = crate::onboard::Facts { competition: "titanic".into(), ..Default::default() };
        let dict: Vec<serde_json::Value> = (0..200).map(|i| serde_json::json!({"name": format!("col{i}"), "meaning": "a fairly long description of what this column measures", "page": "data"})).collect();
        f.set("data_dictionary", crate::onboard::Field::new(serde_json::json!(dict), crate::onboard::Tag::Fact, "pages"));
        crate::onboard::save_facts(&ws, &f).unwrap();
        let l = schema_lines(&ws, &c);
        assert!(l.contains("Excluded columns (removed before your code runs, everywhere): `exit_code`"), "{l}");
        assert!(!l.contains("Column meanings"), "{l}");
        let card = data_card(&ws, &c);
        assert!(card.contains("`exit_code`") && !card.contains("Column meanings"), "{card}");
        let dl = dictionary_lines(&ws);
        assert!(dl.contains("`col0`: a fairly long description") && dl.contains("more (`kaggle_read` the data page)"), "{dl}");
        assert!(dl.len() < DICTIONARY_CAP + 400, "capped: {}", dl.len());
        for role in ["experimenter", "auditor", "researcher"] {
            let p = system_prompt(&ws, &c, role);
            assert!(p.contains("`exit_code`"), "{role}: exclusions everywhere");
            assert!(!p.contains("Column meanings") && !p.contains("`col0`"), "{role}: no dictionary");
        }
        for role in ["strategist", "strategist_fresh"] {
            let p = system_prompt(&ws, &c, role);
            assert!(p.contains("`exit_code`") && p.contains("Column meanings (quoted from the competition pages)"), "{role}");
        }
    }

    /// T2: the user's directions are in the experimenter's system prompt too, byte-stable
    /// across spawns until the user edits them.
    #[test]
    fn directions_in_experimenter_prompt() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        let c = comp();
        assert!(!system_prompt(&ws, &c, "experimenter").contains("USER DIRECTIONS"));
        crate::directions::add(&ws, "Prefer simple, explainable features.", crate::model::DirClass::Preference, serde_json::json!({}), "kickoff").unwrap();
        for role in ["experimenter", "strategist", "auditor"] {
            let p = system_prompt(&ws, &c, role);
            assert!(p.contains("USER DIRECTIONS") && p.contains("Prefer simple, explainable features."), "{role}");
        }
        let e = system_prompt(&ws, &c, "experimenter");
        assert!(!e.contains("In verdict_submit add `directions`"), "the auditor's check line is the auditor's only");
        store::save_json(&ws.state_json(), &crate::model::State { champion: Some(crate::model::Champion { exp: "e0042".into(), holdout: 0.9, lb: None }), ..Default::default() }).unwrap();
        assert_eq!(e, system_prompt(&ws, &c, "experimenter"), "stable across spawns");
    }

    /// T3: every tombstone as a one-liner with its claim at most 80 characters; past 80 lines
    /// the older ones roll up by key.
    #[test]
    fn tombstones_one_line_capped() {
        let t0 = chrono::Utc::now();
        let mk = |i: usize, claim: &str| crate::model::Tombstone {
            id: format!("t{i:04}"),
            ts: t0 + chrono::Duration::seconds(i as i64),
            claim: claim.into(),
            reason: "a long reason that must not be shown in the one-liner at all".into(),
            evidence: vec![],
            source: "auditor".into(),
            retired: false,
            scope: None,
            family_key: None,
            refs: vec![],
        };
        assert_eq!(tombstone_lines(&[]), "TOMBSTONES: none.");
        let long = "target encoding of the ticket prefix with five folds and smoothing of twenty helps the gradient boosted trees a lot\nacross seeds";
        let few: Vec<_> = (1..=3).map(|i| mk(i, long)).collect();
        let s = tombstone_lines(&few);
        let lines: Vec<&str> = s.lines().skip(1).collect();
        assert_eq!(lines.len(), 3, "{s}");
        assert!(lines[0].starts_with("- t0003: "), "newest first: {s}");
        for l in &lines {
            let claim = l.split_once(": ").unwrap().1;
            assert!(claim.chars().count() <= TOMB_CLAIM_CHARS && claim.ends_with('…'), "{l}");
            assert!(!l.contains("reason"), "{l}");
        }
        // 100 tombstones: 80 lines, the 20 oldest rolled up by key.
        let many: Vec<_> = (1..=100).map(|i| mk(i, if i <= 15 { "ticket prefix encoding helps" } else if i <= 20 { "[x] cabin deck feature" } else { "other claim" })).collect();
        let s = tombstone_lines(&many);
        assert!(s.starts_with("TOMBSTONES (") && s.contains(") 100:"), "{s}");
        assert_eq!(s.lines().filter(|l| l.starts_with("- t0")).count(), TOMB_LINES_MAX, "{s}");
        assert!(s.contains("- t0100: other claim") && !s.contains("- t0020:"), "{s}");
        assert!(s.contains("Older (20), by key:\n- ticket prefix encoding: 15 tombstones\n- cabin deck feature: 5 tombstones"), "{s}");
    }

    /// T3: data, CV and transfer facts are kept before method facts when the brief is full.
    #[test]
    fn facts_ranked_data_before_method() {
        use crate::facts::{Fact, FactKind, FactStatus};
        let t0 = chrono::Utc::now();
        let mk = |i: i64, kind: FactKind| Fact {
            id: format!("f{i:03}"),
            ts: t0 + chrono::Duration::seconds(i),
            kind,
            key: format!("k{i}"),
            claim: format!("claim {i}"),
            value: serde_json::json!(1),
            evidence: vec![],
            status: FactStatus::Active,
            superseded_by: None,
            supersedes: None,
            source: "harness".into(),
            verified: String::new(),
            binding: None,
        };
        let fs = vec![mk(1, FactKind::Method), mk(2, FactKind::Method), mk(3, FactKind::Data), mk(4, FactKind::Transfer), mk(5, FactKind::Method), mk(6, FactKind::Cv)];
        let s = crate::facts::ranked_section(fs, 4);
        let ids: Vec<&str> = s.lines().skip(1).map(|l| l.split_whitespace().nth(1).unwrap()).collect();
        assert_eq!(ids, ["f003", "f006", "f004", "f005"], "{s}");
        assert!(s.contains(", 4 of 6"), "{s}");
    }

    #[test]
    fn data_card_and_env_from_real_profile() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        if !with_real_sample(&ws) {
            eprintln!("skip: no real titanic data");
            return;
        }
        let c = data_card(&ws, &comp());
        assert!(c.contains("train 891 (holdout 179 of them, hidden; 712 visible to fit), test 418"), "{c}");
        assert!(c.contains("Target `Survived`: 0: 549 (61.6%), 1: 342 (38.4%)"), "{c}");
        assert!(c.contains("Cabin object 147 [687/327]") && c.contains("Age float64 88 [177/86]"), "{c}");
        assert!(c.contains("PassengerId,Survived,Pclass,Name") && c.lines().filter(|l| l.starts_with("    ")).count() == 4, "{c}");
        let e = env_line();
        assert!(e.contains("Local checks:") && e.contains("Python 3.") && e.contains("Kaggle kernels"), "{e}");
        let s = stable_system_suffix(&ws, &comp(), "experimenter");
        assert!(s.contains("COMPETITION CONTRACT") && s.contains("DATA CARD") && s.contains("ENVIRONMENT"));
        assert!(!stable_system_suffix(&ws, &comp(), "auditor").contains("ENVIRONMENT"));
    }

    #[test]
    fn experimenter_brief_with_parent_copy_and_code_map() {
        let Some((_d, ws)) = crate::facts::tests::real_ws() else {
            eprintln!("skip: no real titanic workspace");
            return;
        };
        if !with_real_sample(&ws) {
            return;
        }
        let comp = comp();
        // Before the copy the brief points at the parent's file; after it, at the copy.
        let b0 = experimenter_brief(&ws, &comp, "e0006", "ablate the group key", Some("e0005")).unwrap();
        assert!(b0.contains("its code is at `e0005/solution.py`"), "{b0}");
        prepare_parent_copy(&ws, "e0006", "e0005").unwrap();
        assert!(same_file(&ws.exp_dir("e0005").join("solution.py"), &ws.exp_dir("e0006").join("solution.py")));
        let b = experimenter_brief(&ws, &comp, "e0006", "ablate the group key", Some("e0005")).unwrap();
        assert!(b.contains("`e0006/solution.py` already contains a copy of e0005's code"), "{b}");
        assert!(b.contains("Functions: ") && b.contains("fit(train, unlabeled) L"), "{b}");
        assert!(b.contains("Result card of e0005:\ne0005 scored | holdout 0.84358"), "{b}");
        assert!(!b.contains("SyntaxWarning") && !b.contains("NbConvertApp"));
        // Volatile only: the contract and the data card live in the system prompt.
        assert!(!b.contains("COMPETITION CONTRACT") && !b.contains("DATA CARD"));
        // The goal appears once (the hook no longer injects it at startup).
        assert_eq!(b.matches("GOAL BLOCK").count(), 1);
        assert!(!b.contains("REMINDER: GOAL"));
        // Never overwrite the worker's file.
        std::fs::write(ws.exp_dir("e0006").join("solution.py"), "changed").unwrap();
        prepare_parent_copy(&ws, "e0006", "e0005").unwrap();
        assert_eq!(std::fs::read_to_string(ws.exp_dir("e0006").join("solution.py")).unwrap(), "changed");
        assert!(prepare_parent_copy(&ws, "e0007", "e0042").is_err());
    }

    #[test]
    fn strategist_and_auditor_briefs_carry_state() {
        let Some((_d, ws)) = crate::facts::tests::real_ws() else {
            eprintln!("skip: no real titanic workspace");
            return;
        };
        let comp = comp();
        crate::facts::close_preregistered(&ws, "e0005").unwrap();
        let b = strategist_brief_mode(&ws, &comp, "test", "normal").unwrap();
        for want in ["LEDGER ROLLUP (", "By status: scored ", "Champions over time: e0001 0.79330 → e0004 0.84358", "QUEUED IDEAS", "i0004", "TOMBSTONES", "PRE-REGISTERED TESTS", "i0003 CONFIRMED by e0005", "CARD e0004:", "EARLIER READS"] {
            assert!(b.contains(want), "missing {want}:\n{b}");
        }
        assert!(b.contains("do not re-fetch it with ledger_query"));
        let a = auditor_brief(&ws, &comp, "e0005", Some("e0004")).unwrap();
        assert!(a.contains("e0005 scored | holdout 0.84358") && a.contains("acceptance reject P 0.500"), "{a}");
        assert!(a.contains("PRE-REGISTERED TEST (closed by the harness)") && a.contains("i0006 Confirmed"), "{a}");
        let fe = fresh_eyes_brief(&ws, &comp, "t").unwrap();
        assert!(!fe.contains("solution.py") && !fe.contains("i0004") && fe.contains("2 complete-pipeline bets"));
    }

    #[test]
    fn restart_brief_has_no_parent_code() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        let c = comp();
        // A champion with code and a frozen hklib module, a tombstone, a dictionary, a profile.
        std::fs::create_dir_all(ws.exp_dir("e0004")).unwrap();
        std::fs::write(ws.exp_dir("e0004").join("solution.py"), "import pandas as pd\ndef fit(train, unlabeled):\n    train['Title'] = 1\n    return None\ndef predict(m, X):\n    return 0\n").unwrap();
        store::save_json(&ws.state_json(), &crate::model::State { champion: Some(crate::model::Champion { exp: "e0004".into(), holdout: 0.84, lb: None }), ..Default::default() }).unwrap();
        crate::ideas::add_tombstone(&ws, "cabin deck one-hot adds nothing", "no holdout gain at 3 seeds", vec!["e0003".into()], "auditor").unwrap();
        let mut f = crate::onboard::Facts { competition: "titanic".into(), ..Default::default() };
        f.set("data_dictionary", crate::onboard::Field::new(serde_json::json!([{"name": "Pclass", "meaning": "ticket class", "page": "data"}]), crate::onboard::Tag::Fact, "pages"));
        crate::onboard::save_facts(&ws, &f).unwrap();
        store::save_json(&ws.split_dir().join("profile.json"), &serde_json::json!({"columns": [{"name": "Pclass"}, {"name": "Fare"}], "files": [{"name": "extra.csv", "bytes": 10}]})).unwrap();
        let b = restart_brief(&ws, &c, "e0009", "Restart from scratch").unwrap();
        for want in ["RESTART BRIEF (e0009)", "GOAL BLOCK", "TOMBSTONES", "cabin deck one-hot", "`Pclass`: ticket class", "UNTAPPED SIGNAL", "extra.csv", "the lint refuses hklib imports"] {
            assert!(b.contains(want), "missing {want}:\n{b}");
        }
        for bad in ["PARENT", "Code map", "Result card of", "COMPONENT LIBRARY", "e0004/solution.py"] {
            assert!(!b.contains(bad), "restart brief carries {bad}:\n{b}");
        }
        // The strategist brief carries the untapped-signal block too.
        let s = strategist_brief_mode(&ws, &c, "test", "normal").unwrap();
        assert!(s.contains("UNTAPPED SIGNAL") && s.contains("Columns no champion-lineage code names"), "{s}");
    }

    #[test]
    fn debug_message_cleans_noise() {
        let m = debug_message("e0001", "smoke", "ValueError: x", "/usr/lib/python3/dist-packages/a.py:1: SyntaxWarning: y\n  src\n[NbConvertApp] x\nTraceback\nValueError: x");
        assert!(!m.contains("SyntaxWarning") && !m.contains("NbConvertApp") && m.contains("Traceback"), "{m}");
    }

    /// Cache stability: a role's system prompt and MCP tool list are byte-identical across
    /// spawns for different experiments and changing state; tool descriptions carry no volatile values.
    #[test]
    fn system_prompt_and_tools_are_cache_stable() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        let _ = with_real_sample(&ws);
        let comp = comp();
        for role in ["experimenter", "strategist", "strategist_fresh", "auditor"] {
            let s1 = system_prompt(&ws, &comp, role);
            let t1 = serde_json::to_string(&crate::server::tool_defs(role)).unwrap();
            // State changes between spawns: a new champion, ledger rows, facts, an experiment dir.
            store::save_json(&ws.state_json(), &crate::model::State { champion: Some(crate::model::Champion { exp: "e0042".into(), holdout: 0.9, lb: Some(0.8) }), ..Default::default() }).unwrap();
            std::fs::create_dir_all(ws.exp_dir("e0042")).unwrap();
            let s2 = system_prompt(&ws, &comp, role);
            let t2 = serde_json::to_string(&crate::server::tool_defs(role)).unwrap();
            assert_eq!(s1, s2, "{role}: system prompt changed between spawns");
            assert_eq!(t1, t2, "{role}: tool list changed between spawns");
            for bad in ["e0042", "0.90000", "champion e0"] {
                assert!(!s2.contains(bad), "{role}: volatile value {bad} in the system prompt");
            }
            let digits = regex::Regex::new(r"e\d{4}[^}]").unwrap();
            for d in crate::server::tool_defs(role) {
                let desc = d["description"].as_str().unwrap();
                assert!(!digits.is_match(desc) || desc.contains("e.g. e0007"), "{role}: {desc}");
                assert!(!desc.contains("cached for"), "{role}: TTL in a description: {desc}");
            }
            std::fs::remove_file(ws.state_json()).unwrap();
        }
    }

    /// The goal block's public-notebook line follows the competition's policy (it said "ideas
    /// only" even when public notebooks were allowed as a base).
    #[test]
    fn goal_block_follows_public_code_policy() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "pc".into(), root: d.path().join("pc") };
        std::fs::create_dir_all(&ws.root).unwrap();
        update_state(&ws, |s| s.phase = "baseline".into()).unwrap();
        let mut c = comp();
        c.public_code_policy = Some(crate::model::PublicCodePolicy::IdeasOnly);
        assert!(goal_block(&ws, &c).unwrap().contains("Public notebooks are ideas only"));
        c.public_code_policy = Some(crate::model::PublicCodePolicy::EnsembleAllowed);
        let g = goal_block(&ws, &c).unwrap();
        assert!(g.contains("may be used as a base") && !g.contains("ideas only"), "{g}");
    }

    /// B4: champion promotions and other field updates race on state.json; with every writer
    /// going through `update_state`, none undoes another (no stale whole-state save).
    #[test]
    fn update_state_keeps_promotions_and_concurrent_field_updates() {
        let d = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "b4".into(), root: d.path().join("b4") };
        std::fs::create_dir_all(&ws.root).unwrap();
        update_state(&ws, |s| s.phase = "explore".into()).unwrap();
        const N: u32 = 40;
        let promoter = {
            let ws = ws.clone();
            std::thread::spawn(move || {
                for i in 1..=N {
                    update_state(&ws, |s| {
                        s.prev_champion = s.champion.take();
                        s.champion = Some(crate::model::Champion { exp: format!("e{i:04}"), holdout: 0.5 + f64::from(i) / 1000.0, lb: None });
                        s.champion_changed = true;
                        s.stall = 0;
                    })
                    .unwrap();
                }
            })
        };
        let others: Vec<_> = (0..4)
            .map(|_| {
                let ws = ws.clone();
                std::thread::spawn(move || {
                    for _ in 0..N {
                        update_state(&ws, |s| {
                            s.exps_since_strategist += 1;
                            s.frontier.updated = Some(chrono::Utc::now());
                        })
                        .unwrap();
                        // A reader in between never sees a torn file.
                        load_state(&ws).unwrap();
                    }
                })
            })
            .collect();
        promoter.join().unwrap();
        for h in others {
            h.join().unwrap();
        }
        let st = load_state(&ws).unwrap();
        assert_eq!(st.champion.as_ref().map(|c| c.exp.as_str()), Some("e0040"), "the last promotion survives");
        assert_eq!(st.prev_champion.as_ref().map(|c| c.exp.as_str()), Some("e0039"));
        assert_eq!(st.exps_since_strategist, 4 * N, "no counter update lost to a promotion");
        assert!(st.frontier.updated.is_some());
        assert_eq!(st.phase, "explore");
    }
}
