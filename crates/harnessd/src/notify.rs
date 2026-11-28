//! Away-from-keyboard channel: Slack Web API over `curl`.
//!
//! * `post` / `post_gate` send messages; a gate message is recorded in `slack_gates.jsonl`.
//! * `poll_once` reads ✅/❌ reactions on open gate messages and text commands in the channel,
//!   from the configured user only, and returns them as `Command`s for the caller to execute.
//!
//! The bot token lives in `<hk_home>/slack.json` (mode 0600; the harness home is hidden from
//! workers). It is never put on a command line: curl reads its whole config (URL, Authorization
//! header and form fields) from stdin (`--config -`), so `ps` shows only `curl -K -`.
//! When Slack is not configured everything here is a no-op.

use crate::model::{Gate, GateStatus};
use crate::paths::{self, Ws};
use crate::store;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Local, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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
    let tmp = p.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all((serde_json::to_string_pretty(c)? + "\n").as_bytes())?;
    drop(f);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, &p)?;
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

// ---------- commands ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Status(Option<String>),
    Pause(String),
    Resume(String),
    Idea { slug: String, text: String },
    Approve { slug: String, gate: String },
    Reject { slug: String, gate: String },
    Help,
    /// Not understood (the text is kept for the reply).
    Unknown(String),
}

pub const HELP: &str = "*hk commands* (only you can use them)\n\
`status [slug]`  state of one competition or all\n\
`pause <slug>` / `resume <slug>`\n\
`idea <slug> <text>`  queue an idea for the experimenter\n\
`approve <slug> <gate>` / `reject <slug> <gate>`  e.g. `approve titanic g003`\n\
React :white_check_mark: or :x: on a gate message to approve or reject it.";

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// "3" and "g3" become "g003"; "g003" stays.
fn norm_gate(g: &str) -> Option<String> {
    let d = g.trim().trim_start_matches(|c| c == 'g' || c == 'G');
    if d.is_empty() || !d.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("g{:0>3}", d))
}

/// Parse one message text. Never fails: anything else is `Unknown`.
pub fn parse_command(text: &str) -> Command {
    let t = unescape(text.trim());
    let t = t.trim_matches(|c| c == '`' || c == '*');
    let mut it = t.splitn(2, char::is_whitespace);
    let mut verb = it.next().unwrap_or("").to_lowercase();
    let mut rest = it.next().unwrap_or("").trim().to_string();
    if verb == "hk" {
        let mut it = rest.splitn(2, char::is_whitespace);
        verb = it.next().unwrap_or("").to_lowercase();
        rest = it.next().unwrap_or("").trim().to_string();
    }
    let slug_ok = |s: &str| paths::validate_slug(s).is_ok();
    let unknown = || Command::Unknown(text.trim().chars().take(80).collect());
    match verb.as_str() {
        "help" | "?" => Command::Help,
        "status" => {
            if rest.is_empty() {
                Command::Status(None)
            } else if slug_ok(&rest) {
                Command::Status(Some(rest))
            } else {
                unknown()
            }
        }
        "pause" if slug_ok(&rest) => Command::Pause(rest),
        "resume" if slug_ok(&rest) => Command::Resume(rest),
        "idea" => {
            let mut p = rest.splitn(2, char::is_whitespace);
            let slug = p.next().unwrap_or("").to_string();
            let body = p.next().unwrap_or("").trim().to_string();
            if slug_ok(&slug) && !body.is_empty() {
                Command::Idea { slug, text: body }
            } else {
                unknown()
            }
        }
        "approve" | "reject" => {
            let mut p = rest.split_whitespace();
            let (Some(slug), Some(gate), None) = (p.next(), p.next(), p.next()) else { return unknown() };
            let (Some(gate), true) = (norm_gate(gate), slug_ok(slug)) else { return unknown() };
            if verb == "approve" {
                Command::Approve { slug: slug.into(), gate }
            } else {
                Command::Reject { slug: slug.into(), gate }
            }
        }
        _ => unknown(),
    }
}

/// A message from the configured human, not a bot, not an edit/join/etc.
fn is_user_message(m: &Value, user: &str) -> bool {
    m.get("user").and_then(|u| u.as_str()) == Some(user)
        && m.get("bot_id").is_none()
        && m.get("subtype").is_none()
        && m.get("text").and_then(|t| t.as_str()).is_some()
}

const APPROVE_REACTIONS: &[&str] = &["white_check_mark", "heavy_check_mark", "ballot_box_with_check"];
const REJECT_REACTIONS: &[&str] = &["x", "negative_squared_cross_mark"];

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

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GateMsg {
    slug: String,
    gate: String,
    ts: String,
    #[serde(default)]
    closed: bool,
}

fn gate_msgs_path(home: &Path) -> PathBuf {
    home.join("slack_gates.jsonl")
}

/// Latest row per (slug, gate, ts); open ones only.
fn open_gate_msgs(home: &Path) -> Result<Vec<GateMsg>> {
    let rows: Vec<GateMsg> = store::read_jsonl(&gate_msgs_path(home))?;
    let mut m: std::collections::BTreeMap<(String, String, String), GateMsg> = Default::default();
    for r in rows {
        m.insert((r.slug.clone(), r.gate.clone(), r.ts.clone()), r);
    }
    Ok(m.into_values().filter(|g| !g.closed).collect())
}

fn close_gate_msg(home: &Path, g: &GateMsg) -> Result<()> {
    store::append_jsonl(&gate_msgs_path(home), &GateMsg { closed: true, ..g.clone() })
}

#[derive(Default, Serialize, Deserialize)]
struct PollState {
    last_ts: Option<String>,
}

fn state_path(home: &Path) -> PathBuf {
    home.join("slack_state.json")
}

fn slack_now_ts() -> String {
    let n = chrono::Utc::now();
    format!("{}.{:06}", n.timestamp(), n.timestamp_subsec_micros())
}

/// Slack timestamps ("1700000000.000200") compare as (seconds, micros).
fn ts_key(s: &str) -> (u64, u64) {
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
    async fn raw(&self, method: &str, params: &[(&str, String)]) -> Result<Raw> {
        let cfg = curl_config(&self.cfg.token, method, params);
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
        let mut r = self.raw(method, params).await?;
        if r.status == 429 {
            let wait = r.retry_after.unwrap_or(5);
            if wait > 10 {
                bail!("slack {method}: rate limited, retry after {wait}s");
            }
            tokio::time::sleep(std::time::Duration::from_secs(wait.max(1))).await;
            r = self.raw(method, params).await?;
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
        let v = self.call("chat.postMessage", &p).await?;
        Ok(v.get("ts").and_then(|t| t.as_str()).map(String::from))
    }

    pub async fn post_gate(&self, slug: &str, gate: &Gate) -> Result<Option<String>> {
        let text = gate_text(slug, gate);
        let ts = self.post(&text, None).await?;
        if let Some(ts) = &ts {
            store::append_jsonl(&gate_msgs_path(&self.home), &GateMsg { slug: slug.into(), gate: gate.id.clone(), ts: ts.clone(), closed: false })?;
        }
        Ok(ts)
    }

    /// Commands since the last poll. Errors in one step are logged and do not stop the others.
    pub async fn poll(&self) -> Vec<Command> {
        let mut out = vec![];
        match self.poll_reactions().await {
            Ok(mut c) => out.append(&mut c),
            Err(e) => eprintln!("[slack] reactions: {e:#}"),
        }
        match self.poll_history().await {
            Ok(mut c) => out.append(&mut c),
            Err(e) => eprintln!("[slack] history: {e:#}"),
        }
        out
    }

    async fn poll_reactions(&self) -> Result<Vec<Command>> {
        let mut out = vec![];
        for g in open_gate_msgs(&self.home)? {
            // Decided elsewhere (CLI, another gate path)? Stop watching.
            let ws = Ws { slug: g.slug.clone(), root: self.home.join("comps").join(&g.slug) };
            let still_open = crate::ops::gates(&ws).map(|m| m.get(&g.gate).map_or(false, |x| x.status == GateStatus::Open)).unwrap_or(false);
            if !still_open {
                close_gate_msg(&self.home, &g)?;
                continue;
            }
            let v = match self
                .call("reactions.get", &[("channel", self.cfg.channel.clone()), ("timestamp", g.ts.clone()), ("full", "true".into())])
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[slack] reactions.get {}/{}: {e:#}", g.slug, g.gate);
                    continue;
                }
            };
            let reactions = v.pointer("/message/reactions").cloned().unwrap_or(Value::Null);
            match reaction_decision(&reactions, &self.cfg.user) {
                Some(true) => out.push(Command::Approve { slug: g.slug.clone(), gate: g.gate.clone() }),
                Some(false) => out.push(Command::Reject { slug: g.slug.clone(), gate: g.gate.clone() }),
                None => continue,
            }
            close_gate_msg(&self.home, &g)?;
        }
        Ok(out)
    }

    async fn poll_history(&self) -> Result<Vec<Command>> {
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
        let mut cmds = vec![];
        let mut replies = vec![];
        for m in msgs {
            let ts = m.get("ts").and_then(|t| t.as_str()).unwrap_or("0");
            if ts_key(ts) <= ts_key(&last) {
                continue;
            }
            if ts_key(ts) > ts_key(&newest) {
                newest = ts.to_string();
            }
            if !is_user_message(m, &self.cfg.user) {
                continue;
            }
            match parse_command(m["text"].as_str().unwrap_or("")) {
                Command::Help => replies.push(HELP.to_string()),
                Command::Unknown(t) => replies.push(format!("Did not understand `{}`. Say `help` for the commands.", t.replace('`', "'"))),
                c => cmds.push(c),
            }
        }
        // Persist before replying so a failed reply is not retried as a new command.
        if newest != last {
            st.last_ts = Some(newest);
            store::save_json(&state_path(&self.home), &st)?;
        }
        for r in replies {
            if let Err(e) = self.post(&r, None).await {
                eprintln!("[slack] reply: {e:#}");
            }
        }
        Ok(cmds)
    }
}

fn gate_text(slug: &str, g: &Gate) -> String {
    format!(
        "*[{slug}] gate `{}` ({})*\n{}\nReact :white_check_mark: to approve, :x: to reject (or reply `approve {slug} {}` / `reject {slug} {}`).",
        g.id, g.kind, g.summary, g.id, g.id
    )
}

// ---------- public API (no-ops when not configured) ----------

/// Post a message. Ok(None) when Slack is not configured.
pub async fn post(text: &str, blocks: Option<Value>) -> Result<Option<String>> {
    match Client::load() {
        Some(c) => c.post(text, blocks).await,
        None => Ok(None),
    }
}

/// Like `post` but skipped during quiet hours (digest and routine notices; not gates or replies).
pub async fn post_info(text: &str) -> Result<Option<String>> {
    if quiet_now() {
        return Ok(None);
    }
    post(text, None).await
}

/// Post a gate for approval by reaction and record the message.
pub async fn post_gate(slug: &str, gate: &Gate) -> Result<Option<String>> {
    match Client::load() {
        Some(c) => c.post_gate(slug, gate).await,
        None => Ok(None),
    }
}

/// Reactions on open gate messages and text commands since the last poll. Never fails because of
/// Slack; empty when not configured. Help and unknown text are answered here.
pub async fn poll_once() -> Result<Vec<Command>> {
    match Client::load() {
        Some(c) => Ok(c.poll().await),
        None => Ok(vec![]),
    }
}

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

/// `hk slack setup`: ask for token (hidden), channel id, user id; validate; save; say hello.
pub async fn setup_interactive() -> Result<()> {
    let home = paths::hk_home();
    println!("Slack setup. The bot token is read with echo off and stored with mode 600.");
    let token = prompt_secret("Bot token (xoxb-...): ")?;
    if !token.starts_with("xoxb-") {
        bail!("that does not look like a bot token (expected xoxb-...)");
    }
    let channel = prompt("Channel id (e.g. C0123ABCD or G0123ABCD): ")?;
    let user = prompt("Your Slack member id (e.g. U0123ABCD): ")?;
    if channel.is_empty() || user.is_empty() {
        bail!("channel id and user id are required");
    }
    let quiet = prompt("Quiet hours for routine posts, local HH:MM-HH:MM (blank = none): ")?;
    let digest = prompt("Daily digest time, local HH:MM (blank = 08:30): ")?;
    let quiet = if quiet.is_empty() {
        None
    } else {
        let (a, b) = quiet.split_once('-').context("quiet hours must look like 22:00-07:00")?;
        for x in [a, b] {
            NaiveTime::parse_from_str(x.trim(), "%H:%M").with_context(|| format!("'{x}' is not HH:MM"))?;
        }
        Some(Quiet { start: a.trim().into(), end: b.trim().into() })
    };
    let digest_time = if digest.is_empty() { d_digest() } else { digest };
    NaiveTime::parse_from_str(&digest_time, "%H:%M").context("digest time must be HH:MM")?;
    let cfg = SlackCfg { token, channel, user, poll_secs: d_poll(), quiet, digest_time };
    let c = Client { home: home.clone(), curl: "curl".into(), cfg };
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
    save_cfg_in(&home, &c.cfg)?;
    store::save_json(&state_path(&home), &PollState { last_ts: Some(slack_now_ts()) })?;
    match c.post("hk is connected. Say `help` for the commands.", None).await {
        Ok(_) => println!("saved {} (mode 600); sent a hello message", cfg_path_in(&home).display()),
        Err(e) => println!("saved config, but the hello message failed: {e:#}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn rx(v: Value) -> Value {
        v
    }

    #[test]
    fn parses_commands() {
        use Command::*;
        assert_eq!(parse_command("status"), Status(None));
        assert_eq!(parse_command("  Status titanic "), Status(Some("titanic".into())));
        assert_eq!(parse_command("pause titanic"), Pause("titanic".into()));
        assert_eq!(parse_command("RESUME titanic"), Resume("titanic".into()));
        assert_eq!(
            parse_command("idea titanic try a ridge stack &amp; blend <3"),
            Idea { slug: "titanic".into(), text: "try a ridge stack & blend <3".into() }
        );
        assert_eq!(parse_command("approve titanic g003"), Approve { slug: "titanic".into(), gate: "g003".into() });
        assert_eq!(parse_command("hk reject titanic 7"), Reject { slug: "titanic".into(), gate: "g007".into() });
        assert_eq!(parse_command("`approve titanic g12`"), Approve { slug: "titanic".into(), gate: "g012".into() });
        assert_eq!(parse_command("help"), Help);
        // Bad input never panics and never becomes an action.
        for bad in ["", "pause", "pause Bad Slug", "pause ../x", "idea titanic", "approve titanic", "approve titanic gX", "approve a b c d", "rm -rf /", "status Bad_Slug"] {
            assert!(matches!(parse_command(bad), Unknown(_)), "{bad}");
        }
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
        assert_eq!(reaction_decision(&rx(json!([r("white_check_mark", &[me])])), me), Some(true));
        assert_eq!(reaction_decision(&rx(json!([r("heavy_check_mark", &["U9", me])])), me), Some(true));
        assert_eq!(reaction_decision(&rx(json!([r("x", &[me])])), me), Some(false));
        // Someone else's reaction does not count; neither do unrelated emoji.
        assert_eq!(reaction_decision(&rx(json!([r("white_check_mark", &["U9"])])), me), None);
        assert_eq!(reaction_decision(&rx(json!([r("thumbsup", &[me])])), me), None);
        // Both: reject wins.
        assert_eq!(reaction_decision(&rx(json!([r("white_check_mark", &[me]), r("x", &[me])])), me), Some(false));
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
        put(d, "reactions.get.json", r#"{"ok":true,"message":{"reactions":[{"name":"white_check_mark","users":["U999"],"count":1}]}}"#);
        put(d, "conversations.history.json", r#"{"ok":true,"messages":[]}"#);
        // first poll initialises the cursor and returns nothing
        assert!(c.poll().await.is_empty());
        assert_eq!(open_gate_msgs(d).unwrap().len(), 1);

        // the configured user's tick approves once
        put(d, "reactions.get.json", r#"{"ok":true,"message":{"reactions":[{"name":"white_check_mark","users":["U999","U111"],"count":2}]}}"#);
        let cmds = c.poll().await;
        assert_eq!(cmds, vec![Command::Approve { slug: "titanic".into(), gate: "g001".into() }]);
        assert!(open_gate_msgs(d).unwrap().is_empty());
        assert!(c.poll().await.is_empty());

        // history: only the user's text commands; others and bots ignored; help answered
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
                {"user": "U111", "text": "idea titanic try catboost", "ts": format!("{}.000001", base + 2)},
            ]})
            .to_string(),
        );
        let cmds = c.poll().await;
        assert_eq!(cmds, vec![Command::Idea { slug: "titanic".into(), text: "try catboost".into() }, Command::Pause("titanic".into())]);
        // help was answered with a post
        let calls = std::fs::read_to_string(d.join("calls.log")).unwrap();
        assert!(calls.matches("chat.postMessage").count() >= 3, "{calls}");
        // the cursor advanced, so nothing is replayed
        assert!(c.poll().await.is_empty());

        // a gate decided elsewhere stops being watched without a reaction call
        mk_ws(d, "other", false);
        store::append_jsonl(&gate_msgs_path(d), &GateMsg { slug: "other".into(), gate: "g001".into(), ts: "1.1".into(), closed: false }).unwrap();
        let _ = c.poll().await;
        assert!(open_gate_msgs(d).unwrap().is_empty());

        // Slack error -> Err from call, empty from poll, no panic
        put(d, "chat.postMessage.json", r#"{"ok":false,"error":"channel_not_found"}"#);
        let e = c.post("x", None).await.unwrap_err().to_string();
        assert!(e.contains("channel_not_found"), "{e}");
        put(d, "conversations.history.json", r#"{"ok":false,"error":"not_in_channel"}"#);
        assert!(c.poll().await.is_empty());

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
        assert!(bad.poll().await.is_empty());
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
