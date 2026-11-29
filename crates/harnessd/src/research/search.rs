//! `paper_search` and existence checks (docs/research-lane.md "paper_search", "Existence").
//!
//! Backends: Semantic Scholar (search, snippet search, recommendations, batch resolve), arXiv
//! (canonical ids and versions), Hugging Face Papers (`githubRepo`, linked models), and the
//! `pwc-archive` snapshot of Papers with Code through the Hugging Face datasets server (one small
//! filtered query per paper, never a download). Ids are deduplicated to one canonical form and
//! ranked deterministically: code exists, then weights exist, then log(1 + influential citations),
//! then recency, then the id. The model only breaks ties.

use super::guards::{self, Pid};
use super::net::{self, Backend, Req};
use super::store;
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;

/// One search hit after merging backends.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Hit {
    /// Canonical versionless key (`arXiv:2306.05685`, `S2:<hex>`, `DOI:...`).
    pub key: String,
    #[serde(default)]
    pub version: Option<u32>,
    pub title: String,
    #[serde(default)]
    pub year: Option<i32>,
    #[serde(default)]
    pub tldr: String,
    #[serde(default)]
    pub infl: Option<u64>,
    #[serde(default)]
    pub cites: Option<u64>,
    /// `gh:owner/repo` when code is linked (HF Papers, pwc-archive, S2).
    #[serde(default)]
    pub code: Option<String>,
    /// Linked model checkpoints (HF Papers `numTotalModels`).
    #[serde(default)]
    pub weights: Option<u32>,
    #[serde(default)]
    pub s2: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
}

impl Hit {
    fn merge(&mut self, o: Hit) {
        if self.title.is_empty() {
            self.title = o.title;
        }
        if self.tldr.is_empty() || (self.tldr.len() > 200 && !o.tldr.is_empty() && o.tldr.len() < self.tldr.len()) {
            if !o.tldr.is_empty() {
                self.tldr = o.tldr;
            }
        }
        self.year = self.year.or(o.year);
        self.version = match (self.version, o.version) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.infl = self.infl.max(o.infl);
        self.cites = self.cites.max(o.cites);
        self.code = self.code.take().or(o.code);
        self.weights = self.weights.max(o.weights);
        self.s2 = self.s2.take().or(o.s2);
        for s in o.sources {
            if !self.sources.contains(&s) {
                self.sources.push(s);
            }
        }
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn first_sentence(t: &str, max: usize) -> String {
    let flat = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = flat.find(". ").map(|i| i + 1).unwrap_or(flat.len());
    guards::cut(&flat[..end], max)
}

/// Canonical key of an S2 record: its arXiv id when it has one, else DOI, else the S2 id.
fn s2_pid(p: &Value) -> Option<Pid> {
    let ext = p.get("externalIds").cloned().unwrap_or(Value::Null);
    if let Some(a) = ext.get("ArXiv").and_then(|x| x.as_str()) {
        if let Ok(pid) = guards::parse_pid(a) {
            return Some(pid);
        }
    }
    if let Some(d) = ext.get("DOI").and_then(|x| x.as_str()) {
        if let Ok(pid) = guards::parse_pid(&format!("DOI:{d}")) {
            return Some(pid);
        }
    }
    p.get("paperId").and_then(|x| x.as_str()).and_then(|h| guards::parse_pid(&format!("S2:{h}")).ok())
}

pub fn parse_s2_papers(v: &Value) -> Vec<Hit> {
    let arr = v.get("data").and_then(|d| d.as_array()).cloned().or_else(|| v.as_array().cloned()).unwrap_or_default();
    arr.iter()
        .filter(|p| !p.is_null())
        .filter_map(|p| {
            let pid = s2_pid(p)?;
            Some(Hit {
                key: pid.key(),
                version: pid.version(),
                title: s(p, "title"),
                year: p.get("year").and_then(|y| y.as_i64()).map(|y| y as i32),
                tldr: p.get("tldr").and_then(|t| t.get("text")).and_then(|t| t.as_str()).map(|t| guards::cut(t, 220)).unwrap_or_default(),
                infl: p.get("influentialCitationCount").and_then(|x| x.as_u64()),
                cites: p.get("citationCount").and_then(|x| x.as_u64()),
                code: None,
                weights: None,
                s2: p.get("paperId").and_then(|x| x.as_str()).map(String::from),
                sources: vec!["s2".into()],
            })
        })
        .collect()
}

fn xml_unescape(t: &str) -> String {
    t.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&#39;", "'").replace("&amp;", "&")
}

fn tag<'a>(block: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let i = block.find(&open)?;
    let rest = &block[i..];
    let gt = rest.find('>')? + 1;
    let close = format!("</{name}>");
    let j = rest.find(&close)?;
    (j >= gt).then(|| &rest[gt..j])
}

/// arXiv Atom feed → hits (with versions).
pub fn parse_arxiv_atom(xml: &str) -> Vec<Hit> {
    let mut out = vec![];
    for block in xml.split("<entry>").skip(1) {
        let block = block.split("</entry>").next().unwrap_or("");
        let Some(idurl) = tag(block, "id") else { continue };
        let id = idurl.trim().rsplit("/abs/").next().unwrap_or("");
        let Ok(pid) = guards::parse_pid(id) else { continue };
        let title = xml_unescape(&tag(block, "title").unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" "));
        let year = tag(block, "published").and_then(|p| p.trim().get(..4)).and_then(|y| y.parse().ok());
        let summary = xml_unescape(tag(block, "summary").unwrap_or(""));
        out.push(Hit { key: pid.key(), version: pid.version(), title, year, tldr: first_sentence(&summary, 220), sources: vec!["arxiv".into()], ..Default::default() });
    }
    out
}

/// Hugging Face papers search → hits (at most `cap`).
pub fn parse_hf_search(v: &Value, cap: usize) -> Vec<Hit> {
    let arr = v.as_array().cloned().unwrap_or_default();
    arr.iter()
        .take(cap)
        .filter_map(|x| {
            let p = x.get("paper").unwrap_or(x);
            let pid = guards::parse_pid(&s(p, "id")).ok()?;
            let summary = if !s(p, "ai_summary").is_empty() { s(p, "ai_summary") } else { s(p, "summary") };
            Some(Hit {
                key: pid.key(),
                title: s(p, "title"),
                year: s(p, "publishedAt").get(..4).and_then(|y| y.parse().ok()),
                tldr: first_sentence(&summary, 220),
                code: p.get("githubRepo").and_then(|g| g.as_str()).and_then(guards::repo_from_url),
                sources: vec!["hf".into()],
                ..Default::default()
            })
        })
        .collect()
}

/// One HF paper record: (code repo, number of linked models).
pub fn parse_hf_paper(v: &Value) -> (Option<String>, Option<u32>) {
    let code = v.get("githubRepo").and_then(|g| g.as_str()).and_then(guards::repo_from_url);
    let models = v.get("numTotalModels").and_then(|n| n.as_u64()).map(|n| n as u32).or_else(|| v.get("linkedModels").and_then(|m| m.as_array()).map(|a| a.len() as u32));
    (code, models)
}

/// pwc-archive rows → official repo (else the first one).
pub fn parse_pwc_links(v: &Value) -> Option<String> {
    let rows = v.get("rows")?.as_array()?;
    let pick = rows.iter().find(|r| r["row"]["is_official"].as_bool() == Some(true)).or_else(|| rows.first())?;
    pick["row"]["repo_url"].as_str().and_then(guards::repo_from_url)
}

/// Merge hits by canonical key (first-seen order kept for stability before ranking).
pub fn dedupe(hits: Vec<Hit>) -> Vec<Hit> {
    let mut order: Vec<String> = vec![];
    let mut m: BTreeMap<String, Hit> = BTreeMap::new();
    for h in hits {
        if h.key.is_empty() {
            continue;
        }
        match m.get_mut(&h.key) {
            Some(e) => e.merge(h),
            None => {
                order.push(h.key.clone());
                m.insert(h.key.clone(), h);
            }
        }
    }
    order.into_iter().filter_map(|k| m.remove(&k)).collect()
}

/// Deterministic ranking: code, weights, ln(1 + influential citations), recency, id.
pub fn rank(mut hits: Vec<Hit>) -> Vec<Hit> {
    hits.sort_by(|a, b| {
        let ca = a.code.is_some();
        let cb = b.code.is_some();
        let wa = a.weights.unwrap_or(0) > 0;
        let wb = b.weights.unwrap_or(0) > 0;
        let la = ((1 + a.infl.unwrap_or(0)) as f64).ln();
        let lb = ((1 + b.infl.unwrap_or(0)) as f64).ln();
        cb.cmp(&ca).then(wb.cmp(&wa)).then(lb.total_cmp(&la)).then(b.year.unwrap_or(0).cmp(&a.year.unwrap_or(0))).then(a.key.cmp(&b.key))
    });
    hits
}

/// One line per paper, about 1k tokens in total.
pub fn render(hits: &[Hit], notes: &[String]) -> String {
    let mut out = String::new();
    if hits.is_empty() {
        out.push_str("no papers found");
    }
    for (i, h) in hits.iter().enumerate() {
        let mut tags = vec![];
        if let Some(c) = &h.code {
            tags.push(format!("code {c}"));
        }
        if let Some(w) = h.weights.filter(|w| *w > 0) {
            tags.push(format!("weights {w}"));
        }
        if let Some(n) = h.infl {
            tags.push(format!("infl {n}"));
        }
        let id = match h.version {
            Some(v) => format!("{}v{v}", h.key),
            None => h.key.clone(),
        };
        let line = format!(
            "{}. {id} ({}){} | {} | {}\n",
            i + 1,
            h.year.map(|y| y.to_string()).unwrap_or_else(|| "?".into()),
            if tags.is_empty() { String::new() } else { format!(" [{}]", tags.join(", ")) },
            guards::cut(&h.title, 110),
            guards::cut(&h.tldr, 160)
        );
        if out.len() + line.len() > 3800 {
            out.push_str(&format!("…[{} more not shown]\n", hits.len() - i));
            break;
        }
        out.push_str(&line);
    }
    for n in notes {
        out.push_str(&format!("note: {n}\n"));
    }
    out.push_str("Ranked by the harness: code exists, weights exist, influential citations, recency. Read one with paper_read {id}.");
    out
}

pub const S2_FIELDS: &str = "paperId,externalIds,title,year,tldr,influentialCitationCount,citationCount";

fn s2_url(path_q: &str) -> String {
    format!("https://api.semanticscholar.org/graph/v1/{path_q}")
}

/// Validate a free-text query (no URLs, bounded).
pub fn check_query(q: &str) -> Result<String, String> {
    let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
    if q.chars().count() < 3 || q.chars().count() > 200 {
        return Err("'query' must be 3-200 characters".into());
    }
    if q.contains("://") {
        return Err("'query' must be search terms, not a URL".into());
    }
    Ok(q)
}

/// Mode `search`: all backends, merged, enriched, ranked.
pub async fn search(global: &std::path::Path, query: &str, limit: usize) -> Result<(Vec<Hit>, Vec<String>)> {
    let mut notes = vec![];
    let mut hits = vec![];
    let q = net::enc(query);
    match net::fetch(Backend::S2, Req::get(s2_url(&format!("paper/search?query={q}&limit=10&fields={S2_FIELDS}")))).await {
        Ok(r) if r.ok() => hits.extend(r.json().map(|v| parse_s2_papers(&v)).unwrap_or_default()),
        Ok(r) if r.status == 429 => notes.push(format!("Semantic Scholar is rate-limited on the shared pool{}", if net::s2_key().is_some() { "" } else { " (no API key set: `hk research key set`)" })),
        Ok(r) => notes.push(format!("Semantic Scholar HTTP {}", r.status)),
        Err(e) => notes.push(format!("Semantic Scholar unavailable: {}", guards::cut(&e.to_string(), 120))),
    }
    let terms: Vec<String> = query.split_whitespace().filter(|w| w.len() > 2).take(8).map(|w| format!("all:{}", net::enc(&w.replace('"', "")))).collect();
    let aq = if terms.is_empty() { format!("all:{q}") } else { terms.join("+AND+") };
    match net::fetch(Backend::Arxiv, Req::get(format!("https://export.arxiv.org/api/query?search_query={aq}&start=0&max_results=8&sortBy=relevance"))).await {
        Ok(r) if r.ok() => hits.extend(parse_arxiv_atom(&r.text())),
        Ok(r) => notes.push(format!("arXiv HTTP {}", r.status)),
        Err(e) => notes.push(format!("arXiv unavailable: {}", guards::cut(&e.to_string(), 120))),
    }
    match net::fetch(Backend::Hf, Req::get(format!("https://huggingface.co/api/papers/search?q={q}")).max(8 << 20)).await {
        Ok(r) if r.ok() => hits.extend(r.json().map(|v| parse_hf_search(&v, 12)).unwrap_or_default()),
        Ok(r) => notes.push(format!("Hugging Face HTTP {}", r.status)),
        Err(e) => notes.push(format!("Hugging Face unavailable: {}", guards::cut(&e.to_string(), 120))),
    }
    let mut hits = dedupe(hits);
    // Relevance first (S2/arXiv/HF order), then enrich the head with code and weights.
    hits.truncate(limit.max(1) * 2);
    enrich(global, &mut hits, 6).await;
    let mut ranked = rank(hits);
    ranked.truncate(limit.max(1));
    for h in &ranked {
        let _ = store::index_put(global, h, "search");
    }
    Ok((ranked, notes))
}

/// Fill code/weights for arXiv hits from the HF paper record (cached), then pwc-archive.
pub async fn enrich(global: &std::path::Path, hits: &mut [Hit], max_calls: usize) {
    let mut calls = 0;
    for h in hits.iter_mut() {
        let Some(a) = h.key.strip_prefix("arXiv:").map(String::from) else { continue };
        if let Some(c) = store::hf_meta_get(global, &a) {
            h.code = h.code.take().or(c.0);
            h.weights = h.weights.max(c.1);
            continue;
        }
        if calls >= max_calls {
            continue;
        }
        calls += 1;
        let mut code = None;
        let mut models = None;
        if let Ok(r) = net::fetch(Backend::Hf, Req::get(format!("https://huggingface.co/api/papers/{a}"))).await {
            if r.ok() {
                if let Ok(v) = r.json() {
                    (code, models) = parse_hf_paper(&v);
                }
            }
        }
        if code.is_none() && h.code.is_none() && calls <= 3 {
            code = pwc_repo(&a).await;
        }
        let _ = store::hf_meta_put(global, &a, code.clone(), models);
        h.code = h.code.take().or(code);
        h.weights = h.weights.max(models);
    }
}

/// The official (or first) repo of an arXiv paper in the pwc-archive snapshot.
pub async fn pwc_repo(arxiv: &str) -> Option<String> {
    let w = net::enc(&format!("\"paper_arxiv_id\"='{arxiv}'"));
    let u = format!("https://datasets-server.huggingface.co/filter?dataset=pwc-archive/links-between-paper-and-code&config=default&split=train&where={w}&offset=0&length=5");
    let r = net::fetch(Backend::HfDatasets, Req::get(u)).await.ok()?;
    if !r.ok() {
        return None;
    }
    parse_pwc_links(&r.json().ok()?)
}

/// Mode `snippets` (P1): passage-level hits from Semantic Scholar snippet search.
pub async fn snippets(query: &str) -> Result<String, String> {
    let u = s2_url(&format!("snippet/search?query={}&limit=6", net::enc(query)));
    let r = net::fetch(Backend::S2, Req::get(u)).await.map_err(|e| format!("Semantic Scholar unavailable: {e}"))?;
    if r.status == 429 {
        return Err("Semantic Scholar snippet search is rate-limited on the shared pool; try mode=search (or add a key: `hk research key set`)".into());
    }
    if !r.ok() {
        return Err(format!("snippet search failed: HTTP {}", r.status));
    }
    let v = r.json().map_err(|e| e.to_string())?;
    Ok(render_snippets(&v))
}

pub fn render_snippets(v: &Value) -> String {
    let arr = v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    let mut out = String::new();
    for (i, x) in arr.iter().take(6).enumerate() {
        let p = x.get("paper").cloned().unwrap_or(Value::Null);
        let pid = p.get("externalIds").and_then(|e| e.get("ArXiv")).and_then(|a| a.as_str()).map(|a| format!("arXiv:{a}")).or_else(|| p.get("corpusId").map(|c| format!("S2 corpus {c}"))).unwrap_or_else(|| "?".into());
        let sn = x.get("snippet").cloned().unwrap_or(Value::Null);
        let text = guards::strip_injection(&s(&sn, "text"));
        let sec = sn.get("snippetKind").and_then(|k| k.as_str()).unwrap_or("");
        out.push_str(&format!("{}. {pid} | {} | {sec}: {}\n", i + 1, guards::cut(&s(&p, "title"), 90), guards::cut(&text.text, 300)));
    }
    if out.is_empty() {
        out.push_str("no snippets found");
    }
    guards::wrap_data("Semantic Scholar snippets", &out, 0)
}

/// Mode `similar` (P1): Semantic Scholar recommendations for one paper.
pub async fn similar(global: &std::path::Path, pid: &Pid) -> Result<(Vec<Hit>, Vec<String>), String> {
    let id = match pid {
        Pid::Arxiv(a, _) => format!("arxiv:{a}"),
        Pid::S2(h) => h.clone(),
        Pid::Doi(d) => format!("doi:{d}"),
    };
    let u = format!("https://api.semanticscholar.org/recommendations/v1/papers/forpaper/{id}?limit=10&fields={S2_FIELDS}");
    let r = net::fetch(Backend::S2, Req::get(u)).await.map_err(|e| format!("Semantic Scholar unavailable: {e}"))?;
    if r.status == 429 {
        return Err("Semantic Scholar recommendations are rate-limited on the shared pool; try again later (or add a key: `hk research key set`)".into());
    }
    if !r.ok() {
        return Err(format!("recommendations failed: HTTP {}", r.status));
    }
    let v = r.json().map_err(|e| e.to_string())?;
    let arr = v.get("recommendedPapers").cloned().unwrap_or(Value::Null);
    let mut hits = dedupe(parse_s2_papers(&serde_json::json!({ "data": arr })));
    enrich(global, &mut hits, 4).await;
    let hits = rank(hits);
    for h in &hits {
        let _ = store::index_put(global, h, "similar");
    }
    Ok((hits, vec![]))
}

// ---------------------------------------------------------------------------------------------
// Existence
// ---------------------------------------------------------------------------------------------

/// Resolve ids in batch: the global index first, then Semantic Scholar's batch endpoint, then
/// arXiv's id_list (arXiv ids only). Returns key → resolved hit (absent = unresolved) and notes.
pub async fn resolve(global: &std::path::Path, pids: &[Pid]) -> (BTreeMap<String, Hit>, Vec<String>) {
    let mut found: BTreeMap<String, Hit> = BTreeMap::new();
    let mut notes = vec![];
    let mut todo: Vec<Pid> = vec![];
    for p in pids {
        match store::index_get(global, &p.key()) {
            Some(h) => {
                found.insert(p.key(), h);
            }
            None if !todo.contains(p) => todo.push(p.clone()),
            None => {}
        }
    }
    if todo.is_empty() {
        return (found, notes);
    }
    let body = serde_json::json!({"ids": todo.iter().map(|p| p.s2_query()).collect::<Vec<_>>()}).to_string();
    match net::fetch(Backend::S2, Req::get(s2_url(&format!("paper/batch?fields={S2_FIELDS}"))).post(body)).await {
        Ok(r) if r.ok() => {
            if let Ok(Value::Array(arr)) = r.json() {
                for (p, rec) in todo.iter().zip(arr.iter()) {
                    if rec.is_null() {
                        continue;
                    }
                    if let Some(mut h) = parse_s2_papers(&Value::Array(vec![rec.clone()])).into_iter().next() {
                        // Keep the requested key as an alias when S2 maps it elsewhere.
                        h.version = h.version.or(p.version());
                        let _ = store::index_put(global, &h, "s2-batch");
                        if h.key != p.key() {
                            let mut alias = h.clone();
                            alias.key = p.key();
                            let _ = store::index_put(global, &alias, "s2-batch");
                        }
                        found.insert(p.key(), h);
                    }
                }
            }
        }
        Ok(r) if r.status == 429 => notes.push("Semantic Scholar busy (shared pool); arXiv ids checked on arXiv".into()),
        Ok(r) => notes.push(format!("Semantic Scholar batch HTTP {}", r.status)),
        Err(e) => notes.push(format!("Semantic Scholar unavailable: {}", guards::cut(&e.to_string(), 100))),
    }
    let arx: Vec<String> = todo.iter().filter(|p| !found.contains_key(&p.key())).filter_map(|p| p.arxiv().map(String::from)).collect();
    if !arx.is_empty() {
        let u = format!("https://export.arxiv.org/api/query?id_list={}&max_results={}", arx.join(","), arx.len());
        match net::fetch(Backend::Arxiv, Req::get(u)).await {
            Ok(r) if r.ok() => {
                for h in parse_arxiv_atom(&r.text()) {
                    let _ = store::index_put(global, &h, "arxiv-idlist");
                    found.insert(h.key.clone(), h);
                }
            }
            Ok(r) => notes.push(format!("arXiv HTTP {}", r.status)),
            Err(e) => notes.push(format!("arXiv unavailable: {}", guards::cut(&e.to_string(), 100))),
        }
    }
    (found, notes)
}

/// The current version of an arXiv paper (id_list query; recorded in the index).
pub async fn arxiv_version(global: &std::path::Path, arxiv: &str) -> Option<u32> {
    let r = net::fetch(Backend::Arxiv, Req::get(format!("https://export.arxiv.org/api/query?id_list={arxiv}&max_results=1"))).await.ok()?;
    let h = parse_arxiv_atom(&r.text()).into_iter().next()?;
    let _ = store::index_put(global, &h, "arxiv-idlist");
    h.version
}

/// A title on its own goes through search-match: exact normalised title, or token Jaccard ≥ 0.9.
pub fn title_matches(want: &str, got: &str) -> bool {
    let a = crate::ideas::tokens(want);
    let b = crate::ideas::tokens(got);
    guards::norm(want) == guards::norm(got) || crate::ideas::jaccard(&a, &b) >= 0.9
}

pub async fn resolve_title(global: &std::path::Path, title: &str) -> Option<Hit> {
    let q = net::enc(&format!("\"{}\"", title.replace('"', "")));
    let r = net::fetch(Backend::Arxiv, Req::get(format!("https://export.arxiv.org/api/query?search_query=ti:{q}&max_results=5"))).await.ok()?;
    let mut hits = if r.ok() { parse_arxiv_atom(&r.text()) } else { vec![] };
    if !hits.iter().any(|h| title_matches(title, &h.title)) {
        if let Ok(r) = net::fetch(Backend::S2, Req::get(s2_url(&format!("paper/search?query={}&limit=5&fields={S2_FIELDS}", net::enc(title))))).await {
            if r.ok() {
                hits.extend(r.json().map(|v| parse_s2_papers(&v)).unwrap_or_default());
            }
        }
    }
    let h = hits.into_iter().find(|h| title_matches(title, &h.title))?;
    let _ = store::index_put(global, &h, "title-match");
    Some(h)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const ARXIV_FX: &str = include_str!("fixtures/arxiv_search.xml");
    pub const HF_PAPER_FX: &str = include_str!("fixtures/hf_paper.json");

    fn h(key: &str, code: bool, w: u32, infl: u64, year: i32) -> Hit {
        Hit { key: key.into(), title: key.into(), year: Some(year), infl: Some(infl), code: code.then(|| "gh:a/b".into()), weights: Some(w), ..Default::default() }
    }

    #[test]
    fn ranking_is_deterministic() {
        let hits = vec![h("arXiv:1", false, 0, 900, 2024), h("arXiv:2", true, 0, 3, 2019), h("arXiv:3", true, 5, 0, 2018), h("arXiv:4", false, 2, 10, 2020), h("arXiv:5", false, 0, 900, 2025), h("arXiv:6", false, 0, 900, 2025)];
        let r: Vec<String> = rank(hits.clone()).into_iter().map(|h| h.key).collect();
        assert_eq!(r, vec!["arXiv:3", "arXiv:2", "arXiv:4", "arXiv:5", "arXiv:6", "arXiv:1"]);
        let mut rev = hits;
        rev.reverse();
        assert_eq!(rank(rev).into_iter().map(|h| h.key).collect::<Vec<_>>(), r, "input order never changes the ranking");
    }

    #[test]
    fn dedupe_to_canonical_ids() {
        let s2 = serde_json::json!({"data": [
            {"paperId": "a".repeat(40), "externalIds": {"ArXiv": "2306.05685", "DOI": "10.1/x"}, "title": "Judging LLM-as-a-judge", "year": 2023, "tldr": {"text": "LLM judges agree with humans."}, "influentialCitationCount": 250, "citationCount": 2000},
            {"paperId": "b".repeat(40), "externalIds": {"DOI": "10.1145/ABC"}, "title": "A DOI paper", "year": 2020},
            {"paperId": "c".repeat(40), "externalIds": {}, "title": "S2 only", "year": 2021},
            null
        ]});
        let mut hits = parse_s2_papers(&s2);
        assert_eq!(hits.iter().map(|h| h.key.as_str()).collect::<Vec<_>>(), vec!["arXiv:2306.05685", "DOI:10.1145/abc", &format!("S2:{}", "c".repeat(40))]);
        hits.extend(parse_arxiv_atom(ARXIV_FX));
        let hf: Value = serde_json::from_str(HF_PAPER_FX).unwrap();
        let (code, models) = parse_hf_paper(&hf);
        assert_eq!(code.as_deref(), Some("gh:lm-sys/fastchat"));
        assert_eq!(models, Some(244));
        hits.push(Hit { key: "arXiv:2306.05685".into(), version: Some(4), code, weights: models, sources: vec!["hf".into()], ..Default::default() });
        hits.push(Hit { key: "arXiv:2302.14013".into(), version: Some(2), sources: vec!["hf".into()], ..Default::default() });
        let d = dedupe(hits);
        let j = d.iter().find(|h| h.key == "arXiv:2306.05685").unwrap();
        assert_eq!(j.infl, Some(250));
        assert_eq!(j.code.as_deref(), Some("gh:lm-sys/fastchat"));
        assert_eq!(j.version, Some(4));
        assert_eq!(j.sources, vec!["s2", "hf"]);
        let t = d.iter().find(|h| h.key == "arXiv:2302.14013").unwrap();
        assert_eq!(t.version, Some(3), "the newest version wins");
        assert!(t.title.starts_with("Revisiting Self-Training"));
        assert_eq!(d.iter().filter(|h| h.key == "arXiv:2306.05685").count(), 1);
        let out = render(&rank(d), &["Semantic Scholar is rate-limited".into()]);
        assert!(out.starts_with("1. arXiv:2306.05685v4 (2023) [code gh:lm-sys/fastchat, weights 244, infl 250]"), "{out}");
        assert!(out.len() < 4500);
    }

    #[test]
    fn pwc_and_hf_search_parsing() {
        let v = serde_json::json!({"rows": [
            {"row": {"repo_url": "https://github.com/x/fork", "is_official": false}},
            {"row": {"repo_url": "https://github.com/Orig/Repo", "is_official": true}}]});
        assert_eq!(parse_pwc_links(&v).as_deref(), Some("gh:orig/repo"));
        assert_eq!(parse_pwc_links(&serde_json::json!({"rows": []})), None);
        let s = serde_json::json!([{"paper": {"id": "2303.00918", "title": "STUNT", "publishedAt": "2023-03-02T00:00:00Z", "summary": "Few-shot tabular. More.", "githubRepo": "https://github.com/jaehyun513/stunt"}}, {"paper": {"id": "not-an-id"}}]);
        let hs = parse_hf_search(&s, 10);
        assert_eq!(hs.len(), 1);
        assert_eq!(hs[0].code.as_deref(), Some("gh:jaehyun513/stunt"));
        assert_eq!(hs[0].tldr, "Few-shot tabular.");
        assert!(title_matches("Judging LLM-as-a-Judge with MT-Bench and Chatbot Arena", "Judging LLM-as-a-judge with MT-Bench and Chatbot  Arena"));
        assert!(!title_matches("Judging LLM-as-a-Judge", "Curriculum Labeling"));
        assert!(check_query("https://x").is_err() && check_query("ab").is_err() && check_query("pseudo labels").is_ok());
    }
}
