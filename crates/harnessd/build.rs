//! Build id for `hello` (G13): the git sha (with `-dirty` for uncommitted changes) and the UTC
//! build time, so the app can tell a stale service binary even when the protocol matches.

use std::process::Command;

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(cmd).args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn main() {
    let sha = std::env::var("HK_BUILD_SHA").ok().or_else(|| run("git", &["rev-parse", "--short=12", "HEAD"])).unwrap_or_else(|| "unknown".into());
    let dirty = run("git", &["status", "--porcelain", "--untracked-files=no", "--", ".", "../hk-proto", "../../kit", "../../prompts"]).map(|s| !s.is_empty()).unwrap_or(false);
    let time = run("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"]).unwrap_or_else(|| {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        format!("@{s}")
    });
    println!("cargo:rustc-env=HK_GIT_SHA={sha}{}", if dirty { "-dirty" } else { "" });
    println!("cargo:rustc-env=HK_BUILD_TIME={time}");
    // Re-run when the sources or the checked-out commit change.
    for p in ["src", "build.rs", "../hk-proto/src", "../../kit", "../../prompts", "../../.git/HEAD", "../../.git/refs/heads"] {
        println!("cargo:rerun-if-changed={p}");
    }
    println!("cargo:rerun-if-env-changed=HK_BUILD_SHA");
}
