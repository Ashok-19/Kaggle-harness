//! `kaggle_analyze` (docs/persistence.md): an exact-objective worker runs an analysis script in
//! a Kaggle CPU kernel, with the task champion attached exactly as a build kernel has it
//! (`hk.champion_path(task)`), and reads its output in the same session. This is the "Step 1"
//! tool: a census or measurement that needs the champion's bytes or more than a light local
//! check (local helpers stop at 600 CPU-seconds). Nothing heavy runs locally.
//!
//! The script is wrapped as a build: `build()` executes it, so the kernel has the same sources,
//! checks (`check_build_sources`) and privacy as a build kernel. The call waits up to `wait_min`
//! minutes and returns the end of the log; a longer run returns a handle to call again with.

use crate::server::ServerCtx;
use crate::store;
use serde_json::{json, Value};
use std::time::Duration;

/// Wait inside one call, at most: the MCP client gives up after 600 s (call again with the
/// handle to keep waiting). Short waits also keep the worker's prompt cache warm.
pub const MAX_WAIT_MIN: u64 = 8;
pub const DEFAULT_WAIT_MIN: u64 = 4;
/// Kernel time limit of an analysis.
pub const KERNEL_TIMEOUT: Duration = Duration::from_secs(3 * 3600);
/// Output returned to the worker (the end of the log).
pub const OUT_CHARS: usize = 6000;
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

pub async fn kaggle_analyze(ctx: &ServerCtx, args: &Value) -> (bool, String) {
    match run(ctx, args).await {
        Ok(r) => r,
        Err(e) => (false, format!("kaggle_analyze failed: {}", store::tail(&format!("{e:#}"), 600))),
    }
}

async fn run(ctx: &ServerCtx, args: &Value) -> anyhow::Result<(bool, String)> {
    if !crate::objective::is_objective(&ctx.comp) {
        return Ok((false, "kaggle_analyze is for exact-objective competitions".into()));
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
    let path = crate::paths::worker_file(&ctx.ws, &ctx.exp, &ctx.ws.work_dir().join(&rel))?;
    let script = std::fs::read_to_string(&path).map_err(|e| anyhow::anyhow!("read {rel}: {e}"))?;
    if script.len() > SCRIPT_MAX {
        anyhow::bail!("the script is over {} KB", SCRIPT_MAX / 1000);
    }
    let meta = crate::step::load_meta(&ctx.ws, &ctx.exp)?;
    let task = args.get("task").and_then(|v| v.as_str()).map(String::from).or_else(|| meta.obj.as_ref().map(|o| o.task.clone())).unwrap_or_default();
    let o = crate::objective::cfg(&ctx.comp)?;
    if !o.tasks.contains(&task) {
        anyhow::bail!("unknown task {task:?} (tasks: {})", o.tasks.join(", "));
    }
    // Our own builds and verifies come first: an analysis takes a Kaggle session only while
    // another stays free, and never waits for one.
    // Wait (inside this call, never in the daemon tick) for a free session, up to `wait_min`.
    let wait = args.get("wait_min").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_WAIT_MIN).clamp(1, MAX_WAIT_MIN);
    let t0 = std::time::Instant::now();
    loop {
        let (_, used) = kg.gov().in_use();
        let free = kg.gov().effective_cap(crate::sessions::Kind::Cpu, chrono::Utc::now()).saturating_sub(used);
        if free >= 2 {
            break;
        }
        if t0.elapsed() >= Duration::from_secs(wait * 60) {
            return Ok(Pushed::NoSlot(format!("still only {free} free Kaggle CPU session(s) after {wait} min; one stays for builds and verifies")));
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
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
    let solution = wrap(&crate::toolib::bundle(&ctx.ws, &script)?);
    let access = crate::objective::champion_access(&ctx.ws, &ctx.comp, &task)?;
    let attach = access.as_ref().ok().and_then(|a| a.attach.clone());
    let code = crate::kernel::assemble_build(&ctx.comp, &what, &task, &solution, attach.as_ref())?;
    let sources: Vec<String> = attach.iter().filter(|a| !a.dataset).map(|a| a.kref()).collect();
    let datasets: Vec<String> = attach.iter().filter(|a| a.dataset).map(|a| a.kref()).collect();
    let public: Vec<String> = attach.iter().filter(|a| a.public).map(|a| a.kref()).collect();
    let spec = crate::objective::build_spec(&ctx.ws, &ctx.comp, kg, &what, code, sources, datasets, &public)?;
    let dir = base.join(format!("an{n}"));
    let k = match kg.try_push_timed(&spec, &dir.join("push"), KERNEL_TIMEOUT).await? {
        Some(k) => k,
        None => return Ok(Pushed::NoSlot("no free Kaggle CPU session".into())),
    };
    // A pending row: the loop collects (and releases) it even if the worker never asks again.
    store::append_jsonl(&crate::step::pending_path(&ctx.ws), &crate::model::PendingRec { ts: chrono::Utc::now(), exp: format!("_analysis/{}/{}", ctx.exp, k.rsplit('/').next().unwrap_or("")), mode: "analysis".into(), kernel_ref: k.clone(), idea_id: None, status: crate::model::PendingStatus::Pending, ok: None, score: None, note: None, accel: None, timeout_s: Some(KERNEL_TIMEOUT.as_secs()) })?;
    crate::ops::event(&ctx.ws, "analysis_kernel", json!({"exp": ctx.exp, "kernel_ref": k, "task": task, "script": rel, "champion": attach.as_ref().map(|a| a.kref())}))?;
    let note = match &attach {
        Some(_) => format!("started {k} (the {task} champion attached). "),
        None => format!("started {k} WITHOUT the {task} champion (not attachable: {}). ", access.as_ref().err().map(|e| format!("{e:#}")).or_else(|| access.as_ref().ok().and_then(|a| a.why_kernel.clone())).unwrap_or_else(|| "no champion".into())),
    };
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
        assert!(!valid_handle("u/hk-gq-e0001-an..", "u/hk-gq-e0001-an") && !valid_handle("u/hk-gq-e0001-an", "u/hk-gq-e0001-an") && !valid_handle("u/hk-gq-e0002-an1", "u/hk-gq-e0001-an"));
    }
}
