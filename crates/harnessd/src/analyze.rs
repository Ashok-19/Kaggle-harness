//! `kaggle_analyze` (docs/persistence.md): a worker runs an analysis script in a Kaggle CPU
//! kernel and reads its output in the same session. This is the "Step 1" tool: a census or
//! measurement that needs more than a light local check. Nothing heavy runs locally.
//!
//! Exact-objective competitions: the script is wrapped as a build with the task champion attached
//! (`hk.champion_path(task)`), so the kernel has the same sources, checks
//! (`check_build_sources`) and privacy as a build kernel.
//!
//! Holdout and adapter competitions: label isolation (isolate.rs). The competition is never
//! mounted; the harness data kernel's output is (fit rows with labels, the holdout's features
//! without targets, test), at `DATA_DIR`. The experiment's declared public inputs are attached
//! only once their leak scan came back clean under the current split (leakscan::clean_inputs):
//! an analysis prints what it reads, so after-the-fact masking can't cover it.
//!
//! The call waits up to `wait_min` minutes and returns the end of the log; a longer run returns
//! a handle to call again with. One Kaggle session always stays free for builds and runs.

use crate::server::ServerCtx;
use crate::store;
use serde_json::{json, Value};
use std::time::Duration;

/// Wait inside one call, at most (the schema's maximum and default; the run's MCP_TOOL_TIMEOUT
/// covers it). A longer run returns a handle to call again with.
pub const MAX_WAIT_MIN: u64 = 25;
pub const DEFAULT_WAIT_MIN: u64 = 20;
/// Kernel time limit of an analysis: Kaggle's whole CPU session, like a full run.
pub const KERNEL_TIMEOUT: Duration = Duration::from_secs(crate::kernel::FULL_TIMEOUT_S);
/// Output returned to the worker (the end of the log).
pub const OUT_CHARS: usize = 30_000;
const SCRIPT_MAX: usize = 200_000;

/// The analysis script as a solution whose `build()` runs it. Pure.
pub fn wrap(script: &str) -> String {
    format!(
        "_HK_ANALYSIS = {}\n\n\ndef build(out_dir, tasks=None):\n    g = {{\"__name__\": \"__main__\", \"OUT_DIR\": out_dir}}\n    exec(compile(_HK_ANALYSIS, \"analysis.py\", \"exec\"), g)\n",
        py_str(script)
    )
}

/// A Python string literal for any text (JSON strings are valid Python literals). Pure.
fn py_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// The end of a kernel log without HK_RESULT JSON lines (they are harness plumbing). Pure.
pub fn tail_for_worker(log: &str) -> String {
    let kept: String = log.lines().filter(|l| !l.starts_with("HK_RESULT ")).collect::<Vec<_>>().join("\n");
    store::tail(&kept, OUT_CHARS)
}

/// Does this competition have an analysis kernel? Exact-objective (champion attached), holdout
/// and adapter (label-free data kernel). Pure.
pub fn available(comp: &crate::model::Comp) -> bool {
    crate::objective::is_objective(comp) || isolated(comp)
}

fn isolated(comp: &crate::model::Comp) -> bool {
    matches!(comp.scorer, crate::model::ScorerType::Holdout | crate::model::ScorerType::Adapter)
}

/// The analysis script as a plain kernel script on the label-free data: `DATA_DIR` (also env
/// HK_DATA_DIR) is the data kernel's mount, taken from its ref, never searched for (a public
/// input could carry a look-alike). Pure.
pub fn wrap_isolated(script: &str, data_mounts: &[String]) -> String {
    format!(
        "import os\n_HK_CANDS = {cands}\nDATA_DIR = next((p for p in _HK_CANDS if os.path.isdir(p)), None)\nif DATA_DIR is None:\n    raise SystemExit(\"hk: the label-free data kernel output is not mounted (looked in %s)\" % _HK_CANDS)\nos.environ[\"HK_DATA_DIR\"] = DATA_DIR\nos.makedirs(\"/kaggle/working\", exist_ok=True)\nos.chdir(\"/kaggle/working\")\nprint(\"hk: DATA_DIR =\", DATA_DIR, sorted(os.listdir(DATA_DIR))[:50], flush=True)\n_HK_ANALYSIS = {src}\nexec(compile(_HK_ANALYSIS, \"analysis.py\", \"exec\"), {{\"__name__\": \"__main__\", \"DATA_DIR\": DATA_DIR, \"OUT_DIR\": \"/kaggle/working\"}})\n",
        cands = serde_json::to_string(data_mounts).unwrap_or_else(|_| "[]".into()),
        src = py_str(script)
    )
}

pub async fn kaggle_analyze(ctx: &ServerCtx, args: &Value) -> (bool, String) {
    match run(ctx, args).await {
        Ok(r) => r,
        Err(e) => (false, format!("kaggle_analyze failed: {}", store::tail(&format!("{e:#}"), 600))),
    }
}

async fn run(ctx: &ServerCtx, args: &Value) -> anyhow::Result<(bool, String)> {
    if !available(&ctx.comp) {
        return Ok((false, "kaggle_analyze has no safe kernel for this competition type (it runs on exact-objective, holdout and adapter competitions)".into()));
    }
    let wait = args.get("wait_min").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_WAIT_MIN).clamp(1, MAX_WAIT_MIN);
    let kg = crate::kjobs::Kaggle::new()?;
    let (kref, note) = match args.get("handle").and_then(|v| v.as_str()) {
        Some(h) => {
            let prefix = format!("{}/hk-{}-{}-an", kg.username(), ctx.ws.slug, ctx.exp);
            if !valid_handle(h, &prefix) {
                return Ok((false, format!("unknown handle: this experiment's analyses look like {prefix}<n>")));
            }
            (h.to_string(), String::new())
        }
        None => match push(ctx, &kg, args).await? {
            Pushed::Kernel(k, note) => (k, note),
            Pushed::NoSlot(why) => return Ok((false, format!("not started: {why}. Try again in a few minutes, or work on something light meanwhile."))),
        },
    };
    match wait_and_read(ctx, &kg, &kref, wait).await {
        Ok((ok, text)) => Ok((ok, format!("{note}{text}"))),
        // Every reply after a push names the handle (never push the same analysis twice).
        Err(e) => Ok((false, format!("{note}error while waiting on {kref}: {}. Call again with handle=\"{kref}\".", store::tail(&format!("{e:#}"), 400)))),
    }
}

/// `<prefix><digits>` exactly. Pure.
pub fn valid_handle(h: &str, prefix: &str) -> bool {
    h.strip_prefix(prefix).map(|n| !n.is_empty() && n.len() <= 4 && n.chars().all(|c| c.is_ascii_digit())).unwrap_or(false)
}

enum Pushed {
    Kernel(String, String),
    NoSlot(String),
}

async fn wait_and_read(ctx: &ServerCtx, kg: &crate::kjobs::Kaggle, kref: &str, wait: u64) -> anyhow::Result<(bool, String)> {
    let kref = kref.to_string();
    // Wait for it (inside the worker's background task; the daemon tick never waits here).
    let t0 = std::time::Instant::now();
    loop {
        match kg.status(&kref).await {
            Ok(s) if s.is_terminal() => break,
            Ok(crate::kjobs::KStatus::Unknown(t)) => return Ok((false, format!("analysis kernel {kref} not found: {t}"))),
            _ => {}
        }
        if t0.elapsed() >= Duration::from_secs(wait * 60) {
            return Ok((true, format!("still running after {wait} min. Call kaggle_analyze again with handle=\"{kref}\" to keep waiting (or do something else meanwhile).")));
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
    let slug = kref.rsplit('/').next().unwrap_or("an").to_string();
    let out = ctx.ws.jobs_dir().join(&ctx.exp).join("analysis").join(&slug).join("out");
    let _ = std::fs::remove_dir_all(&out);
    let jo = kg.collect(&kref, &out, KERNEL_TIMEOUT, &[]).await?;
    store::append_jsonl(&ctx.ws.jobs(), &crate::model::JobRecord { ts: chrono::Utc::now(), exp: Some(ctx.exp.clone()), kind: "analysis".into(), kernel_ref: kref.clone(), status: format!("{:?}", jo.status), elapsed_s: Some(jo.elapsed_s), accel: "Cpu".into() })?;
    let key = format!("_analysis/{}/{slug}", ctx.exp);
    store::append_jsonl(&crate::step::pending_path(&ctx.ws), &crate::model::PendingRec { ts: chrono::Utc::now(), exp: key, mode: "analysis".into(), kernel_ref: kref.clone(), idea_id: None, status: crate::model::PendingStatus::Done, ok: Some(true), score: None, note: None, accel: None, timeout_s: None })?;
    let body = tail_for_worker(&jo.log_text);
    Ok((true, format!("analysis {kref} ended {:?} after {:.0} s. End of its output:\n{body}", jo.status, jo.elapsed_s)))
}

async fn push(ctx: &ServerCtx, kg: &crate::kjobs::Kaggle, args: &Value) -> anyhow::Result<Pushed> {
    let rel = args.get("script").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if rel.is_empty() || rel.contains("..") || rel.starts_with('/') || !rel.ends_with(".py") {
        anyhow::bail!("`script` must be a .py path inside your experiment folder, e.g. {}/census.py", ctx.exp);
    }
    // Never through a symlink: the harness runs outside the sandbox.
    let script = crate::paths::read_worker_file(&ctx.ws, &ctx.exp, &ctx.ws.work_dir().join(&rel), SCRIPT_MAX as u64).map_err(|e| anyhow::anyhow!("read {rel}: {e:#}"))?;
    let meta = crate::step::load_meta(&ctx.ws, &ctx.exp)?;
    let objective = crate::objective::is_objective(&ctx.comp);
    let task = args.get("task").and_then(|v| v.as_str()).map(String::from).or_else(|| meta.obj.as_ref().map(|o| o.task.clone())).unwrap_or_default();
    if objective {
        let o = crate::objective::cfg(&ctx.comp)?;
        if !o.tasks.contains(&task) {
            anyhow::bail!("unknown task {task:?} (tasks: {})", o.tasks.join(", "));
        }
    }
    // Holdout and adapter: the label-free data kernel of the current split must be ready (the
    // daemon builds it; this call never does, so it can't race the tick).
    let data = if objective {
        None
    } else {
        let split = crate::step::load_split(&ctx.ws)?;
        let sha = crate::isolate::split_sha(&split);
        match crate::isolate::load(&ctx.ws).filter(|d| d.split_sha == sha && d.status == "ready") {
            Some(d) => Some(d.kref),
            None => return Ok(Pushed::NoSlot("the label-free data kernel for the current split is not ready yet (the harness builds it before any experiment kernel)".into())),
        }
    };
    // Our own builds and verifies come first: an analysis takes a Kaggle session only while
    // another stays free (checked atomically at the push), waiting inside this call (never in
    // the daemon tick) up to `wait_min`.
    let wait = args.get("wait_min").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_WAIT_MIN).clamp(1, MAX_WAIT_MIN);
    // Claim a number atomically (parallel calls must not share a slug).
    let base = ctx.ws.jobs_dir().join(&ctx.exp).join("analysis");
    crate::paths::ensure_dir(&base)?;
    let mut n = 1;
    while std::fs::create_dir(base.join(format!("an{n}"))).is_err() {
        n += 1;
        if n > 999 {
            anyhow::bail!("too many analyses in this experiment");
        }
    }
    let what = format!("{}-an{n}", ctx.exp);
    let bundled = crate::toolib::bundle(&ctx.ws, &script)?;
    let (spec, attach, held) = if let Some(dk) = &data {
        let _ = crate::leakscan::enqueue(&ctx.ws);
        let (inputs, held) = crate::leakscan::clean_inputs(&ctx.ws, &meta.public_inputs);
        let mounts = crate::nbinputs::mount_paths(&crate::model::PublicInput { reference: dk.clone(), kind: crate::model::SourceKind::Kernel, notebook: String::new() });
        let code = wrap_isolated(&bundled, &mounts);
        let mut spec = match crate::step::exp_job_spec(&ctx.ws, &ctx.comp, &ctx.exp, crate::kernel::Mode::Full, code, crate::kjobs::Accel::Cpu, &inputs) {
            Ok(s) => s,
            Err(e) => {
                let _ = std::fs::remove_dir_all(base.join(format!("an{n}")));
                return Err(e);
            }
        };
        let slug = crate::objective::kernel_slug(&ctx.ws, &what);
        spec.slug = slug.clone();
        spec.title = slug;
        crate::step::isolate_spec(&mut spec, &ctx.comp, dk);
        (spec, None, held)
    } else {
        let solution = wrap(&bundled);
        let access = crate::objective::champion_access(&ctx.ws, &ctx.comp, &task)?;
        let attach = access.as_ref().ok().and_then(|a| a.attach.clone());
        let code = crate::kernel::assemble_build(&ctx.comp, &what, &task, &solution, attach.as_ref())?;
        let sources: Vec<String> = attach.iter().filter(|a| !a.dataset).map(|a| a.kref()).collect();
        let datasets: Vec<String> = attach.iter().filter(|a| a.dataset).map(|a| a.kref()).collect();
        let public: Vec<String> = attach.iter().filter(|a| a.public).map(|a| a.kref()).collect();
        let spec = crate::objective::build_spec(&ctx.ws, &ctx.comp, kg, &what, code, sources, datasets, &public)?;
        let why = access.as_ref().err().map(|e| format!("{e:#}")).or_else(|| access.as_ref().ok().and_then(|a| a.why_kernel.clone())).unwrap_or_else(|| "no champion".into());
        (spec, Some((attach, why)), vec![])
    };
    let dir = base.join(format!("an{n}"));
    let t0 = std::time::Instant::now();
    let k = loop {
        if let Some(k) = kg.try_push_timed_keeping(&spec, &dir.join("push"), KERNEL_TIMEOUT, 1).await? {
            break k;
        }
        if t0.elapsed() >= Duration::from_secs(wait * 60) {
            let _ = std::fs::remove_dir_all(&dir);
            return Ok(Pushed::NoSlot(format!("no Kaggle CPU session free after {wait} min while one stays for builds and verifies")));
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
    };
    // A pending row: the loop collects (and releases) it even if the worker never asks again.
    store::append_jsonl(&crate::step::pending_path(&ctx.ws), &crate::model::PendingRec { ts: chrono::Utc::now(), exp: format!("_analysis/{}/{}", ctx.exp, k.rsplit('/').next().unwrap_or("")), mode: "analysis".into(), kernel_ref: k.clone(), idea_id: None, status: crate::model::PendingStatus::Pending, ok: None, score: None, note: None, accel: None, timeout_s: Some(KERNEL_TIMEOUT.as_secs()) })?;
    let note = match (&attach, &data) {
        (_, Some(dk)) => {
            let mut n = format!("started {k} on the label-free data (DATA_DIR = {dk}'s output: fit rows with labels, the holdout's features without targets, test; the competition itself is not mounted). ");
            if !held.is_empty() {
                n.push_str(&format!("Not attached until their leak scan is clean: {}. ", held.join(", ")));
            }
            n
        }
        (Some((Some(_), _)), None) => format!("started {k} (the {task} champion attached). "),
        (Some((None, why)), None) => format!("started {k} WITHOUT the {task} champion (not attachable: {why}). "),
        (None, None) => format!("started {k}. "),
    };
    crate::ops::event(&ctx.ws, "analysis_kernel", json!({"exp": ctx.exp, "kernel_ref": k, "task": task, "script": rel, "champion": attach.as_ref().and_then(|(a, _)| a.as_ref().map(|a| a.kref())), "data": data, "held_inputs": held}))?;
    Ok(Pushed::Kernel(k, note))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_runs_inside_build_and_plumbing_is_hidden() {
        let w = wrap("print('census', 1)\nx = \"a'b\"\n");
        assert!(w.contains("def build(out_dir, tasks=None):") && w.contains("exec(compile(_HK_ANALYSIS"));
        // The embedded literal round-trips through Python.
        let out = std::process::Command::new("python3").args(["-c", &format!("{w}\nimport tempfile\nbuild(tempfile.mkdtemp())")]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "census 1", "{}", String::from_utf8_lossy(&out.stderr));
        let t = tail_for_worker("line 1\nHK_RESULT {\"ok\": true}\nline 2");
        assert_eq!(t, "line 1\nline 2");
        assert!(valid_handle("u/hk-gq-e0001-an12", "u/hk-gq-e0001-an"));
        // The schema's wait (≤ 25, default 20) and a long log tail are honoured.
        assert_eq!((MAX_WAIT_MIN, DEFAULT_WAIT_MIN, OUT_CHARS), (25, 20, 30_000));
        let long: String = (0..5000).map(|i| format!("line {i}\n")).collect();
        assert!(tail_for_worker(&long).chars().count() > 20_000);
        assert!(!valid_handle("u/hk-gq-e0001-an..", "u/hk-gq-e0001-an") && !valid_handle("u/hk-gq-e0001-an", "u/hk-gq-e0001-an") && !valid_handle("u/hk-gq-e0002-an1", "u/hk-gq-e0001-an"));
    }

    #[test]
    fn isolated_analyses_read_the_data_kernel_mount_and_nothing_searched() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("hk_data_fit.parquet"), b"x").unwrap();
        let mounts = vec!["/nonexistent/hk".to_string(), data.to_string_lossy().into_owned()];
        let code = wrap_isolated("import os\nprint('seen', os.path.basename(DATA_DIR), os.environ['HK_DATA_DIR'] == DATA_DIR, __name__)\n", &mounts);
        let out = std::process::Command::new("python3").args(["-c", &code.replace("/kaggle/working", &d.path().join("w").to_string_lossy())]).output().unwrap();
        let so = String::from_utf8_lossy(&out.stdout);
        assert!(so.contains("seen data True __main__"), "{so}{}", String::from_utf8_lossy(&out.stderr));
        // No mount: it stops with a clear error instead of guessing.
        let none = wrap_isolated("print('ran')\n", &["/nonexistent/hk".to_string()]);
        let out = std::process::Command::new("python3").args(["-c", &none.replace("/kaggle/working", &d.path().join("w").to_string_lossy())]).output().unwrap();
        assert!(!out.status.success() && !String::from_utf8_lossy(&out.stdout).contains("ran"));
        assert!(String::from_utf8_lossy(&out.stderr).contains("not mounted"));
    }
}
