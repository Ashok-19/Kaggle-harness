//! The S1 step cycle and the split job.
//!
//! step: experimenter worker → lint → smoke kernel → full kernel → (debug by resuming the same
//! session on failure, bounded) → spot re-score → result card → ledger row → champion update.

use crate::accept;
use crate::context;
use crate::engine::{self, WorkerSpec};
use crate::kernel::{self, Mode, Split};
use crate::kjobs::{Accel, JobSpec, KStatus, Kaggle};
use crate::lint;
use crate::model::*;
use crate::ops;
use crate::paths::{self, Ws};
use crate::rescore;
use crate::server::{self, ServerCtx};
use crate::store;
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Debug rounds (resumes of the same session) per experiment.
const MAX_DEBUG_ROUNDS: u32 = 3;
/// Minimum relative gain for deterministic (exact-objective) scorers.
const MIN_REL_EFFECT: f64 = 1e-4;
const WORKER_TIMEOUT: Duration = Duration::from_secs(45 * 60);
const SMOKE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const FULL_TIMEOUT: Duration = Duration::from_secs(3 * 3600);

const EXPERIMENTER_TOOLS: &[&str] = &["Read", "Write", "Edit", "Bash", "Glob", "Grep"];
const EXPERIMENTER_MCP: &[&str] = &["goal_show", "plan_show", "ledger_query", "result_card", "experiment_submit"];

fn kernel_slug(ws: &Ws, slot: &str) -> String {
    format!("hk-{}-{}", ws.slug, slot)
}

fn record_job(ws: &Ws, exp: Option<&str>, kind: &str, kernel_ref: &str, status: &str, elapsed: Option<f64>, accel: Accel) -> Result<()> {
    store::append_jsonl(
        &ws.jobs(),
        &JobRecord {
            ts: now(),
            exp: exp.map(String::from),
            kind: kind.into(),
            kernel_ref: kernel_ref.into(),
            status: status.into(),
            elapsed_s: elapsed,
            accel: format!("{accel:?}"),
        },
    )
}

pub fn load_split(ws: &Ws) -> Result<Split> {
    let p = ws.split_dir().join("split.json");
    if !p.exists() {
        bail!("no split yet: run `hk split {}` first", ws.slug);
    }
    store::load_json(&p)
}

/// Run the harness-owned split kernel and install split/ and work/_sample/.
pub async fn split(ws: &Ws) -> Result<()> {
    let comp = ops::load_comp(ws)?;
    if !comp.approved {
        bail!("the mission gate is not approved yet (`hk gate list {}`)", ws.slug);
    }
    let kg = Kaggle::new()?;
    let code = kernel::assemble_split(&comp)?;
    let spec = JobSpec {
        slug: kernel_slug(ws, "split"),
        title: kernel_slug(ws, "split"),
        code,
        competition_sources: vec![comp.competition.clone()],
        dataset_sources: vec![],
        kernel_sources: vec![],
        accel: Accel::Cpu,
        internet: false,
        docker_image: None,
    };
    let job_dir = ws.jobs_dir().join("split");
    let build = job_dir.join("build");
    let out = job_dir.join("out");
    paths::ensure_dir(&build)?;
    paths::ensure_dir(&out)?;
    let allow = ["hk_split.json", "hk_holdout_labels.csv", "hk_sample_train.csv", "hk_sample_test.csv"];
    println!("pushing split kernel {} ...", spec.slug);
    let o = kg.run(&spec, &build, &out, SMOKE_TIMEOUT, &allow).await?;
    record_job(ws, None, "split", &o.kernel_ref, &format!("{:?}", o.status), Some(o.elapsed_s), Accel::Cpu)?;
    std::fs::write(ws.raw_dir().join("split.log"), store::tail(&o.log_text, 200_000))?;
    if o.status != KStatus::Complete {
        bail!("split kernel ended {:?}:\n{}", o.status, o.log_tail);
    }
    for f in allow {
        if !out.join(f).exists() {
            bail!("split kernel did not produce {f}:\n{}", o.log_tail);
        }
    }
    let split_bytes = std::fs::read(out.join("hk_split.json"))?;
    let split: Split = serde_json::from_slice(&split_bytes).context("parse hk_split.json")?;
    let sd = ws.split_dir();
    std::fs::write(sd.join("split.json"), &split_bytes)?;
    std::fs::copy(out.join("hk_holdout_labels.csv"), sd.join("holdout_labels.csv"))?;
    if let Some(p) = kernel::parse_profile(&o.log_text) {
        store::save_json(&sd.join("profile.json"), &p)?;
    }
    install_sample(ws, &comp, &split, &out)?;
    let sha = store::sha256_hex(&split_bytes);
    let mut st = context::load_state(ws)?;
    st.split_sha = Some(sha.clone());
    if st.phase == "onboard" {
        st.phase = "explore".into();
    }
    store::save_json(&ws.state_json(), &st)?;
    ops::event(ws, "split_done", json!({"sha": sha, "holdout": split.holdout_ids.len(), "folds_rows": split.folds.len()}))?;
    println!(
        "split installed: {} holdout ids, {} fold rows, sha {}",
        split.holdout_ids.len(),
        split.folds.len(),
        &sha[..12]
    );
    Ok(())
}

fn install_sample(ws: &Ws, comp: &Comp, split: &Split, out: &Path) -> Result<()> {
    let sd = ws.sample_dir();
    paths::ensure_dir(&sd)?;
    std::fs::copy(out.join("hk_sample_train.csv"), sd.join("train.csv"))?;
    std::fs::copy(out.join("hk_sample_test.csv"), sd.join("test.csv"))?;
    std::fs::write(sd.join("hk.py"), kernel::KIT_SRC)?;
    std::fs::write(sd.join("run_local.py"), kernel::RUN_LOCAL)?;
    std::fs::write(sd.join("hk_config.json"), kernel::local_config_json(comp, split))?;
    Ok(())
}

pub fn next_exp_id(ws: &Ws) -> Result<String> {
    let mut st = context::load_state(ws)?;
    st.next_exp_seq += 1;
    let id = format!("e{:04}", st.next_exp_seq);
    store::save_json(&ws.state_json(), &st)?;
    Ok(id)
}

pub fn worker_spec(ws: &Ws, comp: &Comp, exp: &str, prompt: String, socket: &Path, round: u32) -> Result<WorkerSpec> {
    let home = paths::home_dir();
    let rc = &comp.roles.experimenter;
    Ok(WorkerSpec {
        role: "experimenter".into(),
        model: rc.model.clone(),
        effort: rc.effort.clone(),
        system_prompt: context::EXPERIMENTER_SYSTEM.to_string(),
        prompt,
        tools: EXPERIMENTER_TOOLS.iter().map(|s| s.to_string()).collect(),
        mcp_tools: EXPERIMENTER_MCP.iter().map(|s| s.to_string()).collect(),
        max_turns: rc.max_turns,
        cwd: ws.work_dir(),
        // S1: the whole work/ dir is writable (the brief confines writes to <exp>/); the
        // harness keeps its own copy of every pushed script under jobs/.
        writable: vec![ws.work_dir()],
        readonly: vec![],
        hidden: vec![paths::hk_home(), home.join(".kaggle")],
        socket: socket.to_path_buf(),
        resume: None,
        run_dir: ws.runs_dir().join(exp).join(format!("r{round}")),
        timeout: WORKER_TIMEOUT,
        hook_exe: std::env::current_exe()?,
        limits: None,
    })
}

struct KernelRun {
    ok: bool,
    result: Option<kernel::HkResult>,
    error: String,
    log_tail: String,
    log_text: String,
    kernel_ref: String,
    out_dir: PathBuf,
}

async fn run_kernel(ws: &Ws, comp: &Comp, kg: &Kaggle, split: &Split, exp: &str, mode: Mode, solution: &str) -> Result<KernelRun> {
    let slot = match mode {
        Mode::Smoke => "smoke",
        Mode::Full => "full",
    };
    let code = kernel::assemble_experiment(comp, split, exp, mode, solution)?;
    let spec = JobSpec {
        slug: kernel_slug(ws, slot),
        title: kernel_slug(ws, slot),
        code,
        competition_sources: vec![comp.competition.clone()],
        dataset_sources: vec![],
        kernel_sources: vec![],
        accel: Accel::Cpu,
        internet: false,
        docker_image: None,
    };
    let job_dir = ws.jobs_dir().join(exp).join(slot);
    let build = job_dir.join("build");
    let out = job_dir.join("out");
    paths::ensure_dir(&build)?;
    paths::ensure_dir(&out)?;
    let allow: &[&str] = match mode {
        Mode::Smoke => &["hk_holdout_preds.csv"],
        Mode::Full => &["hk_holdout_preds.csv", "submission.csv"],
    };
    let timeout = if mode == Mode::Smoke { SMOKE_TIMEOUT } else { FULL_TIMEOUT };
    println!("  {exp}: {slot} kernel pushing ...");
    let o = kg.run(&spec, &build, &out, timeout, allow).await?;
    record_job(ws, Some(exp), slot, &o.kernel_ref, &format!("{:?}", o.status), Some(o.elapsed_s), Accel::Cpu)?;
    std::fs::write(job_dir.join("log.txt"), store::tail(&o.log_text, 200_000))?;
    let result = kernel::parse_result(&o.log_text);
    let (ok, error) = match (&o.status, &result) {
        (KStatus::Complete, Some(r)) if r.ok => (true, String::new()),
        (_, Some(r)) if !r.ok => (false, r.error.clone().unwrap_or_else(|| "score cell reported failure".into())),
        (KStatus::Complete, None) => (false, "kernel completed but printed no HK_RESULT line".into()),
        (s, _) => (false, format!("kernel ended with status {s:?}")),
    };
    println!(
        "  {exp}: {slot} {} ({:.0}s){}",
        if ok { "ok" } else { "FAILED" },
        o.elapsed_s,
        result.as_ref().and_then(|r| r.holdout_score).map(|s| format!(" holdout {s:.5}")).unwrap_or_default()
    );
    Ok(KernelRun { ok, result, error, log_tail: o.log_tail, log_text: o.log_text, kernel_ref: o.kernel_ref, out_dir: out })
}

fn hk_reports(log: &str) -> Vec<serde_json::Value> {
    log.lines()
        .filter_map(|l| l.find("HK_REPORT ").map(|i| &l[i + 10..]))
        .filter_map(|j| serde_json::from_str(j).ok())
        .take(20)
        .collect()
}

/// One experiment, end to end.
pub async fn step(ws: &Ws, idea: &str, parent: Option<&str>) -> Result<LedgerRow> {
    let comp = ops::load_comp(ws)?;
    if !comp.approved {
        bail!("the mission gate is not approved yet");
    }
    let split = load_split(ws)?;
    if let Some(p) = parent {
        if !ws.exp_dir(p).join("solution.py").exists() {
            bail!("parent {p} has no solution.py");
        }
    }
    let kg = Kaggle::new()?;
    let exp = next_exp_id(ws)?;
    paths::ensure_dir(&ws.exp_dir(&exp))?;
    ops::event(ws, "step_start", json!({"exp": exp, "idea": idea, "parent": parent}))?;
    println!("{exp}: {idea}");

    let rt = paths::runtime_dir();
    paths::ensure_dir(&rt)?;
    let socket = rt.join(format!("{}-{exp}.sock", ws.slug));
    let ctx = Arc::new(ServerCtx::new(ws.clone(), comp.clone(), "experimenter", &exp));
    let server_handle = server::serve(socket.clone(), ctx.clone()).await?;

    let result = step_inner(ws, &comp, &kg, &split, &exp, idea, parent, &socket, &ctx).await;
    server_handle.abort();
    let _ = std::fs::remove_file(&socket);
    let row = result?;
    store::append_jsonl(&ws.ledger(), &row)?;
    ops::event(ws, "step_done", json!({"exp": row.exp, "status": row.status, "holdout": row.holdout, "champion": row.champion}))?;
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
async fn step_inner(
    ws: &Ws,
    comp: &Comp,
    kg: &Kaggle,
    split: &Split,
    exp: &str,
    idea: &str,
    parent: Option<&str>,
    socket: &Path,
    ctx: &Arc<ServerCtx>,
) -> Result<LedgerRow> {
    let mut usage = Usage::default();
    let mut round: u32 = 0;
    let mut session: Option<String> = None;
    let mut prompt = context::experimenter_brief(ws, comp, exp, idea, parent)?;
    let mut smoke_score = None;
    let base_row = |status: ExpStatus, failure: Option<String>, usage: &Usage, round: u32| LedgerRow {
        exp: exp.to_string(),
        ts: now(),
        idea: idea.to_string(),
        parent: parent.map(String::from),
        status,
        holdout: None,
        pred_hash: None,
        runtime_s: None,
        kernel_ref: None,
        failure,
        notes: String::new(),
        usage: usage.clone(),
        debug_rounds: round,
        spot_check: None,
        banked: false,
        champion: false,
        kit_sha: Some(kernel::kit_sha()),
    };

    loop {
        // 1. Worker (new session, or resume of the same session to debug).
        let mut spec = worker_spec(ws, comp, exp, prompt.clone(), socket, round)?;
        spec.resume = session.clone();
        println!("  {exp}: experimenter round {round} ({} / {})", spec.model, spec.effort);
        let wo = engine::run_worker(&spec).await?;
        usage.add(&wo.usage);
        if let Some(rl) = &wo.rate_limit {
            ops::event(ws, "rate_limit", serde_json::to_value(rl)?)?;
        }
        if let Some(v) = &wo.init_violation {
            ops::event(ws, "init_violation", json!({"exp": exp, "violation": v}))?;
            return Ok(base_row(ExpStatus::WorkerFailed, Some(format!("fail-closed init check: {v}")), &usage, round));
        }
        if !wo.session_id.is_empty() {
            session = Some(wo.session_id.clone());
        }
        let notes = ctx.submitted.lock().unwrap().take();
        let Some(notes) = notes else {
            if round < MAX_DEBUG_ROUNDS && session.is_some() && wo.subtype != "timeout" {
                round += 1;
                prompt = format!(
                    "You stopped without an accepted `experiment_submit` for `{exp}`. Last result: {}\n\
                     Finish `{exp}/solution.py`, check it locally, and call `experiment_submit`.",
                    store::tail(&wo.result_text, 1500)
                );
                continue;
            }
            return Ok(base_row(
                ExpStatus::WorkerFailed,
                Some(format!("worker ended ({}) without an accepted submit: {}", wo.subtype, store::tail(&wo.result_text, 500))),
                &usage,
                round,
            ));
        };

        // 2. Harness-side lint (the server already linted; re-check the file as it is now).
        let sol_path = ws.exp_dir(exp).join("solution.py");
        let lr = lint::lint_solution(&sol_path);
        if !lr.ok {
            if round < MAX_DEBUG_ROUNDS && session.is_some() {
                round += 1;
                prompt = format!("Lint failed after submit:\n- {}\nFix and resubmit.", lr.problems.join("\n- "));
                continue;
            }
            let mut r = base_row(ExpStatus::LintFailed, Some(lr.problems.join("; ")), &usage, round);
            r.notes = notes;
            return Ok(r);
        }
        let solution = std::fs::read_to_string(&sol_path)?;

        // 3. Smoke, then full. A failure resumes the worker with the log tail.
        let mut failed: Option<(Mode, KernelRun)> = None;
        let mut full: Option<KernelRun> = None;
        for mode in [Mode::Smoke, Mode::Full] {
            let kr = run_kernel(ws, comp, kg, split, exp, mode, &solution).await?;
            if !kr.ok {
                failed = Some((mode, kr));
                break;
            }
            if mode == Mode::Smoke {
                smoke_score = kr.result.as_ref().and_then(|r| r.holdout_score);
            } else {
                full = Some(kr);
            }
        }
        if let Some((mode, kr)) = failed {
            let stage = if mode == Mode::Smoke { "smoke" } else { "full" };
            if round < MAX_DEBUG_ROUNDS && session.is_some() {
                round += 1;
                prompt = context::debug_message(exp, stage, &kr.error, &kr.log_tail);
                continue;
            }
            let status = if mode == Mode::Smoke { ExpStatus::SmokeFailed } else { ExpStatus::RunFailed };
            let mut r = base_row(status, Some(store::tail(&kr.error, 800)), &usage, round);
            r.kernel_ref = Some(kr.kernel_ref);
            r.notes = notes;
            return Ok(r);
        }
        let kr = full.expect("full run present when nothing failed");
        let res = kr.result.clone().expect("ok implies result");
        let holdout = res.holdout_score.context("HK_RESULT without holdout_score")?;
        return finish(ws, comp, exp, idea, parent, notes, usage, round, kr, res, holdout, smoke_score);
    }
}

#[allow(clippy::too_many_arguments)]
fn finish(
    ws: &Ws,
    comp: &Comp,
    exp: &str,
    idea: &str,
    parent: Option<&str>,
    notes: String,
    usage: Usage,
    round: u32,
    kr: KernelRun,
    res: kernel::HkResult,
    holdout: f64,
    smoke_score: Option<f64>,
) -> Result<LedgerRow> {
    let mut st = context::load_state(ws)?;
    let champ = st.champion.clone();
    let gain = champ.as_ref().map(|c| comp.direction.gain(holdout, c.holdout));

    // Spot check: always for champion candidates (S1 also checks every scored run: it is cheap).
    let preds = kr.out_dir.join("hk_holdout_preds.csv");
    let labels = ws.split_dir().join("holdout_labels.csv");
    let (spot_ok, spot_note) = match (preds.exists(), labels.exists()) {
        (true, true) => {
            let bytes = std::fs::read(&preds)?;
            let hash_ok = res.pred_hash.as_deref() == Some(store::sha256_hex(&bytes).as_str());
            match rescore::rescore(&comp.metric, &comp.id_col, &comp.target_cols, &preds, &labels) {
                Ok(local) => {
                    let tol = 1e-6_f64.max(holdout.abs() * 1e-6);
                    let ok = hash_ok && (local - holdout).abs() <= tol;
                    (Some(ok), format!("local {local:.6} vs kernel {holdout:.6}, hash {}", if hash_ok { "ok" } else { "MISMATCH" }))
                }
                Err(e) => (None, format!("re-score unavailable: {e}")),
            }
        }
        _ => (None, "holdout preds or labels missing".into()),
    };
    if spot_ok == Some(false) {
        ops::event(ws, "spot_check_failed", json!({"exp": exp, "detail": spot_note}))?;
    }
    let status = if spot_ok == Some(false) { ExpStatus::ScoreMismatch } else { ExpStatus::Scored };
    let banked = status == ExpStatus::Scored && gain.map(|g| g >= 0.0).unwrap_or(true);

    // Acceptance rule (§8.3): paired bootstrap on holdout rows, or relative gain for
    // deterministic scorers. The first scored run becomes champion.
    let acceptance = match (&champ, status) {
        (_, s) if s != ExpStatus::Scored => None,
        (None, _) => None,
        (Some(c), _) => Some(match comp.scorer {
            ScorerType::Holdout => {
                let champ_preds = ws.jobs_dir().join(&c.exp).join("full").join("out").join("hk_holdout_preds.csv");
                match accept::paired_bootstrap(
                    &comp.metric,
                    &comp.id_col,
                    &comp.target_cols,
                    &preds,
                    &champ_preds,
                    &labels,
                    comp.direction,
                    context::MIN_EFFECT,
                    accept::MIN_P_BETTER,
                    accept::BOOTSTRAP_B,
                    comp.seed,
                ) {
                    Ok(a) => a,
                    Err(e) => {
                        let g = comp.direction.gain(holdout, c.holdout);
                        accept::Acceptance {
                            accept: false,
                            gain: g,
                            p_better: f64::NAN,
                            ci_low: g,
                            ci_high: g,
                            detail: format!("bootstrap unavailable ({e}); not promoted"),
                        }
                    }
                }
            }
            _ => accept::deterministic(holdout, c.holdout, comp.direction, MIN_REL_EFFECT),
        }),
    };
    let is_champion = status == ExpStatus::Scored
        && spot_ok != Some(false)
        && match &acceptance {
            None => champ.is_none(),
            Some(a) => a.accept,
        };
    if is_champion {
        st.prev_champion = st.champion.clone();
        st.champion = Some(Champion { exp: exp.into(), holdout, lb: None });
        st.champion_changed = true;
        st.stall = 0;
    } else if status == ExpStatus::Scored {
        st.stall += 1;
    }
    store::save_json(&ws.state_json(), &st)?;

    let card = json!({
        "exp": exp,
        "idea": idea,
        "parent": parent,
        "status": status,
        "holdout": holdout,
        "smoke_holdout": smoke_score,
        "gain_vs_champion": gain,
        "acceptance": acceptance.as_ref().map(|a| json!({"accept": a.accept, "p_better": a.p_better, "ci": [a.ci_low, a.ci_high], "detail": a.detail})),
        "previous_champion": champ.as_ref().map(|c| &c.exp),
        "champion": is_champion,
        "banked": banked,
        "spot_check": spot_note,
        "runtime_s": res.runtime_s,
        "n_holdout": res.n_holdout,
        "n_test": res.n_test,
        "reports": hk_reports(&kr.log_text),
        "worker_notes": store::tail(&notes, 2000),
        "debug_rounds": round,
        "log_tail": store::tail(&kr.log_tail, 1500),
    });
    store::save_json(&ws.cards_dir().join(format!("{exp}.json")), &card)?;
    println!(
        "  {exp}: holdout {holdout:.5}{}{} — spot check: {spot_note}",
        gain.map(|g| format!(" (gain {g:+.5})")).unwrap_or_default(),
        if is_champion { " NEW CHAMPION" } else { "" }
    );
    Ok(LedgerRow {
        exp: exp.into(),
        ts: now(),
        idea: idea.into(),
        parent: parent.map(String::from),
        status,
        holdout: Some(holdout),
        pred_hash: res.pred_hash,
        runtime_s: res.runtime_s,
        kernel_ref: Some(kr.kernel_ref),
        failure: None,
        notes,
        usage,
        debug_rounds: round,
        spot_check: spot_ok,
        banked,
        champion: is_champion,
        kit_sha: res.kit_sha,
    })
}

/// Re-run an existing solution unchanged (no worker) as a new experiment: used after kit or
/// score-cell fixes, and for reproducibility checks.
pub async fn rerun(ws: &Ws, src: &str, reason: &str) -> Result<LedgerRow> {
    let comp = ops::load_comp(ws)?;
    let split = load_split(ws)?;
    let src_sol = ws.exp_dir(src).join("solution.py");
    if !src_sol.exists() {
        bail!("{src} has no solution.py");
    }
    let lr = lint::lint_solution(&src_sol);
    if !lr.ok {
        bail!("{src} fails lint: {}", lr.problems.join("; "));
    }
    let kg = Kaggle::new()?;
    let exp = next_exp_id(ws)?;
    paths::ensure_dir(&ws.exp_dir(&exp))?;
    std::fs::copy(&src_sol, ws.exp_dir(&exp).join("solution.py"))?;
    let solution = std::fs::read_to_string(&src_sol)?;
    let idea = format!("rerun of {src}: {reason}");
    ops::event(ws, "rerun_start", json!({"exp": exp, "src": src, "reason": reason}))?;
    println!("{exp}: {idea}");
    let mut smoke_score = None;
    let mut row = None;
    for mode in [Mode::Smoke, Mode::Full] {
        let kr = run_kernel(ws, &comp, &kg, &split, &exp, mode, &solution).await?;
        if !kr.ok {
            let status = if mode == Mode::Smoke { ExpStatus::SmokeFailed } else { ExpStatus::RunFailed };
            row = Some(LedgerRow {
                exp: exp.clone(),
                ts: now(),
                idea: idea.clone(),
                parent: Some(src.into()),
                status,
                holdout: None,
                pred_hash: None,
                runtime_s: None,
                kernel_ref: Some(kr.kernel_ref),
                failure: Some(store::tail(&kr.error, 800)),
                notes: String::new(),
                usage: Usage::default(),
                debug_rounds: 0,
                spot_check: None,
                banked: false,
                champion: false,
                kit_sha: Some(kernel::kit_sha()),
            });
            break;
        }
        if mode == Mode::Smoke {
            smoke_score = kr.result.as_ref().and_then(|r| r.holdout_score);
        } else {
            let res = kr.result.clone().expect("ok implies result");
            let holdout = res.holdout_score.context("HK_RESULT without holdout_score")?;
            let notes = format!("harness rerun of {src} ({reason}); code unchanged");
            row = Some(finish(ws, &comp, &exp, &idea, Some(src), notes, Usage::default(), 0, kr, res, holdout, smoke_score)?);
        }
    }
    let row = row.expect("loop sets row");
    store::append_jsonl(&ws.ledger(), &row)?;
    ops::event(ws, "step_done", json!({"exp": row.exp, "status": row.status, "holdout": row.holdout, "champion": row.champion}))?;
    Ok(row)
}
