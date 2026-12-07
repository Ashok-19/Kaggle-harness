//! `code_search` (P1): GitHub repository search plus the repo links of a paper (Hugging Face
//! Papers, pwc-archive). A repo card gives stars, last push, the SPDX licence with its class, the
//! README, the file tree and the head commit, which pins the repo (`gh:owner/repo@sha`); one file
//! of at most `FILE_LINES` lines is then read at that pinned sha. Ids only: the harness builds
//! every URL.

use super::guards::{self, LicenceClass};
use super::net::{self, Backend, Req};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

pub const FILE_LINES: usize = 2000;
const README_CHARS: usize = 20_000;
const TREE_PATHS: usize = 1000;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RepoCard {
    /// `gh:owner/repo` (lowercase).
    pub id: String,
    pub stars: u64,
    pub pushed: String,
    pub spdx: String,
    pub class: Option<LicenceClass>,
    pub branch: String,
    pub sha: String,
    pub readme: String,
    pub tree: Vec<String>,
    pub fetched: Option<chrono::DateTime<chrono::Utc>>,
}

impl RepoCard {
    pub fn pinned(&self) -> String {
        format!("{}@{}", self.id, &self.sha[..self.sha.len().min(12)])
    }
}

fn gh(path: &str) -> Req {
    Req::get(format!("https://api.github.com/{path}")).header("Accept", "application/vnd.github+json").header("X-GitHub-Api-Version", "2022-11-28")
}

fn card_path(g: &Path, id: &str) -> std::path::PathBuf {
    g.join("code").join(format!("{}.json", super::store::safe(id)))
}

pub fn card_get(g: &Path, id: &str) -> Option<RepoCard> {
    serde_json::from_str(&std::fs::read_to_string(card_path(g, id)).ok()?).ok()
}

fn card_put(g: &Path, c: &RepoCard) -> Result<()> {
    let p = card_path(g, &c.id);
    crate::paths::ensure_dir(p.parent().unwrap())?;
    crate::store::save_json(&p, c)
}

fn licence_line(spdx: &str) -> String {
    match guards::classify_licence(spdx) {
        LicenceClass::Allowed => format!("{spdx} (allowed)"),
        LicenceClass::Gate => format!("{spdx} (user gate)"),
        LicenceClass::Refused => format!("{} (not usable)", if spdx.is_empty() { "no licence" } else { spdx }),
    }
}

pub fn parse_search(v: &Value) -> Vec<(String, u64, String, String)> {
    v.get("items")
        .and_then(|i| i.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let id = guards::repo_from_url(x.get("html_url")?.as_str()?)?;
                    Some((
                        id,
                        x.get("stargazers_count").and_then(|s| s.as_u64()).unwrap_or(0),
                        x.get("pushed_at").and_then(|s| s.as_str()).unwrap_or("").get(..10).unwrap_or("").to_string(),
                        x.get("license").and_then(|l| l.get("spdx_id")).and_then(|s| s.as_str()).unwrap_or("").to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Repository search: one line per repo.
pub async fn search(query: &str) -> Result<String, String> {
    let q = super::search::check_query(query)?;
    let r = net::fetch(Backend::Github, gh(&format!("search/repositories?q={}&sort=stars&order=desc&per_page=6", net::enc(&q)))).await.map_err(|e| e.to_string())?;
    if r.status == 403 || r.status == 429 {
        return Err("GitHub search is rate-limited right now (10/min unauthenticated); try later".into());
    }
    if !r.ok() {
        return Err(format!("GitHub search HTTP {}", r.status));
    }
    let rows = parse_search(&r.json().map_err(|e| e.to_string())?);
    if rows.is_empty() {
        return Ok("no repositories found".into());
    }
    let mut out = String::new();
    for (i, (id, stars, pushed, spdx)) in rows.iter().enumerate() {
        out.push_str(&format!("{}. {id} | {stars} stars | last push {pushed} | licence {}\n", i + 1, licence_line(spdx)));
    }
    out.push_str("Open one with code_search {repo: \"gh:owner/repo\"} (card + README + tree, pinned at its head commit).");
    Ok(out)
}

/// Repo links of a paper: HF Papers `githubRepo` and the pwc-archive snapshot.
pub async fn for_paper(global: &Path, pid: &guards::Pid) -> Result<String, String> {
    let Some(a) = pid.arxiv() else { return Err("code links are looked up by arXiv id".into()) };
    let mut repos: Vec<String> = vec![];
    if let Some((c, _)) = super::store::hf_meta_get(global, a) {
        repos.extend(c);
    } else if let Ok(r) = net::fetch(Backend::Hf, Req::get(format!("https://huggingface.co/api/papers/{a}"))).await {
        if r.ok() {
            if let Ok(v) = r.json() {
                let (c, m) = super::search::parse_hf_paper(&v);
                let _ = super::store::hf_meta_put(global, a, c.clone(), m);
                repos.extend(c);
            }
        }
    }
    if let Some(p) = super::search::pwc_repo(a).await {
        if !repos.contains(&p) {
            repos.push(p);
        }
    }
    if repos.is_empty() {
        return Ok(format!("no code linked to arXiv:{a} (Hugging Face Papers, pwc-archive)"));
    }
    Ok(format!("code linked to arXiv:{a}: {}\nOpen one with code_search {{repo: \"gh:owner/repo\"}}.", repos.join(", ")))
}

/// Fetch (or reuse) the pinned card of a repo.
pub async fn card(global: &Path, owner: &str, repo: &str) -> Result<RepoCard> {
    let id = format!("gh:{}/{}", owner.to_lowercase(), repo.to_lowercase());
    if let Some(c) = card_get(global, &id) {
        return Ok(c);
    }
    let r = net::fetch(Backend::Github, gh(&format!("repos/{owner}/{repo}"))).await?;
    if r.status == 403 || r.status == 429 {
        bail!("GitHub is rate-limited right now; try later");
    }
    if !r.ok() {
        bail!("no such repository {id} (HTTP {})", r.status);
    }
    let v = r.json()?;
    let branch = v["default_branch"].as_str().unwrap_or("main").to_string();
    let spdx = v["license"]["spdx_id"].as_str().unwrap_or("").to_string();
    let sha = {
        let r = net::fetch(Backend::Github, gh(&format!("repos/{owner}/{repo}/commits/{}", net::enc(&branch))).header("Accept", "application/vnd.github.sha")).await?;
        let t = r.text().trim().to_string();
        if !r.ok() || t.len() != 40 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("could not pin {id} at its head commit (HTTP {})", r.status);
        }
        t
    };
    let tree = match net::fetch(Backend::Github, gh(&format!("repos/{owner}/{repo}/git/trees/{sha}?recursive=1"))).await {
        Ok(r) if r.ok() => r.json().ok().and_then(|t| t["tree"].as_array().cloned()).unwrap_or_default().iter().filter(|e| e["type"] == "blob").filter_map(|e| e["path"].as_str().map(String::from)).collect(),
        _ => vec![],
    };
    let readme = match net::fetch(Backend::Github, gh(&format!("repos/{owner}/{repo}/readme")).header("Accept", "application/vnd.github.raw")).await {
        Ok(r) if r.ok() => {
            let t = r.text();
            let c = if t.contains("<p") || t.contains("<div") { guards::html_clean(&t) } else { guards::strip_injection(&t) };
            guards::cut_lines(&c.text, README_CHARS)
        }
        _ => String::new(),
    };
    let c = RepoCard {
        id,
        stars: v["stargazers_count"].as_u64().unwrap_or(0),
        pushed: v["pushed_at"].as_str().unwrap_or("").get(..10).unwrap_or("").to_string(),
        class: Some(guards::classify_licence(&spdx)),
        spdx,
        branch,
        sha,
        readme,
        tree,
        fetched: Some(chrono::Utc::now()),
    };
    card_put(global, &c)?;
    Ok(c)
}

pub fn render_card(c: &RepoCard) -> String {
    let mut s = format!(
        "REPO {} | {} stars | last push {} | licence {} | pinned at {} ({})\n",
        c.id,
        c.stars,
        c.pushed,
        licence_line(&c.spdx),
        &c.sha[..c.sha.len().min(12)],
        c.branch
    );
    let n = c.tree.len();
    let shown: Vec<&str> = c.tree.iter().take(TREE_PATHS).map(String::as_str).collect();
    s.push_str(&format!("FILES ({n}{}):\n{}\n", if n > TREE_PATHS { format!(", first {TREE_PATHS}") } else { String::new() }, shown.join("\n")));
    s.push_str(&format!("README:\n{}\n", if c.readme.is_empty() { "(none)" } else { &c.readme }));
    s.push_str(&format!("Read one file with code_search {{repo, path}} (at most {FILE_LINES} lines from start, at the pinned commit)."));
    guards::wrap_data(&c.pinned(), &s, 0)
}

pub fn check_path(p: &str) -> Result<String, String> {
    let p = p.trim().trim_start_matches("./");
    if p.is_empty() || p.len() > 300 || p.starts_with('/') || p.split('/').any(|s| s == ".." || s.is_empty()) || !p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b' ')) {
        return Err("'path' must be a relative file path from the repo's file list".into());
    }
    Ok(p.to_string())
}

/// One file at the pinned sha, at most `FILE_LINES` lines (from `start`, 1-based).
pub async fn file(c: &RepoCard, path: &str, start: usize) -> Result<String, String> {
    let path = check_path(path)?;
    if !c.tree.is_empty() && !c.tree.iter().any(|t| *t == path) {
        return Err(format!("{path} is not in {}'s file list", c.pinned()));
    }
    let (o, r) = guards::parse_repo(&c.id)?;
    let enc_path: String = path.split('/').map(net::enc).collect::<Vec<_>>().join("/");
    let resp = net::fetch(Backend::GithubRaw, Req::get(format!("https://raw.githubusercontent.com/{o}/{r}/{}/{enc_path}", c.sha)).max(2 << 20)).await.map_err(|e| e.to_string())?;
    if !resp.ok() {
        return Err(format!("could not read {path} at {} (HTTP {})", c.pinned(), resp.status));
    }
    let text = resp.text();
    let lines: Vec<&str> = text.lines().collect();
    let s = start.max(1);
    let body: Vec<String> = lines.iter().enumerate().skip(s - 1).take(FILE_LINES).map(|(i, l)| format!("{:>4} {}", i + 1, l)).collect();
    let cl = guards::strip_injection(&body.join("\n"));
    let more = if lines.len() > s - 1 + FILE_LINES { format!("\n…[{} more lines; call again with start={}]", lines.len() - (s - 1 + FILE_LINES), s + FILE_LINES) } else { String::new() };
    Ok(guards::wrap_data(&format!("{}:{path} lines {s}-{}", c.pinned(), (s - 1 + FILE_LINES).min(lines.len())), &format!("{}{more}", cl.text), cl.dropped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_parsing_and_licence_lines() {
        let v = serde_json::json!({"items": [
            {"html_url": "https://github.com/amzn/confident-sinkhorn-allocation", "stargazers_count": 24, "pushed_at": "2026-02-11T14:27:46Z", "license": {"spdx_id": "MIT-0"}},
            {"html_url": "https://github.com/jettbrains/-L-", "stargazers_count": 176, "pushed_at": "2021-08-18T13:41:54Z", "license": {"spdx_id": "GPL-3.0"}},
            {"html_url": "https://github.com/zachysun/Tabular-SSL", "stargazers_count": 2, "pushed_at": "2024-01-29T02:44:31Z", "license": null}]});
        let rows = parse_search(&v);
        assert_eq!(rows[0], ("gh:amzn/confident-sinkhorn-allocation".to_string(), 24, "2026-02-11".to_string(), "MIT-0".to_string()));
        assert_eq!(rows.len(), 2, "a repo whose name starts with '-' is not a valid id: {rows:?}");
        assert_eq!(licence_line("MIT-0"), "MIT-0 (allowed)");
        assert_eq!(licence_line(""), "no licence (not usable)");
        assert_eq!(licence_line("llama3"), "llama3 (user gate)");
        assert!(check_path("src/../x").is_err() && check_path("/etc/passwd").is_err() && check_path("src/model.py").is_ok());
        let c = RepoCard { id: "gh:a/b".into(), sha: "0123456789abcdef0123456789abcdef01234567".into(), spdx: "MIT".into(), tree: vec!["a.py".into()], readme: "Readme".into(), ..Default::default() };
        let r = render_card(&c);
        assert!(r.contains("pinned at 0123456789ab") && r.contains("licence MIT (allowed)") && r.contains("a.py"));
        assert_eq!(c.pinned(), "gh:a/b@0123456789ab");
    }
}
