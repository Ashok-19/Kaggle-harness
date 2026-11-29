//! The setup wizard's checks, run locally (the service may not be running yet, and a held or
//! mock service refuses `doctor.run`). They mirror `hk doctor`: the same commands, read-only.

use crate::service::run;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Check {
    ClaudeLogin,
    Kaggle,
    Gh,
    Bwrap,
    Python,
}

impl Check {
    pub const ALL: [Check; 5] = [Check::ClaudeLogin, Check::Kaggle, Check::Gh, Check::Bwrap, Check::Python];

    pub fn label(self) -> &'static str {
        match self {
            Check::ClaudeLogin => "Claude login",
            Check::Kaggle => "Kaggle auth",
            Check::Gh => "GitHub CLI (gh)",
            Check::Bwrap => "Sandbox (bwrap)",
            Check::Python => "Python 3.13 (exact-objective)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Running,
    Ok,
    Warn,
    Fail,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CheckResult {
    pub check: Check,
    pub level: Level,
    pub detail: String,
}

fn res(check: Check, level: Level, detail: impl Into<String>) -> CheckResult {
    CheckResult { check, level, detail: detail.into() }
}

fn tail(s: &str, n: usize) -> String {
    let t = s.trim();
    let c: Vec<char> = t.chars().collect();
    if c.len() <= n {
        t.to_string()
    } else {
        c[c.len() - n..].iter().collect()
    }
}

/// `claude auth status --json` → loggedIn.
pub fn parse_claude_auth(text: &str) -> Option<bool> {
    let start = text.find('{')?;
    let v: serde_json::Value = serde_json::from_str(text[start..].trim()).ok()?;
    v.get("loggedIn").and_then(|b| b.as_bool())
}

pub async fn run_check(c: Check) -> CheckResult {
    let t = Duration::from_secs(30);
    match c {
        Check::ClaudeLogin => {
            let (_, out) = run(Path::new("claude"), &["auth", "status", "--json"], t).await;
            match parse_claude_auth(&out) {
                Some(true) => res(c, Level::Ok, "logged in"),
                Some(false) => res(c, Level::Fail, "not logged in"),
                None => res(c, Level::Fail, format!("claude auth status: {}", tail(&out, 160))),
            }
        }
        Check::Kaggle => {
            let (ok, out) = run(Path::new("kaggle"), &["config", "view"], t).await;
            let user = out.lines().find_map(|l| l.trim().strip_prefix("- username:").map(|u| u.trim().to_string())).filter(|u| !u.is_empty() && u != "None");
            match (ok, user) {
                (true, Some(u)) => res(c, Level::Ok, format!("configured as {u}")),
                (true, None) => res(c, Level::Fail, "no Kaggle account configured: import kaggle.json"),
                (false, _) => res(c, Level::Fail, format!("kaggle CLI: {}", tail(&out, 160))),
            }
        }
        Check::Gh => {
            let (ok, out) = run(Path::new("gh"), &["auth", "status"], t).await;
            if ok {
                res(c, Level::Ok, "authenticated")
            } else {
                res(c, Level::Warn, format!("not authenticated (git sync pushes will fail): {}", tail(&out, 120)))
            }
        }
        Check::Bwrap => {
            let (ok, out) = run(Path::new("bwrap"), &["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-pid", "--die-with-parent", "true"], Duration::from_secs(20)).await;
            if ok {
                res(c, Level::Ok, "sandbox works")
            } else {
                res(c, Level::Fail, format!("bwrap cannot create a sandbox: {}", tail(&out, 160)))
            }
        }
        Check::Python => {
            let (ok, out) = run(&crate::paths::hk_bin(), &["py", "show"], t).await;
            match out.lines().find_map(|l| l.strip_prefix("HK_PY = ")) {
                Some(p) if ok => res(c, Level::Ok, p.trim().to_string()),
                _ => res(c, Level::Warn, "no CPython 3.13 set up (needed only for exact-objective competitions)"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_auth_parsing() {
        assert_eq!(parse_claude_auth("{\"loggedIn\": true, \"authMethod\": \"claude.ai\"}"), Some(true));
        assert_eq!(parse_claude_auth("warning\n{\"loggedIn\": false}"), Some(false));
        assert_eq!(parse_claude_auth("command not found"), None);
    }
}
