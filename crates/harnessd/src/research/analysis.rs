//! `analysis_run` for the researcher: a short Python applicability check on our own data, run by
//! the harness on the labelled sample (`work/_sample/`, never the holdout) inside a bubblewrap
//! jail: no network, read-only filesystem, the home directory hidden, the sample mounted read-only
//! as the working directory (`/tmp/data`), a 10 min wall clock (2 cores, 4 GB) and bounded output.

use anyhow::{Context, Result};
use std::time::Duration;

pub const TIMEOUT: Duration = Duration::from_secs(600);
pub const MAX_CODE: usize = 50_000;
pub const MAX_OUT: usize = 30_000;

/// Refuse code that tries to leave the sandbox's intent (defense in depth; the jail is the barrier).
pub fn check_code(code: &str) -> std::result::Result<(), String> {
    if code.trim().is_empty() || code.len() > MAX_CODE {
        return Err(format!("'code' must be 1-{MAX_CODE} characters of Python"));
    }
    for bad in ["subprocess", "os.system", "socket", "urllib", "requests", "http.client", "ctypes", "__import__('os').system", "shutil.rmtree"] {
        if code.contains(bad) {
            return Err(format!("analysis code may not use `{bad}`: it is a read-only data check on the sample"));
        }
    }
    Ok(())
}

/// The bwrap argv for one analysis run.
pub fn jail_args(sample: &std::path::Path, home: &std::path::Path, ro_allow: &[std::path::PathBuf]) -> Vec<String> {
    let p = |x: &std::path::Path| x.to_string_lossy().to_string();
    let mut a: Vec<String> = ["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--unshare-all", "--die-with-parent", "--new-session"].iter().map(|s| s.to_string()).collect();
    a.extend(["--tmpfs".into(), p(home)]);
    for r in ro_allow {
        if r.exists() && r.starts_with(home) {
            a.extend(["--ro-bind".into(), p(r), p(r)]);
        }
    }
    a.extend(["--ro-bind".into(), p(sample), "/tmp/data".into(), "--chdir".into(), "/tmp/data".into(), "--clearenv".into()]);
    // HOME stays the (hidden) home path so the user site-packages under ~/.local/lib resolve.
    for (k, v) in [("PATH", "/usr/local/bin:/usr/bin:/bin".to_string()), ("HOME", p(home)), ("OMP_NUM_THREADS", "2".into()), ("MPLBACKEND", "Agg".into())] {
        a.extend(["--setenv".into(), k.into(), v]);
    }
    a
}

/// Run `code` on the sample. Returns bounded stdout+stderr.
pub async fn run(sample: &std::path::Path, code: &str) -> Result<String> {
    if !sample.join("train.csv").exists() && std::fs::read_dir(sample).map(|mut d| d.next().is_none()).unwrap_or(true) {
        anyhow::bail!("no labelled sample yet (work/_sample is written when the split is made)");
    }
    let home = crate::paths::home_dir();
    let mut args = jail_args(sample, &home, &crate::paths::home_ro_allowlist());
    // -E: ignore PYTHON* variables; -P: never prepend the cwd to sys.path (user site stays on).
    args.extend(["--".into(), "python3".into(), "-E".into(), "-P".into(), "-c".into(), code.to_string()]);
    // A budgeted helper scope (Analysis: 2 cores, 4 GB, 10 min; limits.json `local.analysis`): bwrap alone had no cgroup.
    let mut cmd = crate::limits::job_command_async(crate::limits::JobClass::Analysis, "bwrap", &args)?;
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    let t0 = std::time::Instant::now();
    let out = tokio::time::timeout(TIMEOUT, cmd.output()).await.map_err(|_| anyhow::anyhow!("analysis timed out after {} s", TIMEOUT.as_secs()))?.context("run bwrap")?;
    crate::limits::check_job(crate::limits::JobClass::Analysis, "analysis_run", &out.status, t0.elapsed())?;
    let mut s = String::from_utf8_lossy(&out.stdout).to_string();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        s.push_str("\n[stderr]\n");
        s.push_str(&crate::store::tail(&err, 8000));
    }
    if !out.status.success() {
        s.push_str(&format!("\n[exit {}]", out.status.code().unwrap_or(-1)));
    }
    Ok(crate::kjobs::bound_text(s.trim(), MAX_OUT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_checks_and_jail_shape() {
        assert!(check_code("import pandas as pd\nprint(pd.read_csv('train.csv').shape)").is_ok());
        assert!(check_code("import subprocess").is_err());
        assert!(check_code("").is_err());
        // A real analysis script fits; only an absurd one is refused.
        assert!(check_code(&format!("x = 1\n{}", "# note\n".repeat(5000))).is_ok());
        assert!(check_code(&"x".repeat(MAX_CODE + 1)).is_err());
        assert_eq!((TIMEOUT.as_secs(), MAX_CODE, MAX_OUT), (600, 50_000, 30_000));
        let a = jail_args(std::path::Path::new("/w/_sample"), std::path::Path::new("/home/u"), &[]);
        let s = a.join(" ");
        assert!(s.contains("--unshare-all") && s.contains("--tmpfs /home/u") && s.contains("--ro-bind /w/_sample /tmp/data") && s.contains("--clearenv"));
    }

    #[tokio::test]
    async fn runs_in_the_jail_without_network() {
        if !crate::testenv::bwrap_works() {
            return crate::testenv::skip("runs_in_the_jail_without_network", "bwrap can't build a jail here");
        }
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("train.csv"), "a,b\n1,2\n3,4\n").unwrap();
        let out = run(d.path(), "import csv\nrows=list(csv.reader(open('train.csv')))\nprint(len(rows)-1)\nimport os\nprint(os.path.exists(os.path.expanduser('~/.ssh')))").await.unwrap();
        assert!(out.starts_with("2\nFalse"), "the home directory is hidden: {out}");
        // The user's Python packages resolve (pandas when installed under ~/.local/lib).
        if std::process::Command::new("python3").args(["-c", "import pandas"]).output().map(|o| o.status.success()).unwrap_or(false) {
            let out = run(d.path(), "import pandas as pd\nprint(pd.read_csv('train.csv').shape)").await.unwrap();
            assert!(out.starts_with("(2, 2)"), "{out}");
        }
        // No network.
        let out = run(d.path(), "import urllib.request as u\ntry:\n    u.urlopen('https://example.com', timeout=5); print('net')\nexcept Exception as e: print('nonet')").await.unwrap();
        assert!(out.starts_with("nonet"), "{out}");
    }
}
