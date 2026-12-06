//! `hk doctor`: what the supervisor needs before it starts competition loops. Run by `hk serve`
//! at start (a failed check pings the user; the service still runs) and by hand.
//!
//! Checks: the claude version against its pin (`<home>/claude_version.pin`, written on first
//! run), the claude login, bwrap (a real sandbox), Kaggle auth (an authenticated call), gh (only
//! a warning), Python 3.13 when an exact-objective competition is active, and systemd-run.

use serde::Serialize;
use std::path::PathBuf;
use std::time::Duration;
use tokio::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lvl {
    Ok,
    Warn,
    Fail,
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub level: Lvl,
    pub detail: String,
}

fn ck(name: &str, level: Lvl, detail: impl Into<String>) -> Check {
    Check { name: name.into(), level, detail: detail.into() }
}

/// Everything the checks touch, so tests can point them at fakes.
pub struct DoctorEnv {
    pub home: PathBuf,
    pub claude: String,
    pub bwrap: String,
    pub kaggle_bin: String,
    /// None: no Kaggle username configured.
    pub kaggle_user: Option<String>,
    pub gh: String,
    pub systemd_run: String,
    pub need_py313: bool,
    pub py313: Option<PathBuf>,
    /// Write the observed claude version as the new pin.
    pub repin: bool,
}

impl DoctorEnv {
    pub fn real(home: PathBuf, need_py313: bool) -> DoctorEnv {
        DoctorEnv {
            home,
            claude: "claude".into(),
            bwrap: "bwrap".into(),
            kaggle_bin: std::env::var("HK_KAGGLE_BIN").unwrap_or_else(|_| "kaggle".into()),
            kaggle_user: crate::kjobs::Kaggle::new().ok().map(|k| k.username().to_string()),
            gh: "gh".into(),
            systemd_run: "systemd-run".into(),
            need_py313,
            py313: crate::py::resolve().map(|p| p.python),
            repin: false,
        }
    }

    fn pin_path(&self) -> PathBuf {
        self.home.join("claude_version.pin")
    }
}

async fn out(bin: &str, args: &[&str], secs: u64) -> Result<(bool, String), String> {
    // ETXTBSY ("text file busy", os error 26) is transient: another thread forked while the
    // executable was still open for writing (fresh installs, upgrades, tests). Retry briefly.
    for attempt in 0..5 {
        let mut c = Command::new(bin);
        c.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
        match tokio::time::timeout(Duration::from_secs(secs), c.output()).await {
            Err(_) => return Err(format!("{bin} timed out")),
            Ok(Err(e)) if e.raw_os_error() == Some(26) && attempt < 4 => {
                tokio::time::sleep(Duration::from_millis(30 * (attempt + 1))).await;
            }
            Ok(Err(e)) => return Err(format!("cannot run {bin}: {e}")),
            Ok(Ok(o)) => return Ok((o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))),
        }
    }
    Err(format!("cannot run {bin}: text file busy"))
}

/// "2.1.332" out of "2.1.332 (Claude Code)".
pub fn parse_claude_version(s: &str) -> Option<String> {
    s.split_whitespace().find(|w| w.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) && w.contains('.')).map(String::from)
}

/// `claude auth status` → loggedIn (costs no usage).
pub async fn claude_logged_in(bin: &str) -> Result<bool, String> {
    let (_, text) = out(bin, &["auth", "status", "--json"], 30).await?;
    let start = text.find('{').ok_or("no JSON from claude auth status")?;
    let v: serde_json::Value = serde_json::from_str(text[start..].trim()).map_err(|e| format!("claude auth status: {e}"))?;
    Ok(v.get("loggedIn").and_then(|b| b.as_bool()).unwrap_or(false))
}

pub async fn run(env: &DoctorEnv) -> Vec<Check> {
    let mut v = vec![];
    // 1. claude version against the pin.
    match out(&env.claude, &["--version"], 30).await {
        Err(e) => v.push(ck("claude", Lvl::Fail, e)),
        Ok((_, text)) => match parse_claude_version(&text) {
            None => v.push(ck("claude", Lvl::Fail, format!("unrecognised `claude --version`: {}", text.trim()))),
            Some(ver) => {
                let pin = std::fs::read_to_string(env.pin_path()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                match pin {
                    // Claude Code updates itself. The real guard is the fail-closed init check every
                    // run passes, so a new version is pinned at once instead of stalling the service
                    // on a manual re-pin (six alarms on 6 Dec 2026).
                    Some(p) if p != ver => {
                        let _ = std::fs::write(env.pin_path(), format!("{ver}\n"));
                        v.push(ck("claude", Lvl::Ok, format!("{ver} (updated from {p}; every run still passes the fail-closed init check)")));
                    }
                    Some(p) if p == ver => v.push(ck("claude", Lvl::Ok, format!("{ver} (pinned)"))),
                    _ => {
                        let _ = crate::paths::ensure_dir(&env.home);
                        let _ = std::fs::write(env.pin_path(), format!("{ver}\n"));
                        v.push(ck("claude", Lvl::Ok, format!("{ver} (pinned now)")));
                    }
                }
            }
        },
    }
    // 2. claude login.
    match claude_logged_in(&env.claude).await {
        Ok(true) => v.push(ck("claude_login", Lvl::Ok, "logged in")),
        Ok(false) => v.push(ck("claude_login", Lvl::Fail, "not logged in: run `claude` and log in")),
        Err(e) => v.push(ck("claude_login", Lvl::Fail, e)),
    }
    // 3. bwrap: a real (tiny) sandbox.
    match out(&env.bwrap, &["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-pid", "--die-with-parent", "true"], 20).await {
        Ok((true, _)) => v.push(ck("bwrap", Lvl::Ok, "sandbox works")),
        Ok((false, t)) => v.push(ck("bwrap", Lvl::Fail, format!("bwrap cannot create a sandbox: {}", crate::store::tail(t.trim(), 300)))),
        Err(e) => v.push(ck("bwrap", Lvl::Fail, e)),
    }
    // 4. Kaggle auth: an authenticated call through the client (allowlist, retries).
    match &env.kaggle_user {
        None => v.push(ck("kaggle", Lvl::Fail, "no Kaggle account (~/.kaggle/kaggle.json or KAGGLE_USERNAME)")),
        Some(u) => {
            let k = crate::kjobs::Kaggle::with_bin(u, &env.kaggle_bin);
            match tokio::time::timeout(Duration::from_secs(90), k.quota()).await {
                Ok(Ok(_)) => v.push(ck("kaggle", Lvl::Ok, format!("authenticated as {u}"))),
                Ok(Err(e)) => {
                    let t = format!("{e:#}");
                    let lvl = if crate::kjobs::is_transient_err(&e) { Lvl::Warn } else { Lvl::Fail };
                    v.push(ck("kaggle", lvl, crate::store::tail(&t, 300)));
                }
                Err(_) => v.push(ck("kaggle", Lvl::Warn, "kaggle quota timed out (offline?)")),
            }
        }
    }
    // 5. gh: only git sync needs it.
    match out(&env.gh, &["auth", "status"], 30).await {
        Ok((true, _)) => v.push(ck("gh", Lvl::Ok, "authenticated")),
        Ok((false, t)) => v.push(ck("gh", Lvl::Warn, format!("gh not authenticated (git sync pushes will fail): {}", crate::store::tail(t.trim(), 200)))),
        Err(e) => v.push(ck("gh", Lvl::Warn, e)),
    }
    // 6. Python 3.13 for exact-objective competitions.
    if env.need_py313 {
        match &env.py313 {
            Some(p) => v.push(ck("python3.13", Lvl::Ok, p.display().to_string())),
            None => v.push(ck("python3.13", Lvl::Fail, "an exact-objective competition is active but no CPython 3.13 is set up (Settings › Setup › Python: Set up)")),
        }
    }
    // 7. Colab (optional lane): the CLI, its login and the balance.
    let cc = crate::colab::load_cfg();
    if cc.enabled {
        match tokio::time::timeout(Duration::from_secs(90), crate::colab_job::usage()).await {
            Ok(Ok(u)) => v.push(ck("colab", Lvl::Ok, format!("balance {:.1} CU (may include units you bought: the API can't tell them apart)", u.balance))),
            Ok(Err(e)) => v.push(ck("colab", Lvl::Warn, format!("the Colab lane is on but `colab usage` failed (log in once with `colab usage` in a terminal): {}", crate::store::tail(&format!("{e:#}"), 200)))),
            Err(_) => v.push(ck("colab", Lvl::Warn, "colab usage timed out")),
        }
    }
    // 7. systemd-run (worker scopes).
    match out(&env.systemd_run, &["--version"], 10).await {
        Ok((true, _)) => v.push(ck("systemd-run", Lvl::Ok, "present")),
        Ok((false, t)) | Err(t) => v.push(ck("systemd-run", Lvl::Fail, format!("worker scopes need systemd-run: {}", crate::store::tail(t.trim(), 200)))),
    }
    v
}

pub fn render(v: &[Check]) -> String {
    v.iter()
        .map(|c| format!("{:<5} {:<12} {}", match c.level { Lvl::Ok => "ok", Lvl::Warn => "warn", Lvl::Fail => "FAIL" }, c.name, c.detail))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &std::path::Path, name: &str, body: &str) -> String {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into()
    }

    fn env(d: &std::path::Path, claude_ver: &str, logged_in: bool) -> DoctorEnv {
        let claude = script(
            d,
            &format!("claude-{claude_ver}-{logged_in}"),
            &format!("if [ \"$1\" = --version ]; then echo '{claude_ver} (Claude Code)'; else echo '{{\"loggedIn\": {logged_in}}}'; fi"),
        );
        DoctorEnv {
            home: d.join("home"),
            claude,
            bwrap: script(d, "bwrap", "exit 0"),
            kaggle_bin: script(d, "kaggle", "echo '[{\"type\": \"gpu\", \"used\": 1}]'"),
            kaggle_user: Some("u".into()),
            gh: script(d, "gh", "echo 'not logged in' >&2; exit 1"),
            systemd_run: script(d, "systemd-run", "echo systemd 255"),
            need_py313: true,
            py313: None,
            repin: false,
        }
    }

    fn lvl(v: &[Check], name: &str) -> Lvl {
        v.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no check {name}: {v:?}")).level
    }

    #[tokio::test]
    async fn checks_pin_login_tools_and_python() {
        let d = tempfile::tempdir().unwrap();
        let e = env(d.path(), "2.1.332", true);
        let v = run(&e).await;
        assert_eq!(lvl(&v, "claude"), Lvl::Ok, "{v:?}");
        assert!(v[0].detail.contains("pinned now"));
        assert_eq!(std::fs::read_to_string(e.home.join("claude_version.pin")).unwrap().trim(), "2.1.332");
        assert_eq!(lvl(&v, "claude_login"), Lvl::Ok);
        assert_eq!(lvl(&v, "bwrap"), Lvl::Ok);
        assert_eq!(lvl(&v, "kaggle"), Lvl::Ok);
        assert_eq!(lvl(&v, "gh"), Lvl::Warn);
        assert_eq!(lvl(&v, "python3.13"), Lvl::Fail);
        assert_eq!(lvl(&v, "systemd-run"), Lvl::Ok);
        assert!(render(&v).contains("FAIL  python3.13"));

        // A new claude version is pinned at once (the per-run init check guards it); logged out fails.
        let mut e2 = env(d.path(), "2.2.0", false);
        e2.need_py313 = false;
        let v = run(&e2).await;
        assert_eq!(lvl(&v, "claude"), Lvl::Ok);
        assert!(v[0].detail.contains("updated from 2.1.332"), "{v:?}");
        assert_eq!(std::fs::read_to_string(e2.home.join("claude_version.pin")).unwrap().trim(), "2.2.0");
        assert_eq!(lvl(&v, "claude_login"), Lvl::Fail);
        assert!(!v.iter().any(|c| c.name == "python3.13"));
    }

    #[tokio::test]
    async fn missing_tools_and_kaggle_auth_fail() {
        let d = tempfile::tempdir().unwrap();
        let mut e = env(d.path(), "2.1.332", true);
        e.bwrap = script(d.path(), "bwrap-bad", "echo 'setting up uid map: Permission denied' >&2; exit 1");
        e.kaggle_bin = script(d.path(), "kaggle-401", "echo '401 Client Error: Unauthorized for url' >&2; exit 1");
        e.systemd_run = d.path().join("nope").to_string_lossy().into();
        e.py313 = Some("/usr/bin/python3.13".into());
        let v = run(&e).await;
        assert_eq!(lvl(&v, "bwrap"), Lvl::Fail);
        assert_eq!(lvl(&v, "kaggle"), Lvl::Fail, "{v:?}");
        assert_eq!(lvl(&v, "systemd-run"), Lvl::Fail);
        assert_eq!(lvl(&v, "python3.13"), Lvl::Ok);
        e.kaggle_user = None;
        assert_eq!(lvl(&run(&e).await, "kaggle"), Lvl::Fail);
        assert_eq!(parse_claude_version("2.1.332 (Claude Code)").as_deref(), Some("2.1.332"));
    }
}
