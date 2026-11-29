//! Outgoing Slack messages: batching, quiet hours and the daily threads (docs/slack.md).
//!
//! * Pings go out at once, quiet hours or not.
//! * Posts and thread replies of one competition within 2 min merge into one message.
//! * During quiet hours posts and thread replies are held; they go out when quiet hours end.
//!   A process that exits while holding them spools them to `slack_held.jsonl`, and whichever
//!   process sends next picks them up.
//! * Thread replies go under the competition's daily parent post (`slack_threads.json`).

use crate::notify::Client;
use crate::slackfmt::{self, Level, Msg};
use crate::store;
use anyhow::Result;
use chrono::{DateTime, Duration, Local, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub fn batch_window() -> Duration {
    Duration::minutes(2)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub at: DateTime<Utc>,
    pub msg: Msg,
}

/// Messages waiting for their batch window or for quiet hours to end. Pure.
#[derive(Default, Debug)]
pub struct Outbox {
    items: Vec<Item>,
}

/// The outbox holds at most this many messages (quiet hours can be long); beyond it the
/// non-ping messages of each competition fold into one (G36).
pub const OUTBOX_CAP: usize = 200;

/// Fold the non-ping messages of each (competition, level) into one merged message; pings stay
/// as they are. Pure.
pub fn fold(items: Vec<Item>) -> Vec<Item> {
    let mut groups: BTreeMap<(Option<String>, Level), Vec<Item>> = BTreeMap::new();
    let mut out = vec![];
    for it in items {
        if it.msg.level == Level::Ping {
            out.push(it);
        } else {
            groups.entry((it.msg.slug.clone(), it.msg.level)).or_default().push(it);
        }
    }
    for (_, g) in groups {
        let at = g.iter().map(|i| i.at).min().unwrap_or_else(Utc::now);
        let n = g.len();
        if let Some(mut m) = slackfmt::merge(g.into_iter().map(|i| i.msg).collect()) {
            if n > 1 && m.context.is_none() {
                m.context = Some(format!("{n} updates folded"));
            }
            out.push(Item { at, msg: m });
        }
    }
    out.sort_by_key(|i| i.at);
    out
}

impl Outbox {
    pub fn push(&mut self, msg: Msg, at: DateTime<Utc>) {
        self.items.push(Item { at, msg });
        if self.items.len() > OUTBOX_CAP {
            self.items = fold(std::mem::take(&mut self.items));
        }
    }

    pub fn extend(&mut self, items: Vec<Item>) {
        self.items.extend(items);
        if self.items.len() > OUTBOX_CAP {
            self.items = fold(std::mem::take(&mut self.items));
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// The merged messages to send now. Pings are always due. Posts and threads are due when
    /// the oldest of their (competition, level) group is 2 min old (or `force`), never in
    /// quiet hours.
    pub fn take_due(&mut self, now: DateTime<Utc>, quiet: bool, force: bool) -> Vec<Msg> {
        let mut groups: BTreeMap<(Option<String>, Level), Vec<Item>> = BTreeMap::new();
        for it in self.items.drain(..) {
            groups.entry((it.msg.slug.clone(), it.msg.level)).or_default().push(it);
        }
        let mut out = vec![];
        for ((_, level), items) in groups {
            let oldest = items.iter().map(|i| i.at).min().unwrap_or(now);
            let due = level == Level::Ping || (!quiet && (force || now - oldest >= batch_window()));
            if due {
                if level == Level::Ping {
                    // Pings are never merged: each one needs its own answer.
                    out.extend(items.into_iter().map(|i| i.msg));
                } else if let Some(m) = slackfmt::merge(items.into_iter().map(|i| i.msg).collect()) {
                    out.push(m);
                }
            } else {
                self.items.extend(items);
            }
        }
        out
    }

    /// Everything still waiting (for the spool at exit).
    pub fn take_all(&mut self) -> Vec<Item> {
        std::mem::take(&mut self.items)
    }
}

// ---------- the spool of held messages ----------

fn held_path(home: &Path) -> PathBuf {
    home.join("slack_held.jsonl")
}

pub fn spool(home: &Path, items: &[Item]) -> Result<()> {
    for it in items {
        store::append_jsonl(&held_path(home), it)?;
    }
    Ok(())
}

pub fn has_held(home: &Path) -> bool {
    held_path(home).exists()
}

/// Take the spooled messages (atomically: one process gets them).
pub fn claim_held(home: &Path) -> Vec<Item> {
    let p = held_path(home);
    if !p.exists() {
        return vec![];
    }
    let claim = home.join(format!("slack_held.claim.{}.{}", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap_or(0)));
    if std::fs::rename(&p, &claim).is_err() {
        return vec![];
    }
    let v: Vec<Item> = store::read_jsonl(&claim).unwrap_or_default();
    let _ = std::fs::remove_file(&claim);
    v
}

// ---------- daily parent posts ----------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Parent {
    date: String,
    ts: String,
}

fn threads_path(home: &Path) -> PathBuf {
    home.join("slack_threads.json")
}

/// Today's parent post for a competition, posted on first use.
pub async fn daily_parent(c: &Client, slug: &str) -> Result<Option<String>> {
    let today = Local::now().date_naive().to_string();
    let mut all: BTreeMap<String, Parent> = store::load_json(&threads_path(&c.home)).unwrap_or_default();
    if let Some(p) = all.get(slug).filter(|p| p.date == today) {
        return Ok(Some(p.ts.clone()));
    }
    let head = format!("activity on {}", Local::now().format("%a %d %b"));
    let m = Msg::new(Some(slug), Level::Post, head).ctx("Submissions, pauses and housekeeping for today, in this thread.");
    let Some(ts) = c.post_msg(&m, None).await? else { return Ok(None) };
    all.insert(slug.into(), Parent { date: today, ts: ts.clone() });
    store::save_json(&threads_path(&c.home), &all)?;
    Ok(Some(ts))
}

/// Send one (merged) message at its level.
pub async fn send(c: &Client, m: &Msg) -> Result<()> {
    match (m.level, &m.slug) {
        (Level::Thread, Some(slug)) => {
            let parent = daily_parent(c, slug).await?;
            // Inside the thread the competition name is redundant.
            let mut r = m.clone();
            r.slug = None;
            c.post_msg(&r, parent.as_deref()).await?;
        }
        _ => {
            c.post_msg(m, None).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(slug: &str, level: Level, head: &str) -> Msg {
        Msg::new(Some(slug), level, head)
    }

    #[test]
    fn batching_merges_per_competition_after_two_minutes() {
        let t0 = Utc::now();
        let mut o = Outbox::default();
        o.push(m("a", Level::Post, "one"), t0);
        o.push(m("a", Level::Post, "two"), t0 + Duration::seconds(30));
        o.push(m("b", Level::Post, "other"), t0 + Duration::seconds(60));
        o.push(m("a", Level::Thread, "submitted"), t0);
        assert!(o.take_due(t0 + Duration::seconds(90), false, false).is_empty(), "inside the window");
        let due = o.take_due(t0 + Duration::seconds(121), false, false);
        // a/Post (two merged into one) and a/Thread; b is still young.
        assert_eq!(due.len(), 2, "{due:?}");
        let post = due.iter().find(|x| x.level == Level::Post).unwrap();
        assert_eq!(post.head, "one");
        assert_eq!(post.lines, vec!["two".to_string()]);
        assert_eq!(o.len(), 1);
        let due = o.take_due(t0 + Duration::seconds(181), false, false);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].slug.as_deref(), Some("b"));
    }

    #[test]
    fn quiet_hours_hold_posts_but_not_pings() {
        let t0 = Utc::now();
        let mut o = Outbox::default();
        o.push(m("a", Level::Post, "champion"), t0);
        o.push(m("a", Level::Thread, "pausing"), t0);
        o.push(m("a", Level::Ping, "gate"), t0);
        o.push(m("a", Level::Ping, "worker killed"), t0);
        let due = o.take_due(t0 + Duration::hours(3), true, true);
        assert_eq!(due.iter().map(|x| x.head.as_str()).collect::<Vec<_>>(), ["gate", "worker killed"], "pings go out at once and unmerged");
        assert_eq!(o.len(), 2, "the rest is held");
        // Quiet hours end: everything held goes out.
        let due = o.take_due(t0 + Duration::hours(8), false, false);
        assert_eq!(due.len(), 2);
        assert_eq!(o.len(), 0);
    }

    #[test]
    fn force_sends_young_batches_and_spool_round_trips() {
        let t0 = Utc::now();
        let mut o = Outbox::default();
        o.push(m("a", Level::Post, "x"), t0);
        assert_eq!(o.take_due(t0, false, true).len(), 1);
        o.push(m("a", Level::Post, "held"), t0);
        assert!(o.take_due(t0, true, true).is_empty(), "force does not override quiet hours");
        let tmp = tempfile::tempdir().unwrap();
        spool(tmp.path(), &o.take_all()).unwrap();
        let back = claim_held(tmp.path());
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].msg.head, "held");
        assert!(claim_held(tmp.path()).is_empty(), "claimed once");
    }
}
