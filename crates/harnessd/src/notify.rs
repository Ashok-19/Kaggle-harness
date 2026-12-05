//! Away-from-keyboard channel: Slack Web API over `curl`.
//!
//! * `Client::post_msg` / `post_gate` send messages; a gate message is recorded in
//!   `slack_gates.jsonl` and edited in place (`chat.update`) once decided.
//! * `Client::poll` reads 👍/👎 reactions on open gate messages and text commands in the channel,
//!   from the configured user only. It is the fallback when Socket Mode (socket.rs) is not set
//!   up or is down, and the catch-up after each reconnect.
//!
//! The bot token lives in `<hk_home>/slack.json` (mode 0600; the harness home is hidden from
//! workers). It is never put on a command line: curl reads its whole config (URL, Authorization
//! header and form fields) from stdin (`--config -`), so `ps` shows only `curl -K -`.
//! When Slack is not configured everything here is a no-op.

use crate::model::{Gate, GateStatus};
use crate::slackfmt::{self, Msg};
use crate::paths::{self, Ws};
use crate::store;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Local, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command as Proc;

// ---------- config ----------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Quiet {
    /// Local "HH:MM"; may cross midnight.
    pub start: String,
    pub end: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SlackCfg {
    /// Bot token (xoxb-...).
    pub token: String,
    /// Channel id (C... public, G... private, D... DM).
    pub channel: String,
    /// The only Slack user id whose commands and reactions are obeyed.
    pub user: String,
    #[serde(default = "d_poll")]
    pub poll_secs: u64,
    /// No informational posts (`post_info`) in these local hours. Gates and replies still go out.
    #[serde(default)]
    pub quiet: Option<Quiet>,
    /// Local time of the daily digest.
    #[serde(default = "d_digest")]
    pub digest_time: String,
    /// Socket Mode: app-level token (xapp-..., scope connections:write). None = polling only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_token: Option<String>,
    /// Workspace (T...) and app (A...) ids a command must come from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
}

impl SlackCfg {
    /// Socket Mode needs the app token and the ids to authorize against.
    pub fn socket_ready(&self) -> bool {
        let set = |o: &Option<String>| o.as_deref().map_or(false, |s| !s.trim().is_empty());
        set(&self.app_token) && set(&self.team_id) && set(&self.app_id)
    }
}

fn d_poll() -> u64 {
    30
}
fn d_digest() -> String {
    "08:30".into()
}

pub fn cfg_path_in(home: &Path) -> PathBuf {
    home.join("slack.json")
}

/// Write the config with mode 0600 (created private, never widened).
pub fn save_cfg_in(home: &Path, c: &SlackCfg) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    paths::ensure_dir(home)?;
    let p = cfg_path_in(home);
    // Unique temp name: two writers never share (or delete) each other's half-written file.
    let tmp = p.with_extension(format!("json.tmp.{}.{}", std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all((serde_json::to_string_pretty(c)? + "\n").as_bytes())?;
    drop(f);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    if let Err(e) = std::fs::rename(&tmp, &p) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub fn load_cfg_in(home: &Path) -> Option<SlackCfg> {
    let c: SlackCfg = store::load_json(&cfg_path_in(home)).ok()?;
    (!c.token.trim().is_empty() && !c.channel.trim().is_empty() && !c.user.trim().is_empty()).then_some(c)
}

pub fn load_cfg() -> Option<SlackCfg> {
    load_cfg_in(&paths::hk_home())
}

/// Is Slack set up? (`hk slack setup`)
pub fn configured() -> bool {
    load_cfg().is_some()
}

/// Digest time from the config (default 08:30).
pub fn digest_time() -> NaiveTime {
    load_cfg()
        .and_then(|c| NaiveTime::parse_from_str(&c.digest_time, "%H:%M").ok())
        .unwrap_or_else(|| NaiveTime::from_hms_opt(8, 30, 0).unwrap())
}

fn in_quiet(q: &Quiet, t: NaiveTime) -> bool {
    let (Ok(s), Ok(e)) = (NaiveTime::parse_from_str(&q.start, "%H:%M"), NaiveTime::parse_from_str(&q.end, "%H:%M")) else {
        return false;
    };
    if s <= e {
        t >= s && t < e
    } else {
        t >= s || t < e
    }
}

/// Is it quiet hours now (local)? False when unconfigured or no quiet hours set.
pub fn quiet_now() -> bool {
    let n = Local::now();
    let t = NaiveTime::from_hms_opt(n.hour(), n.minute(), 0).unwrap_or_default();
    load_cfg().and_then(|c| c.quiet).map_or(false, |q| in_quiet(&q, t))
}

// ---------- text commands and reactions ----------

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Message text as the user typed it (Slack escapes &<>).
pub fn message_text(m: &Value) -> String {
    unescape(m.get("text").and_then(|t| t.as_str()).unwrap_or(""))
}

/// A message from the configured human, not a bot, not an edit/join/etc.
pub fn is_user_message(m: &Value, user: &str) -> bool {
    m.get("user").and_then(|u| u.as_str()) == Some(user)
        && m.get("bot_id").is_none()
        && m.get("subtype").is_none()
        && m.get("text").and_then(|t| t.as_str()).is_some()
}

const APPROVE_REACTIONS: &[&str] = &["+1", "thumbsup"];
const REJECT_REACTIONS: &[&str] = &["-1", "thumbsdown"];

/// One reaction name (skin tones accepted): Some(true) approve, Some(false) reject.
pub fn reaction_kind(name: &str) -> Option<bool> {
    let base = name.split("::").next().unwrap_or(name);
    if APPROVE_REACTIONS.contains(&base) {
        Some(true)
    } else if REJECT_REACTIONS.contains(&base) {
        Some(false)
    } else {
        None
    }
}

/// Map a message's `reactions` array to a decision by `user`. Reject wins if both are present.
pub fn reaction_decision(reactions: &Value, user: &str) -> Option<bool> {
    let mut approve = false;
    let mut reject = false;
    for r in reactions.as_array()? {
        let name = r.get("name").and_then(|n| n.as_str()).unwrap_or("");
        // Skin-tone variants look like "name::skin-tone-3".
        let base = name.split("::").next().unwrap_or(name);
        let by_user = r.get("users").and_then(|u| u.as_array()).map_or(false, |us| us.iter().any(|x| x.as_str() == Some(user)));
        if !by_user {
            continue;
        }
        if APPROVE_REACTIONS.contains(&base) {
            approve = true;
        }
        if REJECT_REACTIONS.contains(&base) {
            reject = true;
        }
    }
    if reject {
        Some(false)
    } else if approve {
        Some(true)
    } else {
        None
    }
}

// ---------- gate messages / state files ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GateMsg {
    pub slug: String,
    pub gate: String,
    pub ts: String,
    #[serde(default)]
    pub closed: bool,
}

fn gate_msgs_path(home: &Path) -> PathBuf {
    home.join("slack_gates.jsonl")
}

/// Latest row per (slug, gate, ts); open ones only.
pub fn open_gate_msgs(home: &Path) -> Result<Vec<GateMsg>> {
    Ok(all_gate_msgs(home)?.into_iter().filter(|g| !g.closed).collect())
}

fn all_gate_msgs(home: &Path) -> Result<Vec<GateMsg>> {
    let rows: Vec<GateMsg> = store::read_jsonl(&gate_msgs_path(home))?;
    let mut m: std::collections::BTreeMap<(String, String, String), GateMsg> = Default::default();
    for r in rows {
        m.insert((r.slug.clone(), r.gate.clone(), r.ts.clone()), r);
    }
    Ok(m.into_values().collect())
}

/// The message(s) of one gate (open or not).
pub fn gate_msgs_for(home: &Path, slug: &str, gate: &str) -> Vec<GateMsg> {
    all_gate_msgs(home).unwrap_or_default().into_iter().filter(|g| g.slug == slug && g.gate == gate).collect()
}

/// The open gate message at a channel timestamp.
pub fn gate_msg_at(home: &Path, ts: &str) -> Option<GateMsg> {
    open_gate_msgs(home).ok()?.into_iter().find(|g| g.ts == ts)
}

pub fn close_gate_msg(home: &Path, g: &GateMsg) -> Result<()> {
    store::append_jsonl(&gate_msgs_path(home), &GateMsg { closed: true, ..g.clone() })
}

pub fn ws_in(home: &Path, slug: &str) -> Ws {
    Ws { slug: slug.into(), root: home.join("comps").join(slug) }
}

/// The current row of a gate.
pub fn gate_now(home: &Path, slug: &str, gate: &str) -> Option<Gate> {
    crate::ops::gates(&ws_in(home, slug)).ok()?.get(gate).cloned()
}

#[derive(Default, Serialize, Deserialize)]
pub struct PollState {
    last_ts: Option<String>,
}

pub fn state_path(home: &Path) -> PathBuf {
    home.join("slack_state.json")
}

fn slack_now_ts() -> String {
    let n = chrono::Utc::now();
    format!("{}.{:06}", n.timestamp(), n.timestamp_subsec_micros())
}

/// Slack timestamps ("1700000000.000200") compare as (seconds, micros).
pub fn ts_key(s: &str) -> (u64, u64) {
    let (a, b) = s.split_once('.').unwrap_or((s, "0"));
    (a.parse().unwrap_or(0), b.parse().unwrap_or(0))
}

// ---------- the Web API client ----------

pub struct Client {
    pub home: PathBuf,
    /// The curl binary (a test can point this at a fake).
    pub curl: String,
    pub cfg: SlackCfg,
}

impl Client {
    pub fn load() -> Option<Client> {
        let home = paths::hk_home();
        Some(Client { cfg: load_cfg_in(&home)?, home, curl: "curl".into() })
    }

    pub fn ws(&self, slug: &str) -> Ws {
        ws_in(&self.home, slug)
    }
}

/// Escape for a double-quoted curl config value.
fn cq(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\u{0b}' => o.push_str("\\v"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// The curl config fed on stdin.
fn curl_config(token: &str, method: &str, params: &[(&str, String)]) -> String {
    let mut s = String::new();
    s.push_str("silent\nshow-error\nconnect-timeout = 10\nmax-time = 30\ndump-header = \"-\"\n");
    s.push_str(&format!("url = {}\n", cq(&format!("https://slack.com/api/{method}"))));
    s.push_str(&format!("header = {}\n", cq(&format!("Authorization: Bearer {token}"))));
    for (k, v) in params {
        s.push_str(&format!("data-urlencode = {}\n", cq(&format!("{k}={v}"))));
    }
    if params.is_empty() {
        // Always POST: without data curl sends a GET, and POST-only methods such as
        // apps.connections.open answer `insecure_request` (seen live).
        s.push_str("data = \"\"\n");
    }
    s
}

/// A JSON POST to a `response_url` (hooks.slack.com). The URL is a capability: stdin only.
fn curl_config_json(url: &str, body: &Value) -> String {
    let mut s = String::new();
    s.push_str("silent\nshow-error\nconnect-timeout = 10\nmax-time = 30\ndump-header = \"-\"\n");
    s.push_str(&format!("url = {}\n", cq(url)));
    s.push_str(&format!("header = {}\n", cq("Content-Type: application/json; charset=utf-8")));
    s.push_str(&format!("data-raw = {}\n", cq(&body.to_string())));
    s
}

struct Raw {
    status: u16,
    retry_after: Option<u64>,
    body: String,
}

/// Split `curl --dump-header -` output into the last header block and the body.
fn split_response(out: &str) -> Raw {
    let mut rest = out;
    let mut status = 0u16;
    let mut retry_after = None;
    while rest.starts_with("HTTP/") {
        let (head, body) = match rest.split_once("\r\n\r\n").or_else(|| rest.split_once("\n\n")) {
            Some(x) => x,
            None => (rest, ""),
        };
        status = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|c| c.parse().ok()).unwrap_or(0);
        retry_after = head
            .lines()
            .find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case("retry-after")).map(|(_, v)| v.trim().to_string()))
            .and_then(|v| v.parse().ok());
        rest = body;
    }
    Raw { status, retry_after, body: rest.to_string() }
}

impl Client {
    async fn raw_with(&self, token: &str, method: &str, params: &[(&str, String)]) -> Result<Raw> {
        self.curl_stdin(method, curl_config(token, method, params)).await
    }

    async fn curl_stdin(&self, method: &str, cfg: String) -> Result<Raw> {
        let mut child = Proc::new(&self.curl)
            .args(["--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("run {}", self.curl))?;
        let mut stdin = child.stdin.take().context("curl stdin")?;
        stdin.write_all(cfg.as_bytes()).await?;
        drop(stdin);
        let out = tokio::time::timeout(std::time::Duration::from_secs(45), child.wait_with_output())
            .await
            .map_err(|_| anyhow!("slack {method}: curl timed out"))??;
        if !out.status.success() {
            // curl's stderr never contains the config, so it cannot leak the token.
            bail!("slack {method}: curl failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(split_response(&String::from_utf8_lossy(&out.stdout)))
    }

    /// Call a method and return its JSON (`ok` already checked). One retry on a short 429.
    pub async fn call(&self, method: &str, params: &[(&str, String)]) -> Result<Value> {
        let t = self.cfg.token.clone();
        self.call_with(&t, method, params).await
    }

    /// `call` with another token (the app-level token for `apps.connections.open`).
    pub async fn call_with(&self, token: &str, method: &str, params: &[(&str, String)]) -> Result<Value> {
        let mut r = self.raw_with(token, method, params).await?;
        if r.status == 429 {
            let wait = r.retry_after.unwrap_or(5);
            if wait > 10 {
                bail!("slack {method}: rate limited, retry after {wait}s");
            }
            tokio::time::sleep(std::time::Duration::from_secs(wait.max(1))).await;
            r = self.raw_with(token, method, params).await?;
            if r.status == 429 {
                bail!("slack {method}: rate limited, retry after {}s", r.retry_after.unwrap_or(0));
            }
        }
        if r.status >= 500 {
            bail!("slack {method}: HTTP {}", r.status);
        }
        let v: Value = serde_json::from_str(r.body.trim()).with_context(|| format!("slack {method}: HTTP {} with a non-JSON body", r.status))?;
        if v.get("ok").and_then(|o| o.as_bool()) != Some(true) {
            bail!("slack {method}: {}", v.get("error").and_then(|e| e.as_str()).unwrap_or("unknown error"));
        }
        Ok(v)
    }

    pub async fn post(&self, text: &str, blocks: Option<Value>) -> Result<Option<String>> {
        self.post_in(text, blocks, None).await
    }

    /// Post, optionally as a thread reply.
    pub async fn post_in(&self, text: &str, blocks: Option<Value>, thread_ts: Option<&str>) -> Result<Option<String>> {
        let text: String = text.chars().take(38_000).collect();
        let mut p = vec![
            ("channel", self.cfg.channel.clone()),
            ("text", text),
            ("mrkdwn", "true".into()),
            ("unfurl_links", "false".into()),
            ("unfurl_media", "false".into()),
        ];
        if let Some(b) = blocks {
            p.push(("blocks", b.to_string()));
        }
        if let Some(t) = thread_ts {
            p.push(("thread_ts", t.to_string()));
        }
        let v = self.call("chat.postMessage", &p).await?;
        Ok(v.get("ts").and_then(|t| t.as_str()).map(String::from))
    }

    /// Render and post one message (thread replies go under `thread_ts`).
    pub async fn post_msg(&self, m: &Msg, thread_ts: Option<&str>) -> Result<Option<String>> {
        let (text, blocks) = slackfmt::render(m, &self.cfg.user);
        self.post_in(&text, Some(blocks), thread_ts).await
    }

    /// Edit a message in place.
    pub async fn update(&self, ts: &str, m: &Msg) -> Result<()> {
        let (text, blocks) = slackfmt::render(m, &self.cfg.user);
        self.call("chat.update", &[("channel", self.cfg.channel.clone()), ("ts", ts.into()), ("text", text), ("blocks", blocks.to_string())]).await?;
        Ok(())
    }

    /// A message only the configured user sees.
    pub async fn ephemeral(&self, text: &str, blocks: Option<Value>) -> Result<()> {
        let mut p = vec![("channel", self.cfg.channel.clone()), ("user", self.cfg.user.clone()), ("text", text.chars().take(38_000).collect())];
        if let Some(b) = blocks {
            p.push(("blocks", b.to_string()));
        }
        self.call("chat.postEphemeral", &p).await?;
        Ok(())
    }

    /// Answer through an interaction's `response_url` (slow work after the ack).
    pub async fn respond(&self, response_url: &str, body: &Value) -> Result<()> {
        if !response_url.starts_with("https://hooks.slack.com/") {
            bail!("response_url is not a Slack hooks URL");
        }
        let r = self.curl_stdin("response_url", curl_config_json(response_url, body)).await?;
        if r.status >= 400 {
            bail!("slack response_url: HTTP {}", r.status);
        }
        Ok(())
    }

    /// `apps.connections.open`: the websocket URL for Socket Mode. The URL carries a ticket:
    /// it is never logged.
    pub async fn open_socket_url(&self) -> Result<String> {
        let tok = self.cfg.app_token.clone().filter(|t| !t.is_empty()).context("no app token (run `hk slack setup`)")?;
        let v = self.call_with(&tok, "apps.connections.open", &[]).await?;
        let url = v.get("url").and_then(|u| u.as_str()).context("apps.connections.open: no url")?;
        if !url.starts_with("wss://") {
            bail!("apps.connections.open: unexpected URL scheme");
        }
        Ok(url.to_string())
    }

    pub async fn post_gate(&self, slug: &str, gate: &Gate) -> Result<Option<String>> {
        let c = slackfmt::Ctx::load(&self.ws(slug));
        let ts = self.post_msg(&slackfmt::gate_msg(&c, gate), None).await?;
        if let Some(ts) = &ts {
            store::append_jsonl(&gate_msgs_path(&self.home), &GateMsg { slug: slug.into(), gate: gate.id.clone(), ts: ts.clone(), closed: false })?;
        }
        Ok(ts)
    }

    /// Edit every message of a decided gate ("✓ Approved 14:02 via 👍") and stop watching it.
    pub async fn gate_decided(&self, slug: &str, gate: &str, via: &str) -> Result<()> {
        let Some(g) = gate_now(&self.home, slug, gate) else { return Ok(()) };
        if g.status == GateStatus::Open {
            return Ok(());
        }
        let c = slackfmt::Ctx::load(&self.ws(slug));
        // The original (open) row carries the gate's data for the message.
        let orig = store::read_jsonl::<Gate>(&self.ws(slug).gates()).unwrap_or_default().into_iter().find(|r| r.id == gate).unwrap_or_else(|| g.clone());
        for gm in gate_msgs_for(&self.home, slug, gate).into_iter().filter(|m| !m.closed) {
            let m = slackfmt::gate_decided_msg(&c, &orig, g.status, g.ts, via);
            if let Err(e) = self.update(&gm.ts, &m).await {
                eprintln!("[slack] chat.update {slug}/{gate}: {e:#}");
            }
            close_gate_msg(&self.home, &gm)?;
        }
        Ok(())
    }

    /// Show the 60 s undo window on a gate message.
    pub async fn gate_pending(&self, gm: &GateMsg, until: chrono::DateTime<chrono::Utc>) -> Result<()> {
        let Some(g) = gate_now(&self.home, &gm.slug, &gm.gate) else { return Ok(()) };
        let c = slackfmt::Ctx::load(&self.ws(&gm.slug));
        self.update(&gm.ts, &slackfmt::gate_pending_msg(&c, &g, until)).await
    }

    /// Put an open gate message back as it was (the 👍 was removed in time).
    pub async fn gate_restore(&self, gm: &GateMsg) -> Result<()> {
        let Some(g) = gate_now(&self.home, &gm.slug, &gm.gate) else { return Ok(()) };
        // The pending 👍 was withdrawn: not a lost approval after a restart (G34).
        let _ = crate::ops::event(&self.ws(&gm.slug), "decision_cancelled", serde_json::json!({"gate": gm.gate}));
        let c = slackfmt::Ctx::load(&self.ws(&gm.slug));
        self.update(&gm.ts, &slackfmt::gate_msg(&c, &g)).await
    }

    /// The configured user's current 👍/👎 on a message.
    pub async fn reaction_on(&self, ts: &str) -> Result<Option<bool>> {
        let v = self.call("reactions.get", &[("channel", self.cfg.channel.clone()), ("timestamp", ts.into()), ("full", "true".into())]).await?;
        Ok(reaction_decision(&v.pointer("/message/reactions").cloned().unwrap_or(Value::Null), &self.cfg.user))
    }

    /// Texts since the last poll and the reaction state of open gate messages. Errors in one
    /// step are logged and do not stop the other.
    pub async fn poll(&self) -> Polled {
        let mut out = Polled::default();
        match self.poll_reactions().await {
            Ok(r) => out.reactions = r,
            Err(e) => eprintln!("[slack] reactions: {e:#}"),
        }
        match self.poll_history().await {
            Ok(t) => out.texts = t,
            Err(e) => eprintln!("[slack] history: {e:#}"),
        }
        out
    }

    async fn poll_reactions(&self) -> Result<Vec<(GateMsg, Option<bool>)>> {
        let mut out = vec![];
        for g in open_gate_msgs(&self.home)? {
            // Decided elsewhere (CLI, another process)? Edit the message and stop watching.
            let still_open = gate_now(&self.home, &g.slug, &g.gate).map_or(false, |x| x.status == GateStatus::Open);
            if !still_open {
                if gate_now(&self.home, &g.slug, &g.gate).is_some() {
                    let _ = self.gate_decided(&g.slug, &g.gate, "elsewhere").await;
                }
                close_gate_msg(&self.home, &g)?;
                continue;
            }
            match self.reaction_on(&g.ts).await {
                Ok(d) => out.push((g, d)),
                Err(e) => eprintln!("[slack] reactions.get {}/{}: {e:#}", g.slug, g.gate),
            }
        }
        Ok(out)
    }

    async fn poll_history(&self) -> Result<Vec<UserText>> {
        let mut st: PollState = store::load_json(&state_path(&self.home)).unwrap_or_default();
        let Some(last) = st.last_ts.clone() else {
            // First poll: start from now, never replay old history.
            st.last_ts = Some(slack_now_ts());
            store::save_json(&state_path(&self.home), &st)?;
            return Ok(vec![]);
        };
        let v = self
            .call("conversations.history", &[("channel", self.cfg.channel.clone()), ("oldest", last.clone()), ("limit", "100".into())])
            .await?;
        let mut msgs: Vec<&Value> = v.get("messages").and_then(|m| m.as_array()).map(|a| a.iter().collect()).unwrap_or_default();
        msgs.sort_by_key(|m| ts_key(m.get("ts").and_then(|t| t.as_str()).unwrap_or("0")));
        let mut newest = last.clone();
        let mut out = vec![];
        for m in msgs {
            let ts = m.get("ts").and_then(|t| t.as_str()).unwrap_or("0");
            if ts_key(ts) <= ts_key(&last) {
                continue;
            }
            if ts_key(ts) > ts_key(&newest) {
                newest = ts.to_string();
            }
            if is_user_message(m, &self.cfg.user) {
                out.push(UserText { ts: ts.to_string(), text: message_text(m) });
            }
        }
        // Persist before anything runs, so a failure is not retried as a new command.
        if newest != last {
            st.last_ts = Some(newest);
            store::save_json(&state_path(&self.home), &st)?;
        }
        Ok(out)
    }

    /// Advance the history cursor past a message seen over the socket (so a catch-up poll
    /// does not replay it after a restart).
    pub fn saw_message(&self, ts: &str) {
        let mut st: PollState = store::load_json(&state_path(&self.home)).unwrap_or_default();
        if st.last_ts.as_deref().map_or(true, |l| ts_key(ts) > ts_key(l)) {
            st.last_ts = Some(ts.to_string());
            let _ = store::save_json(&state_path(&self.home), &st);
        }
    }
}

/// A plain-text message from the configured user.
#[derive(Clone, Debug, PartialEq)]
pub struct UserText {
    pub ts: String,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Polled {
    pub texts: Vec<UserText>,
    /// Open gate messages and the user's current reaction on each.
    pub reactions: Vec<(GateMsg, Option<bool>)>,
}

// ---------- public API (no-ops when not configured) ----------

pub fn poll_interval() -> std::time::Duration {
    std::time::Duration::from_secs(load_cfg().map_or(30, |c| c.poll_secs.clamp(5, 3600)))
}

// ---------- interactive setup ----------

/// Turns terminal echo off and restores it on drop, whatever happens.
struct NoEcho(bool);

impl NoEcho {
    fn new() -> NoEcho {
        let ok = std::process::Command::new("stty").arg("-echo").stdin(Stdio::inherit()).stderr(Stdio::null()).status().map_or(false, |s| s.success());
        NoEcho(ok)
    }
}

impl Drop for NoEcho {
    fn drop(&mut self) {
        if self.0 {
            let _ = std::process::Command::new("stty").arg("echo").stdin(Stdio::inherit()).stderr(Stdio::null()).status();
        }
    }
}

fn prompt(label: &str) -> Result<String> {
    print!("{label}");
    std::io::stdout().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_string())
}

fn prompt_secret(label: &str) -> Result<String> {
    print!("{label}");
    std::io::stdout().flush()?;
    let mut s = String::new();
    {
        let _g = NoEcho::new();
        std::io::stdin().read_line(&mut s)?;
    }
    println!();
    Ok(s.trim().to_string())
}

/// Blank input keeps the current value.
fn keep(input: String, old: Option<&str>) -> String {
    if input.is_empty() {
        old.unwrap_or("").to_string()
    } else {
        input
    }
}

/// `hk slack setup`: ask for the bot token (hidden), channel id, user id, quiet hours, digest
/// time, then the Socket Mode app token (hidden), team id and app id; validate; save; say hello.
/// Re-running keeps every value you leave blank, so adding the app token later is one run.
pub async fn setup_interactive() -> Result<()> {
    let home = paths::hk_home();
    let old = load_cfg_in(&home);
    let o = old.as_ref();
    println!("Slack setup. Tokens are read with echo off and stored with mode 600.");
    if o.is_some() {
        println!("(Leave a field blank to keep its current value.)");
    }
    let token = keep(prompt_secret("Bot token (xoxb-...): ")?, o.map(|c| c.token.as_str()));
    if !token.starts_with("xoxb-") {
        bail!("that does not look like a bot token (expected xoxb-...)");
    }
    let channel = keep(prompt(&format!("Channel id (e.g. C0123ABCD or G0123ABCD){}: ", o.map(|c| format!(" [{}]", c.channel)).unwrap_or_default()))?, o.map(|c| c.channel.as_str()));
    let user = keep(prompt(&format!("Your Slack member id (e.g. U0123ABCD){}: ", o.map(|c| format!(" [{}]", c.user)).unwrap_or_default()))?, o.map(|c| c.user.as_str()));
    if channel.is_empty() || user.is_empty() {
        bail!("channel id and user id are required");
    }
    let old_quiet = o.and_then(|c| c.quiet.as_ref()).map(|q| format!("{}-{}", q.start, q.end));
    let quiet = prompt(&format!("Quiet hours, local HH:MM-HH:MM; only pings get through (blank = {}, 'none' = off): ", old_quiet.as_deref().unwrap_or("none")))?;
    let digest = prompt(&format!("Daily digest time, local HH:MM (blank = {}): ", o.map(|c| c.digest_time.as_str()).unwrap_or("08:30")))?;
    let quiet = match quiet.as_str() {
        "" => o.and_then(|c| c.quiet.clone()),
        "none" | "off" => None,
        q => {
            let (a, b) = q.split_once('-').context("quiet hours must look like 22:00-07:00")?;
            for x in [a, b] {
                NaiveTime::parse_from_str(x.trim(), "%H:%M").with_context(|| format!("'{x}' is not HH:MM"))?;
            }
            Some(Quiet { start: a.trim().into(), end: b.trim().into() })
        }
    };
    let digest_time = if digest.is_empty() { o.map(|c| c.digest_time.clone()).unwrap_or_else(d_digest) } else { digest };
    NaiveTime::parse_from_str(&digest_time, "%H:%M").context("digest time must be HH:MM")?;
    println!("Socket Mode (optional; buttons and /hk need it). Paste the manifest from `hk slack manifest` into your app first.");
    let app_token = keep(prompt_secret("App-level token (xapp-..., blank = keep / polling only): ")?, o.and_then(|c| c.app_token.as_deref()));
    if !app_token.is_empty() && !app_token.starts_with("xapp-") {
        bail!("that does not look like an app-level token (expected xapp-...)");
    }
    let mut cfg = SlackCfg {
        token,
        channel,
        user,
        poll_secs: o.map_or_else(d_poll, |c| c.poll_secs),
        quiet,
        digest_time,
        app_token: (!app_token.is_empty()).then_some(app_token),
        team_id: o.and_then(|c| c.team_id.clone()),
        app_id: o.and_then(|c| c.app_id.clone()),
    };
    let c = Client { home: home.clone(), curl: "curl".into(), cfg: cfg.clone() };
    let who = c.call("auth.test", &[]).await.context("auth.test failed; is the token right?")?;
    let info = c
        .call("conversations.info", &[("channel", c.cfg.channel.clone())])
        .await
        .context("conversations.info failed; is the channel id right, and is the bot invited to it (/invite @bot)?")?;
    println!(
        "ok: bot '{}' in workspace '{}', channel '{}'",
        who["user"].as_str().unwrap_or("?"),
        who["team"].as_str().unwrap_or("?"),
        info.pointer("/channel/name").and_then(|n| n.as_str()).unwrap_or("(direct message)")
    );
    if cfg.app_token.is_some() {
        let team_guess = who["team_id"].as_str().map(String::from).or(cfg.team_id.clone());
        let team = keep(prompt(&format!("Team id (T...){}: ", team_guess.as_deref().map(|t| format!(" [{t}]")).unwrap_or_default()))?, team_guess.as_deref());
        let app = keep(prompt(&format!("App id (A..., under Basic Information){}: ", cfg.app_id.as_deref().map(|t| format!(" [{t}]")).unwrap_or_default()))?, cfg.app_id.as_deref());
        if !team.starts_with('T') || !app.starts_with('A') {
            bail!("team id must start with T and app id with A");
        }
        cfg.team_id = Some(team);
        cfg.app_id = Some(app);
        let c2 = Client { home: home.clone(), curl: "curl".into(), cfg: cfg.clone() };
        // Proves the app token works; the URL itself is discarded unseen.
        c2.open_socket_url().await.context("apps.connections.open failed; is Socket Mode on and the app token scoped connections:write?")?;
        println!("ok: Socket Mode token works");
    }
    save_cfg_in(&home, &cfg)?;
    if old.is_none() {
        store::save_json(&state_path(&home), &PollState { last_ts: Some(slack_now_ts()) })?;
    }
    let hello = if cfg.socket_ready() { "Connected over Socket Mode. Try `/hk`." } else { "Connected (polling). Say `hk help` for the commands." };
    match c.post(hello, None).await {
        Ok(_) => println!("saved {} (mode 600); sent a hello message", cfg_path_in(&home).display()),
        Err(e) => println!("saved config, but the hello message failed: {e:#}"),
    }
    Ok(())
}

/// The Slack app manifest for Socket Mode (`hk slack manifest`).
pub fn manifest() -> String {
    r#"# Paste at api.slack.com/apps -> your app -> App Manifest (or Create New App -> From a manifest).
# Then: Basic Information -> App-Level Tokens -> generate one with scope connections:write,
# reinstall the app, and run `hk slack setup` again.
display_information:
  name: Kaggle harness bot
  description: Kaggle harness notifications and controls
features:
  bot_user:
    display_name: Kaggle harness bot
    always_online: false
  slash_commands:
    - command: /hk
      description: Kaggle harness status and controls
      usage_hint: "status [slug] | gates | idea <slug> <text> | pause <slug>"
      should_escape: false
oauth_config:
  scopes:
    bot:
      - chat:write
      - commands
      - groups:history
      - groups:read
      - reactions:read
settings:
  event_subscriptions:
    bot_events:
      - message.groups
      - reaction_added
      - reaction_removed
  interactivity:
    is_enabled: true
  socket_mode_enabled: true
  token_rotation_enabled: false
"#
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn rx(v: Value) -> Value {
        v
    }

    #[test]
    fn manifest_is_valid_and_complete() {
        let m = manifest();
        // A minimal YAML shape check: no tabs, consistent 2-space indents, every key line ends
        // in ':' or has a value, and the list items sit under a key.
        assert!(!m.contains('\t'));
        for l in m.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#')) {
            let ind = l.len() - l.trim_start().len();
            assert_eq!(ind % 2, 0, "odd indent: {l}");
            let t = l.trim_start();
            assert!(t.starts_with("- ") || t.contains(':'), "not a key or item: {l}");
        }
        for want in ["socket_mode_enabled: true", "command: /hk", "is_enabled: true", "- chat:write", "- commands", "- groups:history", "- groups:read", "- reactions:read", "- message.groups", "- reaction_added", "- reaction_removed"] {
            assert!(m.contains(want), "missing {want}");
        }
        assert!(!m.contains("request_url"), "Socket Mode needs no URLs");
    }

    #[test]
    fn socket_ready_needs_all_three() {
        let mut c = SlackCfg { token: "t".into(), channel: "C".into(), user: "U".into(), poll_secs: 30, quiet: None, digest_time: "08:30".into(), app_token: None, team_id: None, app_id: None };
        assert!(!c.socket_ready());
        c.app_token = Some("xapp-1".into());
        c.team_id = Some("T1".into());
        assert!(!c.socket_ready());
        c.app_id = Some("A1".into());
        assert!(c.socket_ready());
        // Old configs (no app token) load and keep polling.
        let old: SlackCfg = serde_json::from_str(r#"{"token":"t","channel":"C","user":"U"}"#).unwrap();
        assert!(!old.socket_ready());
        // Unset fields are not written.
        assert!(!serde_json::to_string(&old).unwrap().contains("app_token"));
    }

    #[test]
    fn response_url_config_keeps_the_url_off_argv() {
        let c = curl_config_json("https://hooks.slack.com/actions/T/1/secret", &serde_json::json!({"text": "a \"q\""}));
        assert!(c.contains("url = \"https://hooks.slack.com/actions/T/1/secret\""));
        assert!(c.contains("data-raw = "));
        assert!(!c.contains("Authorization"));
    }

    #[test]
    fn only_the_configured_human_counts() {
        let me = "U111";
        assert!(is_user_message(&json!({"user": me, "text": "status", "ts": "1.1"}), me));
        assert!(!is_user_message(&json!({"user": "U222", "text": "status"}), me));
        assert!(!is_user_message(&json!({"user": me, "bot_id": "B1", "text": "status"}), me));
        assert!(!is_user_message(&json!({"bot_id": "B1", "text": "status"}), me));
        assert!(!is_user_message(&json!({"user": me, "subtype": "message_changed", "text": "x"}), me));
        assert!(!is_user_message(&json!({"user": me}), me));
    }

    #[test]
    fn reaction_mapping() {
        let me = "U111";
        let r = |name: &str, users: &[&str]| json!({"name": name, "users": users, "count": users.len()});
        assert_eq!(reaction_decision(&rx(json!([r("+1", &[me])])), me), Some(true));
        assert_eq!(reaction_decision(&rx(json!([r("thumbsup", &["U9", me])])), me), Some(true));
        assert_eq!(reaction_decision(&rx(json!([r("+1::skin-tone-3", &[me])])), me), Some(true));
        assert_eq!(reaction_decision(&rx(json!([r("-1", &[me])])), me), Some(false));
        // Someone else's reaction does not count; neither do unrelated emoji (ticks no longer count).
        assert_eq!(reaction_decision(&rx(json!([r("+1", &["U9"])])), me), None);
        assert_eq!(reaction_decision(&rx(json!([r("white_check_mark", &[me])])), me), None);
        // Both: reject wins.
        assert_eq!(reaction_decision(&rx(json!([r("+1", &[me]), r("-1", &[me])])), me), Some(false));
        assert_eq!(reaction_decision(&Value::Null, me), None);
    }

    #[test]
    fn quiet_hours_cross_midnight() {
        let q = Quiet { start: "22:00".into(), end: "07:00".into() };
        let t = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        assert!(in_quiet(&q, t(23, 0)) && in_quiet(&q, t(6, 59)));
        assert!(!in_quiet(&q, t(7, 0)) && !in_quiet(&q, t(12, 0)) && !in_quiet(&q, t(21, 59)));
    }

    #[test]
    fn curl_config_posts_without_params() {
        let c = curl_config("xapp-1-x", "apps.connections.open", &[]);
        assert!(c.contains("data = \"\""), "{c}");
    }

    #[test]
    fn curl_config_escapes_and_carries_the_token() {
        let c = curl_config("xoxb-secret", "chat.postMessage", &[("text", "a \"b\"\nc\\d".into())]);
        assert!(c.contains("Authorization: Bearer xoxb-secret"));
        assert!(c.contains("data-urlencode = \"text=a \\\"b\\\"\\nc\\\\d\""));
        assert!(c.contains("slack.com/api/chat.postMessage"));
    }

    #[test]
    fn splits_curl_output() {
        let r = split_response("HTTP/2 429\r\nretry-after: 7\r\n\r\n{\"ok\":false}");
        assert_eq!((r.status, r.retry_after), (429, Some(7)));
        assert_eq!(r.body, "{\"ok\":false}");
        let r = split_response("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: x\r\n\r\n{\"ok\":true}");
        assert_eq!((r.status, r.body.as_str()), (200, "{\"ok\":true}"));
    }

    /// A fake curl: logs argv and stdin, and answers by Slack method from `<dir>/<method>.json`
    /// (optionally `<method>.status` for the HTTP status and `<method>.hdr` for extra headers).
    fn fake_curl(dir: &Path) -> String {
        let p = dir.join("fakecurl");
        std::fs::write(
            &p,
            r#"#!/bin/sh
D="$(dirname "$0")"
echo "$@" >> "$D/argv.log"
cfg="$(cat)"
echo "$cfg" >> "$D/stdin.log"
m="$(printf '%s\n' "$cfg" | sed -n 's#^url = ".*/api/\([A-Za-z.]*\)"$#\1#p')"
echo "$m" >> "$D/calls.log"
st=200; [ -f "$D/$m.status" ] && st="$(cat "$D/$m.status")"
printf 'HTTP/2 %s\r\n' "$st"
[ -f "$D/$m.hdr" ] && cat "$D/$m.hdr"
printf 'content-type: application/json\r\n\r\n'
if [ -f "$D/$m.json" ]; then cat "$D/$m.json"; else echo '{"ok":false,"error":"no_canned_reply"}'; fi
"#,
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn client(dir: &Path) -> Client {
        let cfg = SlackCfg {
            token: "xoxb-test-token".into(),
            channel: "C1".into(),
            user: "U111".into(),
            poll_secs: 30,
            quiet: None,
            digest_time: "08:30".into(),
            app_token: None,
            team_id: None,
            app_id: None,
        };
        save_cfg_in(dir, &cfg).unwrap();
        Client { home: dir.to_path_buf(), curl: fake_curl(dir), cfg: load_cfg_in(dir).unwrap() }
    }

    fn put(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    fn mk_ws(home: &Path, slug: &str, open: bool) {
        let root = home.join("comps").join(slug);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("comp.json"), "{}").unwrap();
        let g = |status: GateStatus| Gate {
            id: "g001".into(),
            kind: "submit".into(),
            status,
            ts: chrono::Utc::now(),
            summary: "LB probe".into(),
            data: json!({}),
        };
        store::append_jsonl(&root.join("gates.jsonl"), &g(GateStatus::Open)).unwrap();
        if !open {
            store::append_jsonl(&root.join("gates.jsonl"), &g(GateStatus::Approved)).unwrap();
        }
    }

    #[tokio::test]
    async fn post_poll_and_errors_against_a_fake_curl() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let c = client(d);
        // The config file is private.
        assert_eq!(std::fs::metadata(cfg_path_in(d)).unwrap().permissions().mode() & 0o777, 0o600);

        // post
        put(d, "chat.postMessage.json", r#"{"ok":true,"ts":"1700000000.000100"}"#);
        assert_eq!(c.post("hello", None).await.unwrap().as_deref(), Some("1700000000.000100"));
        // The token travels on stdin only.
        let argv = std::fs::read_to_string(d.join("argv.log")).unwrap();
        assert!(!argv.contains("xoxb"), "{argv}");
        assert!(std::fs::read_to_string(d.join("stdin.log")).unwrap().contains("xoxb-test-token"));

        // gate message is recorded; an open gate with no reaction stays open
        mk_ws(d, "titanic", true);
        let gate = Gate { id: "g001".into(), kind: "submit".into(), status: GateStatus::Open, ts: chrono::Utc::now(), summary: "LB probe".into(), data: json!({}) };
        assert!(c.post_gate("titanic", &gate).await.unwrap().is_some());
        assert_eq!(open_gate_msgs(d).unwrap().len(), 1);
        put(d, "reactions.get.json", r#"{"ok":true,"message":{"reactions":[{"name":"+1","users":["U999"],"count":1}]}}"#);
        put(d, "conversations.history.json", r#"{"ok":true,"messages":[]}"#);
        // first poll initialises the cursor; the gate has no reaction of the user's
        let p = c.poll().await;
        assert!(p.texts.is_empty());
        assert_eq!(p.reactions.len(), 1);
        assert_eq!(p.reactions[0].1, None);

        // the configured user's thumbs-up shows up as the gate's reaction state
        put(d, "reactions.get.json", r#"{"ok":true,"message":{"reactions":[{"name":"+1","users":["U999","U111"],"count":2}]}}"#);
        let p = c.poll().await;
        assert_eq!(p.reactions[0].0.gate, "g001");
        assert_eq!(p.reactions[0].1, Some(true));

        // history: only the user's texts, oldest first; others and bots ignored
        let st: PollState = store::load_json(&state_path(d)).unwrap();
        let base = ts_key(st.last_ts.as_deref().unwrap()).0 + 10;
        put(
            d,
            "conversations.history.json",
            &json!({"ok": true, "messages": [
                {"user": "U111", "text": "help", "ts": format!("{}.000004", base + 3)},
                {"user": "U111", "text": "pause titanic", "ts": format!("{}.000003", base + 2)},
                {"user": "U222", "text": "resume titanic", "ts": format!("{}.000002", base + 1)},
                {"user": "U111", "bot_id": "B1", "text": "approve titanic g001", "ts": format!("{base}.000001")},
                {"user": "U111", "text": "idea titanic try catboost &amp; co", "ts": format!("{}.000001", base + 2)},
            ]})
            .to_string(),
        );
        let p = c.poll().await;
        let texts: Vec<&str> = p.texts.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, ["idea titanic try catboost & co", "pause titanic", "help"]);
        // the cursor advanced, so nothing is replayed
        assert!(c.poll().await.texts.is_empty());
        // a message seen over the socket moves the cursor too
        c.saw_message(&format!("{}.000001", base + 50));
        let st: PollState = store::load_json(&state_path(d)).unwrap();
        assert_eq!(st.last_ts.unwrap(), format!("{}.000001", base + 50));

        // a gate decided elsewhere is edited in place and stops being watched
        mk_ws(d, "other", false);
        store::append_jsonl(&gate_msgs_path(d), &GateMsg { slug: "other".into(), gate: "g001".into(), ts: "1.1".into(), closed: false }).unwrap();
        put(d, "chat.update.json", r#"{"ok":true}"#);
        let _ = c.poll().await;
        assert!(open_gate_msgs(d).unwrap().iter().all(|g| g.slug != "other"));
        assert!(std::fs::read_to_string(d.join("calls.log")).unwrap().contains("chat.update"));

        // the app token is used for apps.connections.open only; a non-wss URL is refused
        let mut c2 = Client { curl: c.curl.clone(), home: d.to_path_buf(), cfg: c.cfg.clone() };
        assert!(c2.open_socket_url().await.is_err(), "no app token");
        c2.cfg.app_token = Some("xapp-secret".into());
        put(d, "apps.connections.open.json", r#"{"ok":true,"url":"wss://wss-primary.slack.com/link/?ticket=t"}"#);
        assert!(c2.open_socket_url().await.unwrap().starts_with("wss://"));
        assert!(std::fs::read_to_string(d.join("stdin.log")).unwrap().contains("Bearer xapp-secret"));
        put(d, "apps.connections.open.json", r#"{"ok":true,"url":"http://evil/"}"#);
        assert!(c2.open_socket_url().await.is_err());

        // Slack error -> Err from call, empty from poll, no panic
        put(d, "chat.postMessage.json", r#"{"ok":false,"error":"channel_not_found"}"#);
        let e = c.post("x", None).await.unwrap_err().to_string();
        assert!(e.contains("channel_not_found"), "{e}");
        put(d, "conversations.history.json", r#"{"ok":false,"error":"not_in_channel"}"#);
        assert!(c.poll().await.texts.is_empty());

        // HTTP 429 with a long Retry-After: error, no hang
        put(d, "chat.postMessage.status", "429");
        put(d, "chat.postMessage.hdr", "Retry-After: 120\r\n");
        let e = c.post("x", None).await.unwrap_err().to_string();
        assert!(e.contains("rate limited") && e.contains("120"), "{e}");
        // A short Retry-After is retried once, then reported.
        put(d, "chat.postMessage.hdr", "Retry-After: 1\r\n");
        let before = std::fs::read_to_string(d.join("calls.log")).unwrap().matches("chat.postMessage").count();
        assert!(c.post("x", None).await.is_err());
        let after = std::fs::read_to_string(d.join("calls.log")).unwrap().matches("chat.postMessage").count();
        assert_eq!(after - before, 2);
        // Server errors are errors, not panics.
        put(d, "chat.postMessage.status", "503");
        assert!(c.post("x", None).await.is_err());
        // curl missing
        let bad = Client { curl: d.join("nope").to_string_lossy().into(), home: d.to_path_buf(), cfg: c.cfg.clone() };
        assert!(bad.post("x", None).await.is_err());
        assert!(bad.poll().await.texts.is_empty());
    }

    #[test]
    fn unconfigured_is_a_noop_and_cfg_roundtrips() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_cfg_in(tmp.path()).is_none());
        // Empty fields count as unconfigured.
        std::fs::write(cfg_path_in(tmp.path()), r#"{"token":"","channel":"C","user":"U"}"#).unwrap();
        assert!(load_cfg_in(tmp.path()).is_none());
        std::fs::write(cfg_path_in(tmp.path()), r#"{"token":"t","channel":"C","user":"U"}"#).unwrap();
        let c = load_cfg_in(tmp.path()).unwrap();
        assert_eq!((c.poll_secs, c.digest_time.as_str()), (30, "08:30"));
    }
}
