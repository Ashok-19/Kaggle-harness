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
    claude_auth(text).map(|a| a.logged_in)
}

/// What `claude auth status --json` says (G18).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeAuth {
    pub logged_in: bool,
    /// "claude.ai" for a subscription login; anything else (console, an API key) bills the API.
    pub auth_method: String,
    /// "max", "pro", …
    pub subscription: String,
    /// "firstParty", or bedrock / vertex.
    pub api_provider: String,
}

pub fn claude_auth(text: &str) -> Option<ClaudeAuth> {
    let start = text.find('{')?;
    let v: serde_json::Value = serde_json::from_str(text[start..].trim()).ok()?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    Some(ClaudeAuth { logged_in: v.get("loggedIn")?.as_bool()?, auth_method: s("authMethod"), subscription: s("subscriptionType"), api_provider: s("apiProvider") })
}

/// The Claude row: logged in through claude.ai with a subscription passes; an API key in the
/// environment, another login method or another provider warns (the engine refuses a worker
/// whose `apiKeySource` is not none, so this says it early).
pub fn claude_result(a: &ClaudeAuth, api_key_env: Option<&str>) -> (Level, String) {
    if !a.logged_in {
        return (Level::Fail, "not logged in".into());
    }
    let mut d = format!("logged in · {}", if a.auth_method.is_empty() { "unknown method" } else { &a.auth_method });
    if !a.subscription.is_empty() {
        d.push_str(&format!(" · {} subscription", cap1(&a.subscription)));
    }
    if let Some(var) = api_key_env {
        return (Level::Warn, format!("{d} · {var} is set: an API key would be used and billed (the harness refuses such workers)"));
    }
    if !a.auth_method.is_empty() && a.auth_method != "claude.ai" {
        return (Level::Warn, format!("{d} · not a claude.ai login: usage would be billed to the API (log in with your subscription)"));
    }
    if !a.api_provider.is_empty() && a.api_provider != "firstParty" {
        return (Level::Warn, format!("{d} · provider {}: not the subscription", a.api_provider));
    }
    (Level::Ok, d)
}

fn cap1(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// An API key the `claude` CLI would pick up from this environment.
fn api_key_env() -> Option<&'static str> {
    ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"].into_iter().find(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

pub async fn run_check(c: Check) -> CheckResult {
    let t = Duration::from_secs(30);
    match c {
        Check::ClaudeLogin => {
            let (_, out) = run(Path::new("claude"), &["auth", "status", "--json"], t).await;
            match claude_auth(&out) {
                Some(a) => {
                    let (l, d) = claude_result(&a, api_key_env());
                    res(c, l, d)
                }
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
            let (ok, out) = run(&crate::paths::hk_bin(), &crate::service::hk_args_pub(&["py", "show"]), t).await;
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

    #[test]
    fn claude_auth_method_and_subscription() {
        let a = claude_auth(r#"{"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty", "subscriptionType": "max"}"#).unwrap();
        assert_eq!(claude_result(&a, None), (Level::Ok, "logged in · claude.ai · Max subscription".into()));
        let (l, d) = claude_result(&a, Some("ANTHROPIC_API_KEY"));
        assert_eq!(l, Level::Warn);
        assert!(d.contains("ANTHROPIC_API_KEY is set"));
        let console = claude_auth(r#"{"loggedIn": true, "authMethod": "console"}"#).unwrap();
        assert_eq!(claude_result(&console, None).0, Level::Warn);
        let out = claude_auth(r#"{"loggedIn": false}"#).unwrap();
        assert_eq!(claude_result(&out, None).0, Level::Fail);
    }
}
