//! HTTP for the research lane, via `curl` (no new crates). Every request goes through a
//! per-backend token bucket so we stay polite: arXiv 1 request per 3 s (its API terms), Semantic
//! Scholar 1/s with a key and 1 per 4 s on the shared unauthenticated pool, Hugging Face 1/s,
//! GitHub 1 per 2 s (its unauthenticated search allows 10/min), the datasets server 1/s.
//!
//! The model never supplies a URL: callers build them from validated ids.
//!
//! Tests set `HK_RESEARCH_FIXTURES=<dir>`: responses are then read from `<dir>/<sha12 of the
//! request>.body` (with an optional `.status`) and nothing touches the network. A missing
//! fixture is a 404.

use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backend {
    Arxiv,
    S2,
    Hf,
    HfDatasets,
    Github,
    GithubRaw,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Arxiv => "arxiv",
            Backend::S2 => "semantic_scholar",
            Backend::Hf => "huggingface",
            Backend::HfDatasets => "hf_datasets",
            Backend::Github => "github",
            Backend::GithubRaw => "github_raw",
        }
    }
    /// Minimum interval between requests (the bucket holds one token).
    pub fn interval(self, keyed: bool) -> Duration {
        match self {
            Backend::Arxiv => Duration::from_secs(3),
            Backend::S2 if keyed => Duration::from_millis(1100),
            Backend::S2 => Duration::from_secs(4),
            Backend::Hf | Backend::HfDatasets => Duration::from_secs(1),
            Backend::Github => Duration::from_secs(2),
            Backend::GithubRaw => Duration::from_millis(500),
        }
    }
}

/// A token bucket of capacity 1: `take` returns how long to wait before the request may go.
#[derive(Debug, Default)]
pub struct Bucket {
    next: Option<Instant>,
}

impl Bucket {
    /// Reserve the next slot at or after `now`; returns the wait.
    pub fn take(&mut self, now: Instant, interval: Duration) -> Duration {
        let at = match self.next {
            Some(n) if n > now => n,
            _ => now,
        };
        self.next = Some(at + interval);
        at - now
    }
    /// Push the next slot back (after a 429).
    pub fn penalize(&mut self, now: Instant, d: Duration) {
        let n = now + d;
        if self.next.map(|x| x < n).unwrap_or(true) {
            self.next = Some(n);
        }
    }
}

fn buckets() -> &'static Mutex<HashMap<Backend, Bucket>> {
    static B: OnceLock<Mutex<HashMap<Backend, Bucket>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The optional Semantic Scholar key (`hk research key set`), from the harness home (mode 0600,
/// hidden from workers).
pub fn s2_key_path() -> std::path::PathBuf {
    s2_key_path_in(&crate::paths::hk_home())
}

pub fn s2_key_path_in(home: &std::path::Path) -> std::path::PathBuf {
    home.join("secrets").join("semantic_scholar.key")
}

pub fn s2_key() -> Option<String> {
    if std::env::var("HK_RESEARCH_FIXTURES").is_ok() {
        return None;
    }
    std::fs::read_to_string(s2_key_path()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub struct Resp {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn json(&self) -> Result<serde_json::Value> {
        serde_json::from_slice(&self.body).with_context(|| format!("bad JSON (HTTP {})", self.status))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Req {
    pub url: String,
    pub post_json: Option<String>,
    pub headers: Vec<(String, String)>,
    pub max_bytes: u64,
    pub timeout_s: u64,
}

impl Req {
    pub fn get(url: impl Into<String>) -> Req {
        Req { url: url.into(), max_bytes: 4 << 20, timeout_s: 40, ..Default::default() }
    }
    pub fn header(mut self, k: &str, v: &str) -> Req {
        self.headers.push((k.into(), v.into()));
        self
    }
    pub fn post(mut self, body: String) -> Req {
        self.post_json = Some(body);
        self
    }
    pub fn max(mut self, bytes: u64) -> Req {
        self.max_bytes = bytes;
        self
    }
    /// The fixture key: method + url + body (headers excluded, so keys never leak into names).
    pub fn fixture_key(&self) -> String {
        let s = format!("{} {}\n{}", if self.post_json.is_some() { "POST" } else { "GET" }, self.url, self.post_json.as_deref().unwrap_or(""));
        crate::store::sha256_hex(s.as_bytes())[..12].to_string()
    }
}

pub const USER_AGENT: &str = "kaggle-harness-research/0.1 (polite; rate-limited)";

/// Percent-encode a query component.
pub fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            b' ' => o.push_str("%20"),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

fn fixture(req: &Req) -> Option<Result<Resp>> {
    let dir = std::env::var("HK_RESEARCH_FIXTURES").ok()?;
    let k = req.fixture_key();
    let dir = std::path::PathBuf::from(dir);
    let body = std::fs::read(dir.join(format!("{k}.body")));
    Some(Ok(match body {
        Ok(b) => {
            let status = std::fs::read_to_string(dir.join(format!("{k}.status"))).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(200);
            Resp { status, body: b }
        }
        Err(_) => Resp { status: 404, body: format!("no fixture {k} for {}", req.url).into_bytes() },
    }))
}

/// Write a fixture for `req` (tests).
#[cfg(test)]
pub fn write_fixture(dir: &std::path::Path, req: &Req, status: u16, body: &[u8]) {
    let k = req.fixture_key();
    std::fs::write(dir.join(format!("{k}.body")), body).unwrap();
    if status != 200 {
        std::fs::write(dir.join(format!("{k}.status")), status.to_string()).unwrap();
    }
}

/// One request through the backend's bucket. 429/503 are retried twice with backoff (the bucket
/// is pushed back too); other statuses are returned as they are.
pub async fn fetch(backend: Backend, req: Req) -> Result<Resp> {
    if let Some(r) = fixture(&req) {
        return r;
    }
    let keyed = backend == Backend::S2 && s2_key().is_some();
    let mut attempt = 0u32;
    loop {
        let wait = buckets().lock().unwrap().entry(backend).or_default().take(Instant::now(), backend.interval(keyed));
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let r = curl_once(backend, &req).await?;
        if matches!(r.status, 429 | 503) && attempt < 2 {
            attempt += 1;
            let back = Duration::from_secs(if backend == Backend::S2 { 6 } else { 4 } * attempt as u64);
            buckets().lock().unwrap().entry(backend).or_default().penalize(Instant::now(), back);
            continue;
        }
        return Ok(r);
    }
}

async fn curl_once(backend: Backend, req: &Req) -> Result<Resp> {
    // Everything goes through a curl config on stdin so no header (key) shows in argv.
    let tmp = std::env::temp_dir().join(format!("hk-research-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp)?;
    let body_path = tmp.join("body");
    let code_path = tmp.join("code");
    let mut cfg = String::new();
    let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    cfg.push_str(&format!("url = {}\n", q(&req.url)));
    cfg.push_str(&format!("user-agent = {}\n", q(USER_AGENT)));
    cfg.push_str("silent\nshow-error\nlocation\nmax-redirs = 5\nproto = \"=https,http\"\n");
    cfg.push_str(&format!("max-time = {}\n", req.timeout_s.max(5)));
    cfg.push_str(&format!("max-filesize = {}\n", req.max_bytes.max(1024)));
    cfg.push_str(&format!("output = {}\n", q(&body_path.to_string_lossy())));
    cfg.push_str(&format!("write-out = \"%{{http_code}}\"\n"));
    for (k, v) in &req.headers {
        cfg.push_str(&format!("header = {}\n", q(&format!("{k}: {v}"))));
    }
    if backend == Backend::S2 {
        if let Some(k) = s2_key() {
            cfg.push_str(&format!("header = {}\n", q(&format!("x-api-key: {k}"))));
        }
    }
    if let Some(b) = &req.post_json {
        let p = tmp.join("post.json");
        std::fs::write(&p, b)?;
        cfg.push_str("header = \"Content-Type: application/json\"\n");
        cfg.push_str(&format!("data-binary = {}\n", q(&format!("@{}", p.to_string_lossy()))));
    }
    let _ = code_path;
    let mut cmd = tokio::process::Command::new("curl");
    cmd.arg("--config").arg("-").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    let mut child = cmd.spawn().context("run curl")?;
    {
        use tokio::io::AsyncWriteExt;
        let mut si = child.stdin.take().ok_or_else(|| anyhow!("curl stdin"))?;
        si.write_all(cfg.as_bytes()).await?;
        si.shutdown().await.ok();
    }
    let out = tokio::time::timeout(Duration::from_secs(req.timeout_s.max(5) + 10), child.wait_with_output()).await.map_err(|_| anyhow!("{} timed out", backend.name()))??;
    let code: u16 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0);
    let body = std::fs::read(&body_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&tmp);
    if code == 0 {
        let err = String::from_utf8_lossy(&out.stderr).trim().chars().take(300).collect::<String>();
        return Err(anyhow!("{} request failed: {err}", backend.name()));
    }
    Ok(Resp { status: code, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_space_requests() {
        let t0 = Instant::now();
        let mut b = Bucket::default();
        let iv = Duration::from_secs(3);
        assert_eq!(b.take(t0, iv), Duration::ZERO);
        assert_eq!(b.take(t0, iv), Duration::from_secs(3));
        assert_eq!(b.take(t0, iv), Duration::from_secs(6));
        // Time passes: the next slot is due now.
        assert_eq!(b.take(t0 + Duration::from_secs(20), iv), Duration::ZERO);
        b.penalize(t0 + Duration::from_secs(20), Duration::from_secs(10));
        assert_eq!(b.take(t0 + Duration::from_secs(21), iv), Duration::from_secs(9));
        assert_eq!(Backend::Arxiv.interval(false), Duration::from_secs(3));
        assert!(Backend::S2.interval(false) > Backend::S2.interval(true));
        assert!(Backend::S2.interval(true) >= Duration::from_secs(1));
    }

    #[test]
    fn encoding_and_fixture_keys() {
        assert_eq!(enc("pseudo labeling/x&y"), "pseudo%20labeling%2Fx%26y");
        let a = Req::get("https://x/y").header("x-api-key", "SECRET");
        let b = Req::get("https://x/y");
        assert_eq!(a.fixture_key(), b.fixture_key(), "headers (keys) never enter fixture names");
        assert_ne!(Req::get("https://x/y").post("{}".into()).fixture_key(), b.fixture_key());
    }
}
