//! Test-only probes for what the machine can do. A test that needs a capability the machine
//! lacks (CI containers, Colab runners as root) skips with a printed reason instead of failing,
//! so a red suite always means a real bug. Each probe tries the real thing, not just the binary.

use std::process::{Command, Stdio};

fn ok(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

/// bwrap can build a jail with its own /proc and namespaces (the agent and research jails).
pub fn bwrap_works() -> bool {
    ok("bwrap", &["--unshare-all", "--ro-bind", "/", "/", "--proc", "/proc", "--dev", "/dev", "true"])
}

/// A user systemd manager that can start transient scopes (limits.rs helper scopes).
pub fn user_scopes_work() -> bool {
    ok("systemd-run", &["--user", "--scope", "--quiet", "true"])
}

/// `gh` is logged in (gitsync's real visibility check).
pub fn gh_logged_in() -> bool {
    ok("gh", &["auth", "status"])
}

/// Running as root: file permission checks (read-only mounts by mode) don't hold.
pub fn is_root() -> bool {
    Command::new("id").arg("-u").output().map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0").unwrap_or(false)
}

/// Print why a test is skipped (shown with --nocapture / in nextest's output on failure).
pub fn skip(test: &str, why: &str) {
    eprintln!("SKIP {test}: {why}");
}
