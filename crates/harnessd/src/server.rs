//! Tool server: answers worker tool calls over a Unix socket, authorized by role. OWNER: worker agent D.

use crate::model::{Comp, LedgerRow};
use crate::paths::Ws;
use crate::{context, lint, store};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

pub struct ServerCtx {
    pub ws: Ws,
    pub comp: Comp,
    pub role: String,
    pub exp: String,
    /// Set by a successful `experiment_submit`: the worker's notes.
    pub submitted: Mutex<Option<String>>,
    /// The structured outcome of that submit: {outcome, evidence, claim} (objective workers).
    pub outcome: Mutex<Option<Value>>,
    /// Set by `verdict_submit` (auditor).
    pub verdict: Mutex<Option<crate::model::Verdict>>,
    /// Set by `plan_diff_propose` (strategist); the caller opens the gate.
    pub plan_diff: Mutex<Option<crate::model::PlanDiff>>,
    /// Ids of ideas accepted through `idea_propose` during this worker's run.
    pub proposed: Mutex<Vec<String>>,
    /// Per-run MCP call log: sequence numbers, per-category budgets, identical-call dedup.
    pub calls: Mutex<CallLog>,
    /// Per-session PreToolUse/PostToolUse state (re-reads, repeated commands, error signatures).
    pub hooks: Mutex<HookState>,
    /// Set when a loop is detected (4th identical command, or 4th identical error signature):
    /// `debug-failed: <signature>`. The step/engine reads it to stop and escalate.
    pub loop_detected: Mutex<Option<String>>,
    /// Ids of facts accepted through `verdict_submit` during this run.
    pub facts_accepted: Mutex<Vec<String>>,
    /// Researcher: the question this run answers.
    pub question: Mutex<Option<String>>,
    /// Researcher: (kind, id) of every `research_record` write (the end-of-run contract).
    pub research: Mutex<Vec<(String, String)>>,
    /// Strategist: `research_ask` calls this run.
    pub asks: Mutex<u32>,
    /// Digester: the topic ids of this run's batch (`discussion_record` refuses others), and
    /// what it recorded.
    pub digest_batch: Mutex<Vec<u64>>,
    /// The solution sha a near-duplicate warning was given for (resubmitting it confirms).
    pub near_dup_warned: Mutex<Option<String>>,
    pub digest_result: Mutex<Option<String>>,
}

impl ServerCtx {
    pub fn new(ws: Ws, comp: Comp, role: &str, exp: &str) -> Self {
        ServerCtx {
            ws,
            comp,
            role: role.into(),
            exp: exp.into(),
            submitted: Mutex::new(None),
            outcome: Mutex::new(None),
            verdict: Mutex::new(None),
            plan_diff: Mutex::new(None),
            proposed: Mutex::new(vec![]),
            calls: Mutex::new(CallLog::default()),
            hooks: Mutex::new(HookState::default()),
            loop_detected: Mutex::new(None),
            facts_accepted: Mutex::new(vec![]),
            question: Mutex::new(None),
            research: Mutex::new(vec![]),
            asks: Mutex::new(0),
            digest_batch: Mutex::new(vec![]),
            near_dup_warned: Mutex::new(None),
            digest_result: Mutex::new(None),
        }
    }
}

const MAX_REQUEST_BYTES: u64 = 1 << 20;
const MAX_NOTES_CHARS: usize = 2000;
const MAX_CARD_BYTES: usize = 4096;

/// Tools listed to MCP for a role.
pub fn listed_tools(role: &str) -> &'static [&'static str] {
    match role {
        "experimenter" => &["goal_show", "plan_show", "ledger_query", "result_card", "experiment_submit", "kaggle_analyze"],
        "strategist" => &[
            "goal_show",
            "plan_show",
            "ledger_query",
            "result_card",
            "ideas_list",
            "tombstones_list",
            "profile_show",
            "idea_propose",
            "plan_diff_propose",
            "kaggle_read",
            "read_note",
            "research_ask",
            "cv_change_propose",
            "data_propose",
        ],
        // Research lane (docs/research-lane.md): ids only, no Bash and no Write.
        "researcher" => &["kaggle_read", "read_note", "paper_search", "paper_read", "code_search", "analysis_run", "research_record", "idea_propose", "data_propose"],
        // Wave 2 (T5): the minimal set. Goal and plan are in its brief, and its built-ins are
        // Read and Grep (no code mode). cv_change_propose stays: the auditor is the one woken
        // on a transfer break (cv.rs, wave-2 V2/V3).
        "auditor" => &["result_card", "verdict_submit", "cv_change_propose"],
        // Fresh eyes (docs/m1-s3.md): mission, data profile, CV scheme, tombstone claims and the
        // champion's score only; never the champion's code, the plan, the idea list or public notebooks.
        "strategist_fresh" => &["goal_show", "profile_show", "tombstones_list", "idea_propose"],
        // Discussion watcher (discussions.rs): records claims, nothing else.
        "digester" => &["discussion_record"],
        // Prior-work reader (prior_work.rs): records checked claims, nothing else.
        "prior_reader" => &["prior_record"],
        // Adapter author (adapter.rs): writes and checks the competition adapter; cannot approve it.
        "adapter_author" => &["kaggle_read", "adapter_write", "adapter_probe", "adapter_selftest"],
        _ => &[],
    }
}

/// Internal tools (hooks) allowed for every role but not listed.
const INTERNAL_TOOLS: &[&str] = &["goal_line", "goal_block", "hook_pretool", "hook_posttool", "hook_reset"];

fn authorized(role: &str, tool: &str) -> bool {
    INTERNAL_TOOLS.contains(&tool) || listed_tools(role).contains(&tool)
}

fn all_defs() -> Vec<Value> {
    vec![
        crate::xdata::tool_def(),
        json!({
            "name": "goal_show",
            "description": "Show the competition goal: objective, current champion, frontier, gap and phase.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "plan_show",
            "description": "Show the live plan: current bet, champion family, kill criterion.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "ledger_query",
            "description": "List past experiments, newest first: status, holdout score, idea, notes.",
            "inputSchema": {"type": "object", "properties": {
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10, "description": "Rows to return (max 50)."},
                "offset": {"type": "integer", "minimum": 0, "default": 0, "description": "Rows to skip."},
                "status": {"type": "string", "description": "Only rows with this status, e.g. scored, lint_failed, run_failed."}
            }, "additionalProperties": false}
        }),
        json!({
            "name": "result_card",
            "description": "Full result card of one finished experiment (metrics, diagnostics).",
            "inputSchema": {"type": "object", "properties": {
                "exp": {"type": "string", "pattern": "^e\\d{4}$", "description": "Experiment id, e.g. e0007."}
            }, "required": ["exp"], "additionalProperties": false}
        }),
        json!({
            "name": "kaggle_analyze",
            "description": "Exact-objective competitions: run an analysis script (a .py file in your experiment folder) in a Kaggle CPU kernel (4 cores, ~30 GB) with the task champion attached as in a build (hk.champion_path(task)). Use it for any Step-1 measurement that needs the champion's bytes or more than a light local check. Prints of the script come back (the last ~6000 characters). Waits up to wait_min minutes; a longer run returns a handle: call again with handle=... to keep waiting.",
            "inputSchema": {"type": "object", "properties": {
                "script": {"type": "string", "maxLength": 200, "description": "Path relative to work/, inside your experiment folder, e.g. e0060/census.py."},
                "task": {"type": "string", "maxLength": 40, "description": "Whose champion to attach (default: this experiment's task)."},
                "wait_min": {"type": "integer", "minimum": 1, "maximum": 25, "default": 20, "description": "Minutes to wait in this call."},
                "handle": {"type": "string", "maxLength": 200, "description": "Keep waiting on an analysis started earlier (its handle)."}
            }, "additionalProperties": false}
        }),
        json!({
            "name": "experiment_submit",
            "description": "Submit your finished solution.py for this experiment. The harness lints it, then runs a smoke kernel and the full run. Returns lint problems to fix if rejected.",
            "inputSchema": {"type": "object", "properties": {
                "notes": {"type": "string", "maxLength": 2000, "description": "Your observations, surprises and what you would try next."},
                "outcome": {"type": "string", "enum": ["candidate", "refuted", "blocked"], "default": "candidate", "description": "candidate: solution.py is your attempt (it is run and scored). refuted: you measured that the idea cannot work (recorded as a dead end; nothing is run). blocked: you cannot test it without something you lack, say what (nothing is run; an allowed public input is not a block: list it in `inputs`)."},
                "evidence": {"type": "string", "maxLength": 1500, "description": "Exact-objective competitions: the Step-1 number you measured and how (required for every outcome; a copy of the champion is not a candidate). Other competitions: for refuted, the number you measured; for blocked, what you lack."},
                "claim": {"type": "string", "maxLength": 300, "description": "For refuted: the claim your evidence falsifies, in one sentence."},
                "inputs": {"type": "array", "maxItems": 20, "items": {"type": "string", "maxLength": 200}, "description": "Public inputs your solution reads (e.g. \"dataset:owner/slug\", \"model:owner/slug\", \"kernel:owner/slug\"): any of the competition's allowed sources (listed in your brief). The harness attaches them to your kernels and the lint accepts their mount paths."},
                "share": {"type": "array", "maxItems": 3, "description": "Reusable modules from your experiment folder to keep for later workers (importable as `from lib import <name>`).", "items": {"type": "object", "properties": {
                    "path": {"type": "string", "maxLength": 200, "description": "e.g. e0060/kmb.py"},
                    "about": {"type": "string", "maxLength": 160, "description": "What it does, one line."}
                }, "required": ["path", "about"], "additionalProperties": false}}
            }, "required": ["notes"], "additionalProperties": false}
        }),
        json!({
            "name": "ideas_list",
            "description": "List ideas in the queue (one line each: id, source, priority, status, family, text).",
            "inputSchema": {"type": "object", "properties": {
                "status": {"type": "string", "enum": ["queued", "running", "done", "rejected", "all"], "default": "queued", "description": "Which ideas to list."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 20, "description": "Rows to return (max 50)."}
            }, "additionalProperties": false}
        }),
        json!({
            "name": "tombstones_list",
            "description": "List tombstones: claims that were falsified, with the reason and evidence. Proposals matching one are refused.",
            "inputSchema": {"type": "object", "properties": {
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 20, "description": "Rows to return (max 50)."}
            }, "additionalProperties": false}
        }),
        json!({
            "name": "profile_show",
            "description": "Show the data profile of the competition (columns, types, missingness, target balance; no holdout information).",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "idea_propose",
            "description": "Propose 1-8 experiment ideas. The harness refuses ideas that match a tombstone or an existing idea (and shows the evidence), and ideas without a mechanism and a pre-registered test.",
            "inputSchema": {"type": "object", "properties": {
                "ideas": {"type": "array", "minItems": 1, "maxItems": 8, "items": idea_draft_schema()}
            }, "required": ["ideas"], "additionalProperties": false}
        }),
        json!({
            "name": "plan_diff_propose",
            "description": "Propose a replacement for the live plan. The harness opens a plan_diff gate that applies after a 6 h veto window unless the user rejects it. A later call in the same run replaces this one.",
            "inputSchema": {"type": "object", "properties": {
                "bet": {"type": "string", "minLength": 20, "description": "The bet: what we are trying and why it should close the gap."},
                "champion_family": {"type": "string", "description": "Model family of the current champion."},
                "kill_criterion": {"type": "string", "description": "When to abandon the bet; must contain a number or a date."},
                "review_at": {"type": "string", "description": "Optional review date, e.g. 2026-12-01."},
                "rationale": {"type": "string", "description": "Why change the plan now."},
                "expected_gain": {"type": "string", "description": "Expected gain and how it will be measured."},
                "evidence": {"type": "array", "minItems": 1, "items": {"type": "string"}, "description": "Experiment ids, result facts or source references."}
            }, "required": ["bet", "champion_family", "kill_criterion", "rationale", "expected_gain", "evidence"], "additionalProperties": false}
        }),
        json!({
            "name": "cv_change_propose",
            "description": "Propose a different CV scheme (e.g. after a CV->LB transfer break or a measured train/test shift). It opens a user gate that never auto-applies; approval starts a new split epoch and re-scores the champion and top banked runs. Give the evidence.",
            "inputSchema": {"type": "object", "properties": {
                "spec": {"type": "object", "description": "The new scheme: scheme (random|stratified|group|stratified_group|time|group_time) plus time_col, group_col, gap, horizon, purge, embargo, holdout_share where relevant.",
                    "properties": {"scheme": {"type": "string", "enum": ["random", "stratified", "group", "stratified_group", "time", "group_time"]}},
                    "required": ["scheme"]},
                "why": {"type": "string", "minLength": 30, "maxLength": 1500, "description": "The evidence: transfer points, adversarial AUC, fact ids, exp ids."}
            }, "required": ["spec", "why"], "additionalProperties": false}
        }),
        json!({
            "name": "verdict_submit",
            "description": "Submit the audit verdict for this experiment, in the fixed schema. The harness applies it (tombstone, extracted ideas, unbanking on fail or confirmed leakage).",
            "inputSchema": {"type": "object", "properties": {
                "verdict": {"type": "string", "enum": ["pass", "flag", "fail"]},
                "leakage": {"type": "string", "enum": ["none", "suspected", "confirmed"]},
                "claims_ok": {"type": "boolean", "description": "Do the worker's claims match the harness evidence?"},
                "notes": {"type": "string", "maxLength": 2000, "description": "Findings with evidence."},
                "tombstone": {"type": "object", "properties": {
                    "claim": {"type": "string"}, "reason": {"type": "string"}
                }, "required": ["claim", "reason"], "additionalProperties": false, "description": "A falsified claim, only with evidence."},
                "ideas": {"type": "array", "maxItems": 5, "items": idea_draft_schema()},
                "facts": {"type": "array", "maxItems": 5, "items": crate::facts::draft_schema(), "description": "Up to 5 facts later runs can rely on; each number must appear in the cited evidence."},
                "directions": {"type": "array", "maxItems": 12, "description": "Drift check: one entry per user direction (D-id) in your system prompt.", "items": {"type": "object", "properties": {
                    "id": {"type": "string", "description": "Direction id, e.g. D2."},
                    "status": {"type": "string", "enum": ["honoured", "violated", "n/a"]},
                    "evidence": {"type": "string", "maxLength": 300, "description": "Evidence id: exp id, file:line or card field. Required unless n/a."}
                }, "required": ["id", "status"], "additionalProperties": false}}
            }, "required": ["verdict", "leakage", "claims_ok", "notes"], "additionalProperties": false}
        }),
        json!({
            "name": "kaggle_read",
            "description": "Read-only Kaggle access for this competition. kind: topics (discussion list), topic (one discussion with comments), pages (rules/description pages), leaderboard (top teams), kernels (public notebooks), kernel (a notebook's code), search (Kaggle-wide discussion/notebook search), writeups (Kaggle-wide search of competition write-ups, query = terms), writeup (one write-up topic by id, from any competition). Reads are kept on disk: a notebook or discussion you read before returns its stored digest and your notes (full=true for the whole text). Long texts come in parts.",
            "inputSchema": {"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["topics", "topic", "pages", "leaderboard", "kernels", "kernel", "search", "writeups", "writeup"]},
                "sort": {"type": "string", "description": "topics: hot|recent|top. kernels: voteCount|dateRun|scoreDescending."},
                "page": {"type": "integer", "minimum": 1, "default": 1, "description": "topics, kernels: page number."},
                "id": {"type": "integer", "minimum": 1, "description": "topic, writeup: discussion topic id."},
                "name": {"type": "string", "description": "pages: page name, e.g. rules. Omit to list the page names."},
                "n": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10, "description": "leaderboard: number of teams."},
                "ref": {"type": "string", "description": "kernel: notebook ref owner/slug."},
                "query": {"type": "string", "maxLength": 200, "description": "search, writeups: terms."},
                "type": {"type": "string", "enum": ["discussion", "notebook"], "default": "discussion", "description": "search: what to search."},
                "full": {"type": "boolean", "default": false, "description": "kernel, topic: return the full text even if you read it before."},
                "part": {"type": "integer", "minimum": 1, "default": 1, "description": "Which part of a long text."}
            }, "required": ["kind"], "additionalProperties": false}
        }),
        json!({
            "name": "read_note",
            "description": "Record what you take from a notebook or discussion you read with kaggle_read: adopt, reject or later, with a one-line note. Later reads and briefs show it, so nobody re-reads it to decide again.",
            "inputSchema": {"type": "object", "properties": {
                "ref": {"type": "string", "description": "Notebook ref owner/slug, or a discussion topic id."},
                "verdict": {"type": "string", "enum": ["adopt", "reject", "later"]},
                "note": {"type": "string", "maxLength": 500, "description": "What to adopt or why not."}
            }, "required": ["ref", "verdict", "note"], "additionalProperties": false}
        }),
        json!({
            "name": "adapter_write",
            "description": "Save the full adapter.py source (replaces the previous one). It must follow the contract in your brief; it is compile-checked and capped at 60 KB.",
            "inputSchema": {"type": "object", "properties": {"source": {"type": "string", "maxLength": 60000}}, "required": ["source"], "additionalProperties": false}
        }),
        json!({
            "name": "adapter_probe",
            "description": "Run a short Python probe of the competition data in a Kaggle kernel with the competition attached under /kaggle/input (ROOT). Print what you need; returns the end of the output (6 KB). Takes minutes: probe rarely and purposefully.",
            "inputSchema": {"type": "object", "properties": {"code": {"type": "string", "maxLength": 8000}}, "required": ["code"], "additionalProperties": false}
        }),
        json!({
            "name": "adapter_selftest",
            "description": "Run the harness self-test of the saved adapter.py in a Kaggle kernel: unique units, key coverage, metric invariants (perfect beats baseline, order-free, misaligned is worse, unit scores aggregate), prepare/load round trip, a leak probe, the submission writer. Returns every check.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "prior_record",
            "description": "Record up to 20 claims about the earlier work. Each: kind (rule|fact|dead_end|idea|resource), claim (prose, 15-400 chars, no code), evidence (file path relative to the source root), quote (10-300 chars copied verbatim from that file; every number in the claim must be in it), optional family, task, measured_on (local_cv|public_lb|rule|other), numbers, dated.",
            "inputSchema": {"type": "object", "properties": {"records": {"type": "array", "maxItems": 20, "items": {"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["rule", "fact", "dead_end", "idea", "resource"]},
                "claim": {"type": "string", "maxLength": 400},
                "evidence": {"type": "string"},
                "quote": {"type": "string", "maxLength": 300},
                "family": {"type": "string"},
                "task": {"type": "string"},
                "measured_on": {"type": "string", "enum": ["local_cv", "public_lb", "rule", "other"]},
                "numbers": {"type": "array", "items": {"type": "object", "properties": {"what": {"type": "string"}, "value": {"type": "number"}}, "required": ["what", "value"]}},
                "dated": {"type": "string"}
            }, "required": ["kind", "claim", "evidence", "quote"], "additionalProperties": false}}}, "required": ["records"], "additionalProperties": false}
        }),
        json!({
            "name": "discussion_record",
            "description": "Record what the forum threads of this batch say that helps win: per topic, 0-5 entries. Call once with every topic.",
            "inputSchema": {"type": "object", "properties": {
                "topics": {"type": "array", "maxItems": 12, "items": {"type": "object", "properties": {
                    "topic_id": {"type": "integer"},
                    "entries": {"type": "array", "maxItems": 5, "items": {"type": "object", "properties": {
                        "kind": {"type": "string", "enum": ["rule_clarification", "data_issue", "lb_cv_insight", "technique", "dead_end", "tool_or_notebook"]},
                        "claim": {"type": "string", "maxLength": 300},
                        "numbers": {"type": "array", "maxItems": 4, "items": {"type": "object", "properties": {"what": {"type": "string"}, "value": {"type": "number"}}, "required": ["what", "value"]}},
                        "importance": {"type": "integer", "minimum": 1, "maximum": 3},
                        "supersedes": {"type": "string", "description": "id of a known entry this replaces"}
                    }, "required": ["kind", "claim", "importance"], "additionalProperties": false}}
                }, "required": ["topic_id", "entries"], "additionalProperties": false}}
            }, "required": ["topics"], "additionalProperties": false}
        }),
        json!({
            "name": "research_ask",
            "description": "Ask the researcher one question (at most 1 per run, 3 open at once). It must name the decision it informs: a queued idea id or \"plan\" (the plan bet). The researcher answers with verified ideas, a tombstone draft or a no-fit record; its findings appear in the RESEARCH section of later briefs.",
            "inputSchema": {"type": "object", "properties": {
                "question": {"type": "string", "minLength": 20, "maxLength": 600, "description": "The question, e.g. best known methods for X under shift Y on our data."},
                "decision_hook": {"type": "string", "description": "The queued idea id (i0012) or \"plan\" that the answer decides."},
                "kill_by": {"type": "string", "description": "When the question is dropped if unanswered: a date (2026-12-05) or a duration (48h, 3d)."}
            }, "required": ["question", "decision_hook", "kill_by"], "additionalProperties": false}
        }),
        json!({
            "name": "paper_search",
            "description": "Search papers (Semantic Scholar, arXiv, Hugging Face Papers; code links from pwc-archive). Returns one line per paper with its id, ranked by the harness: code exists, weights exist, influential citations, recency. mode=snippets returns passages; mode=similar needs id. Never fetches a paper: use paper_read.",
            "inputSchema": {"type": "object", "properties": {
                "query": {"type": "string", "maxLength": 200, "description": "search, snippets: terms (no URLs)."},
                "mode": {"type": "string", "enum": ["search", "snippets", "similar"], "default": "search"},
                "id": {"type": "string", "description": "similar: a paper id (arXiv:2306.05685, S2:<hex>, DOI:10.x/y)."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 10, "default": 8}
            }, "additionalProperties": false}
        }),
        json!({
            "name": "paper_read",
            "description": "Read a paper by id (arXiv:2306.05685[vN]). The first call returns its table of contents and abstract; then one named section per call (at most 6k chars; long sections in parts). Results tables are kept as text. Pass ids only: the harness builds every URL.",
            "inputSchema": {"type": "object", "properties": {
                "id": {"type": "string", "description": "Paper id, e.g. arXiv:2306.05685 or arXiv:2306.05685v4."},
                "section": {"type": "string", "maxLength": 120, "description": "Section name or number from the table of contents, or abstract. Omit for the table of contents."},
                "part": {"type": "integer", "minimum": 1, "default": 1}
            }, "required": ["id"], "additionalProperties": false}
        }),
        json!({
            "name": "code_search",
            "description": "Find and read released code. query: GitHub repository search (stars, last push, SPDX licence). paper: the repos linked to a paper (Hugging Face Papers, pwc-archive). repo: a repo card (licence, README, file tree), pinned at its head commit. repo + path: one file at that pinned commit (at most 300 lines from start). Licences: MIT, Apache-2.0, BSD, CC-BY, CC0 are usable; OpenRAIL, Llama/Gemma and non-commercial need the user; others are not usable.",
            "inputSchema": {"type": "object", "properties": {
                "query": {"type": "string", "maxLength": 200},
                "paper": {"type": "string", "description": "Paper id (arXiv:...)."},
                "repo": {"type": "string", "description": "gh:owner/repo"},
                "path": {"type": "string", "maxLength": 300, "description": "File path from the repo's file list."},
                "start": {"type": "integer", "minimum": 1, "default": 1}
            }, "additionalProperties": false}
        }),
        json!({
            "name": "analysis_run",
            "description": "Run a short Python check on our own labelled sample (read-only, in the working directory: train.csv, test.csv; never the holdout) to test whether a method applies: distributions, group structure, shift, a quick baseline. No network; 90 s; output capped at 4k chars.",
            "inputSchema": {"type": "object", "properties": {
                "code": {"type": "string", "maxLength": 6000, "description": "Python 3 source; pandas, numpy and scikit-learn are available; print what you need."}
            }, "required": ["code"], "additionalProperties": false}
        }),
        json!({
            "name": "research_record",
            "description": "Write to the research memory (schema'd; checked by the harness). kind=paper: a paper you read (id, method, claim {gain, metric, setting, quote ≤300 chars verbatim from the cached section, section}, strength A-D, data_fact/metric_fact ids, gpu_hours, status, podium_topic). kind=claim: an observation (with quote+paper+section, topic or exp) or an inference (derives_from observation ids). kind=no_fit: ≥2 candidates, each {id, ruled_out_by: fact/claim/exp/paper id, reason}. kind=tombstone: a method that cannot work here (claim, reason, evidence ids, paper, scope). kind=priors_card: the onboarding priors card (text, refs). kind=missed / kind=prior: post-close sweep only.",
            "inputSchema": {"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["paper", "claim", "no_fit", "tombstone", "priors_card", "missed", "prior"]},
                "id": {"type": "string", "description": "paper: the paper id."},
                "title": {"type": "string", "maxLength": 300, "description": "paper: the exact title, only when you have no id (search-match)."},
                "method": {"type": "string", "maxLength": 400},
                "claim": {"type": "object", "properties": {
                    "gain": {"type": "string"}, "metric": {"type": "string"}, "setting": {"type": "string"},
                    "quote": {"type": "string", "maxLength": 300}, "section": {"type": "string"}
                }, "additionalProperties": false},
                "strength": {"type": "string", "enum": ["A", "B", "C", "D"]},
                "status": {"type": "string", "enum": ["candidate", "adopted", "rejected"]},
                "reason": {"type": "string", "maxLength": 300},
                "data_fact": {"type": "string"}, "metric_fact": {"type": "string"},
                "gpu_hours": {"type": "number", "minimum": 0},
                "podium_topic": {"type": "integer"},
                "replicated_exp": {"type": "string"},
                "claim_kind": {"type": "string", "enum": ["observation", "inference"]},
                "text": {"type": "string", "maxLength": 1200},
                "paper": {"type": "string"}, "section": {"type": "string"}, "quote": {"type": "string", "maxLength": 300},
                "topic": {"type": "integer"}, "exp": {"type": "string"},
                "derives_from": {"type": "array", "items": {"type": "string"}},
                "candidates": {"type": "array", "maxItems": 8, "items": {"type": "object", "properties": {
                    "id": {"type": "string"}, "ruled_out_by": {"type": "string"}, "reason": {"type": "string"}
                }, "required": ["id", "ruled_out_by", "reason"], "additionalProperties": false}},
                "evidence": {"type": "array", "items": {"type": "string"}},
                "family": {"type": "string"}, "setting": {"type": "string"},
                "refs": {"type": "array", "items": {"type": "string"}},
                "technique": {"type": "string", "maxLength": 300}, "conditions": {"type": "string", "maxLength": 300},
                "podium_topics": {"type": "array", "items": {"type": "integer"}},
                "our_delta": {"type": "number"}
            }, "required": ["kind"], "additionalProperties": false}
        }),
    ]
}

fn idea_draft_schema() -> Value {
    json!({"type": "object", "properties": {
        "text": {"type": "string", "description": "The idea in one or two sentences."},
        "mechanism": {"type": "string", "description": "Why it should work on this data."},
        "test": {"type": "string", "description": "Pre-registered test: which result confirms or refutes it."},
        "family": {"type": "string", "description": "Model/approach family."},
        "parent": {"type": "string", "pattern": "^e\\d{4}$", "description": "Experiment to build on."},
        "priority": {"type": "integer", "minimum": 1, "maximum": 5, "description": "1 highest, default 3."},
        "refs": {"type": "array", "items": {"type": "string"}, "description": "Papers, writeups, experiment ids."},
        "runtime_h": {"type": "number", "minimum": 0, "maximum": 12, "description": "Expected CPU hours of one full run on the whole data. Set it when reproducing or fusing public notebooks that run for hours (read their runtime): above 1 h the run skips the 30-minute smoke and gets a timeout up to the competition's notebook limit."}
    }, "required": ["text", "mechanism", "test"], "additionalProperties": false})
}

/// The researcher's idea schema: the normal draft plus the research fields the gate checks.
fn research_idea_schema() -> Value {
    let mut s = idea_draft_schema();
    let props = s["properties"].as_object_mut().unwrap();
    props.insert("lever".into(), json!({"type": "string", "enum": crate::research::memory::LEVERS, "description": "Lever category: ARCH, PL, EXT, DI, PP, CV or ENS."}));
    props.insert("gpu_hours".into(), json!({"type": "number", "minimum": 0, "maximum": 9, "description": "GPU-hour estimate of the full run (0 for CPU)."}));
    props.insert("ablation".into(), json!({"type": "string", "description": "Ablation plan: the single change on the parent that isolates the method's effect."}));
    props.insert("changes".into(), json!({"type": "string", "enum": ["lever", "family", "none"], "description": "What it changes relative to the champion."}));
    props.insert("paper".into(), json!({"type": "string", "description": "The recorded paper it transfers (id), if any."}));
    props.insert("repo".into(), json!({"type": "string", "description": "gh:owner/repo@sha of the code it uses (as code_search pinned it), if any."}));
    props.insert("changed_condition".into(), json!({"type": "string", "description": "Only to re-propose a tombstoned method: the condition that has changed."}));
    props.insert("external".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Kaggle datasets/models it needs (must be on allowed_sources)."}));
    s["required"] = json!(["text", "mechanism", "test", "lever", "gpu_hours", "ablation", "changes", "refs"]);
    s
}

/// MCP tool definitions (name, description, inputSchema) for a role.
pub fn tool_defs(role: &str) -> Vec<Value> {
    let allowed = listed_tools(role);
    all_defs()
        .into_iter()
        .filter(|d| d["name"].as_str().map_or(false, |n| allowed.contains(&n)))
        .map(|mut d| {
            if role == "researcher" && d["name"] == "idea_propose" {
                d["description"] = json!("Propose 1-6 research ideas. Each needs a verified ref (a recorded paper, a read Kaggle topic as kaggle:<id>, or a pinned repo), a lever, a GPU-hour estimate, an ablation plan and a pre-registered test stated in seed σ. Ideas matching a tombstone or an existing idea are refused with the evidence.");
                d["inputSchema"]["properties"]["ideas"] = json!({"type": "array", "minItems": 1, "maxItems": 6, "items": research_idea_schema()});
            }
            d
        })
        .collect()
}

/// Bind `socket` and serve until the returned handle is aborted.
/// Stops a tool server and removes its socket when dropped, on every exit path (an early `?`
/// would otherwise leave the accept loop running and the socket bound).
pub struct ServeGuard(tokio::task::AbortHandle, PathBuf);

impl ServeGuard {
    pub fn new(h: &tokio::task::JoinHandle<()>, socket: &std::path::Path) -> ServeGuard {
        ServeGuard(h.abort_handle(), socket.to_path_buf())
    }
}

impl Drop for ServeGuard {
    fn drop(&mut self) {
        self.0.abort();
        let _ = std::fs::remove_file(&self.1);
        registry().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.1);
    }
}

/// The context served at each socket, so the own loop (agent.rs) dispatches in-process to the
/// same handlers and per-run state a worker's MCP calls reach today.
fn registry() -> &'static Mutex<std::collections::HashMap<PathBuf, std::sync::Weak<ServerCtx>>> {
    static R: std::sync::OnceLock<Mutex<std::collections::HashMap<PathBuf, std::sync::Weak<ServerCtx>>>> = std::sync::OnceLock::new();
    R.get_or_init(Default::default)
}

pub fn ctx_for(socket: &std::path::Path) -> Option<Arc<ServerCtx>> {
    registry().lock().unwrap_or_else(|e| e.into_inner()).get(socket).and_then(|w| w.upgrade())
}

pub async fn serve(socket: PathBuf, ctx: Arc<ServerCtx>) -> Result<tokio::task::JoinHandle<()>> {
    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).with_context(|| format!("bind {}", socket.display()))?;
    registry().lock().unwrap_or_else(|e| e.into_inner()).insert(socket.clone(), Arc::downgrade(&ctx));
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let ctx = ctx.clone();
                    tokio::spawn(async move {
                        let _ = handle_conn(stream, ctx).await;
                    });
                }
                Err(e) => {
                    eprintln!("hk server: accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    }))
}

async fn handle_conn(stream: UnixStream, ctx: Arc<ServerCtx>) -> Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut line = String::new();
    let mut rd = BufReader::new(rd.take(MAX_REQUEST_BYTES));
    let read = tokio::time::timeout(std::time::Duration::from_secs(30), rd.read_line(&mut line)).await;
    let resp = match read {
        Ok(Ok(n)) if n > 0 => match serde_json::from_str::<Value>(line.trim()) {
            Ok(req) => {
                let tool = req.get("tool").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let args = req.get("args").cloned().unwrap_or_else(|| json!({}));
                // Run in its own task so a panic in a handler becomes an error reply.
                let c = ctx.clone();
                let (ok, text) = dispatch_async(c, tool, args).await;
                json!({"ok": ok, "text": text})
            }
            Err(e) => json!({"ok": false, "text": format!("bad request: invalid JSON ({e})")}),
        },
        _ => json!({"ok": false, "text": "bad request: no request line received"}),
    };
    let mut out = resp.to_string();
    out.push('\n');
    wr.write_all(out.as_bytes()).await?;
    wr.shutdown().await.ok();
    Ok(())
}

/// Unknown tool or wrong role.
fn precheck(ctx: &ServerCtx, tool: &str) -> Option<(bool, String)> {
    if !all_defs().iter().any(|d| d["name"] == tool) && !INTERNAL_TOOLS.contains(&tool) {
        return Some((false, format!("unknown tool '{tool}'")));
    }
    if !authorized(&ctx.role, tool) {
        return Some((false, format!("tool '{tool}' is not available to role '{}'", ctx.role)));
    }
    None
}

/// Async entry used by the socket server: `kaggle_read` runs on the runtime, everything else in
/// a blocking task. A panic in either becomes an error reply.
/// The adapter author's Kaggle tools (each runs one harness kernel and waits for it).
async fn adapter_tool(ctx: &ServerCtx, tool: &str, args: &Value) -> (bool, String) {
    let kg = match crate::kjobs::Kaggle::new() {
        Ok(k) => k,
        Err(e) => return (false, format!("Kaggle CLI unavailable: {e:#}")),
    };
    let r = if tool == "adapter_probe" {
        let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");
        crate::adapter::probe(&ctx.ws, &ctx.comp, &kg, code).await.map(|t| (true, t))
    } else {
        crate::adapter::selftest(&ctx.ws, &ctx.comp, &kg).await
    };
    match r {
        Ok(x) => x,
        Err(e) => (false, format!("{e:#}")),
    }
}

pub async fn dispatch_async(ctx: Arc<ServerCtx>, tool: String, args: Value) -> (bool, String) {
    if ASYNC_TOOLS.contains(&tool.as_str()) {
        if let Some(r) = precheck(&ctx, &tool) {
            return r;
        }
        let seq = match pre_call(&ctx, &tool, &args) {
            Ok(seq) => seq,
            Err(r) => return r,
        };
        let c2 = ctx.clone();
        let a2 = args.clone();
        let t2 = tool.clone();
        let joined = tokio::spawn(async move {
            if t2 == "kaggle_read" {
                kaggle_read(&c2, &a2).await
            } else if t2 == "kaggle_analyze" {
                crate::analyze::kaggle_analyze(&c2, &a2).await
            } else if t2 == "adapter_probe" || t2 == "adapter_selftest" {
                adapter_tool(&c2, &t2, &a2).await
            } else {
                research_tool(&c2, &t2, &a2).await
            }
        })
        .await;
        let r = match joined {
            Ok(r) => r,
            Err(e) => (false, format!("internal error: handler panicked ({e})")),
        };
        return post_call(&ctx, &tool, &args, seq, r);
    }
    match tokio::task::spawn_blocking(move || dispatch(&ctx, &tool, &args)).await {
        Ok(r) => r,
        Err(e) => (false, format!("internal error: handler panicked ({e})")),
    }
}

/// Authorize and run one synchronous tool call. Never panics out: errors become ok=false.
/// (`kaggle_read` is async: use `dispatch_async`.)
pub fn dispatch(ctx: &ServerCtx, tool: &str, args: &Value) -> (bool, String) {
    if let Some(r) = precheck(ctx, tool) {
        return r;
    }
    if ASYNC_TOOLS.contains(&tool) {
        return (false, format!("{tool} is only available through the async server"));
    }
    let seq = match pre_call(ctx, tool, args) {
        Ok(seq) => seq,
        Err(r) => return r,
    };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_tool(ctx, tool, args)));
    let r = match r {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => (false, format!("internal error: {e:#}")),
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            (false, format!("internal error: {msg}"))
        }
    };
    post_call(ctx, tool, args, seq, r)
}

// ---------------------------------------------------------------------------------------------
// Per-run call log: budgets, identical-call dedup, output caps (docs/token-efficiency.md P0 §7, P1)
// ---------------------------------------------------------------------------------------------

/// Tools served on the async runtime (network or subprocess).
const ASYNC_TOOLS: &[&str] = &["kaggle_read", "paper_search", "paper_read", "code_search", "analysis_run", "research_record", "kaggle_analyze", "adapter_probe", "adapter_selftest"];

/// Researcher: total tool output per run (chars, ~30k tokens of budget kept small).
pub const RESEARCHER_OUTPUT_CAP: usize = 30_000;

/// Hard cap on any tool output (chars). Longer texts are paginated (kaggle_read) or capped.
pub const MAX_TOOL_OUTPUT: usize = 8000;
/// Page size of long kaggle_read texts.
pub const KREAD_PAGE: usize = 7000;

/// Tool budgets per worker run: (role, category, tools, soft, hard). The soft notice is appended
/// from the median call count observed in the Titanic transcripts (docs/token-efficiency.md), the
/// hard refusal comes at about 3x the median (capped by the design's limits):
/// - strategist kaggle reads: 4 observed, 2 of them failed (median ~3) → soft 3, hard 8;
/// - strategist orientation (state the brief now carries): 5 observed, target 0 → soft 2, hard 6;
/// - experimenter ledger/result_card: 0 observed → soft 1, hard 4;
/// - auditor reads: 0 observed (the brief sufficed) → soft 2, hard 6.
/// Paper reads (WebFetch/WebSearch) are budgeted by the PreToolUse hook: `PAPER_SOFT`/`PAPER_HARD`.
pub const BUDGETS: &[(&str, &str, &[&str], u32, u32)] = &[
    ("strategist", "kaggle reads", &["kaggle_read"], 3, 8),
    ("strategist", "orientation calls", &["goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list", "profile_show"], 2, 6),
    ("experimenter", "ledger/card reads", &["ledger_query", "result_card"], 1, 4),
    ("experimenter", "orientation calls", &["goal_show", "plan_show"], 1, 3),
    ("experimenter", "Kaggle analyses", &["kaggle_analyze"], 4, 6),
    ("auditor", "reads", &["result_card"], 2, 6),
    ("strategist_fresh", "orientation calls", &["goal_show", "profile_show", "tombstones_list"], 1, 3),
    // Research lane (docs/research-lane.md "Budgets per run").
    ("researcher", "paper searches", &["paper_search"], 4, 6),
    ("researcher", "section reads", &["paper_read"], 4, 6),
    ("researcher", "code searches", &["code_search"], 3, 4),
    ("researcher", "kaggle reads", &["kaggle_read"], 4, 6),
    ("researcher", "analysis runs", &["analysis_run"], 2, 3),
    // Calls (a malformed ask is refused and may be fixed); one accepted ask per run (ctx.asks).
    ("strategist", "research asks", &["research_ask"], 2, 6),
];
pub const PAPER_SOFT: u32 = 2;
pub const PAPER_HARD: u32 = 6;

/// Read-only tools whose identical repeats are answered with a pointer to the earlier result.
const DEDUP_TOOLS: &[&str] = &["goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list", "profile_show", "kaggle_read", "paper_search", "paper_read", "code_search"];

#[derive(Default, Debug)]
pub struct CallLog {
    pub seq: u32,
    pub counts: std::collections::HashMap<&'static str, u32>,
    /// Chars of tool output returned this run (researcher cap).
    pub out_chars: usize,
    /// (tool, canonical args, result sha, call number)
    seen: Vec<(String, String, String, u32)>,
}

fn budget_for(role: &str, tool: &str) -> Option<(&'static str, u32, u32)> {
    BUDGETS.iter().find(|(r, _, tools, _, _)| *r == role && tools.contains(&tool)).map(|(_, c, _, s, h)| (*c, *s, *h))
}

/// Budgets left in this run, by category (for checkpoints).
#[allow(dead_code)] // integration: checkpoint OutcomeInfo.budgets_left
pub fn budgets_left(ctx: &ServerCtx) -> Vec<(String, i64)> {
    let log = ctx.calls.lock().unwrap_or_else(|e| e.into_inner());
    BUDGETS
        .iter()
        .filter(|(r, ..)| *r == ctx.role)
        .map(|(_, c, _, _, h)| (c.to_string(), *h as i64 - *log.counts.get(c).unwrap_or(&0) as i64))
        .collect()
}

fn canon(args: &Value) -> String {
    // serde_json maps are ordered (BTreeMap) without preserve_order: the string is canonical.
    serde_json::to_string(args).unwrap_or_default()
}

/// Before a listed tool runs: number the call, enforce the hard budget, answer identical
/// kaggle_read repeats from the log. Err = the reply to send instead of running the tool.
fn pre_call(ctx: &ServerCtx, tool: &str, args: &Value) -> std::result::Result<u32, (bool, String)> {
    if INTERNAL_TOOLS.contains(&tool) {
        return Ok(0);
    }
    let mut log = ctx.calls.lock().unwrap_or_else(|e| e.into_inner());
    log.seq += 1;
    let seq = log.seq;
    // Waiting on an analysis already started (handle) is not a new analysis.
    let counted = !(tool == "kaggle_analyze" && args.get("handle").is_some());
    if let Some((cat, _soft, hard)) = budget_for(&ctx.role, tool).filter(|_| counted) {
        let n = log.counts.entry(cat).or_insert(0);
        *n += 1;
        if *n > hard {
            return Err((false, format!("budget exhausted: {hard} {cat} per run is the limit for the {} role. Decide with what you have (your brief carries the current state).", ctx.role)));
        }
    }
    if ctx.role == "researcher" && log.out_chars >= RESEARCHER_OUTPUT_CAP && !matches!(tool, "research_record" | "idea_propose" | "read_note") {
        return Err((false, format!("tool-output budget exhausted ({RESEARCHER_OUTPUT_CAP} chars this run): record what you found with research_record / idea_propose and stop")));
    }
    if matches!(tool, "kaggle_read" | "paper_search" | "paper_read" | "code_search") {
        let a = canon(args);
        if let Some((_, _, _, n)) = log.seen.iter().find(|(t, ca, _, _)| t == tool && *ca == a) {
            return Err((true, format!("(same as call #{n} above: {tool} {}; the result is unchanged)", crate::cards::cut_head(&a, 160))));
        }
    }
    Ok(seq)
}

/// After a listed tool ran: identical-result dedup, soft budget notice, output cap.
fn post_call(ctx: &ServerCtx, tool: &str, args: &Value, seq: u32, r: (bool, String)) -> (bool, String) {
    if INTERNAL_TOOLS.contains(&tool) {
        return r;
    }
    let (ok, mut text) = r;
    let mut log = ctx.calls.lock().unwrap_or_else(|e| e.into_inner());
    if ok && DEDUP_TOOLS.contains(&tool) {
        let a = canon(args);
        let h = store::sha256_hex(text.as_bytes());
        if let Some((_, _, _, n)) = log.seen.iter().find(|(t, ca, rh, _)| t == tool && *ca == a && *rh == h) {
            text = format!("(same as call #{n} above: {tool} {}; nothing changed since)", crate::cards::cut_head(&a, 160));
        } else {
            log.seen.push((tool.to_string(), a, h, seq));
        }
    }
    if text.chars().count() > MAX_TOOL_OUTPUT {
        text = format!("{} …[output capped at {MAX_TOOL_OUTPUT} chars; narrow the request (limit, offset, status, part)]", text.chars().take(MAX_TOOL_OUTPUT - 100).collect::<String>());
    }
    log.out_chars += text.chars().count();
    // An analysis that never started (no free Kaggle session) used no budget.
    if tool == "kaggle_analyze" && text.starts_with("not started:") {
        if let Some((cat, _, _)) = budget_for(&ctx.role, tool) {
            if let Some(n) = log.counts.get_mut(cat) {
                *n = n.saturating_sub(1);
            }
        }
    }
    if let Some((cat, soft, hard)) = budget_for(&ctx.role, tool) {
        let n = *log.counts.get(cat).unwrap_or(&0);
        if n >= soft {
            let hint = if tool == "kaggle_analyze" { "make each analysis measure several things" } else { "the brief and earlier reads usually suffice" };
            text.push_str(&format!("\n[budget: {n} of {hard} {cat} used this run; {hint}]"));
        }
    }
    (ok, text)
}

/// Page `part` (1-based) of a long text, cut at line boundaries.
pub fn paginate(text: &str, part: u32, page: usize) -> String {
    let n = text.chars().count();
    if n <= page && part <= 1 {
        return text.to_string();
    }
    let mut pages: Vec<String> = vec![];
    let mut cur = String::new();
    for line in text.split_inclusive('\n') {
        if cur.chars().count() + line.chars().count() > page && !cur.is_empty() {
            pages.push(std::mem::take(&mut cur));
        }
        if line.chars().count() > page {
            let chars: Vec<char> = line.chars().collect();
            for ch in chars.chunks(page) {
                pages.push(ch.iter().collect());
            }
        } else {
            cur.push_str(line);
        }
    }
    if !cur.is_empty() {
        pages.push(cur);
    }
    let total = pages.len() as u32;
    let i = part.clamp(1, total.max(1));
    let body = pages.get((i - 1) as usize).cloned().unwrap_or_default();
    if total <= 1 {
        return body;
    }
    let more = if i < total { format!("; call again with part={} for the next", i + 1) } else { String::new() };
    format!("[part {i} of {total}{more}]\n{}", body.trim_end())
}

fn run_tool(ctx: &ServerCtx, tool: &str, args: &Value) -> Result<(bool, String)> {
    match tool {
        "goal_show" | "goal_block" => Ok((true, context::goal_block(&ctx.ws, &ctx.comp)?)),
        "goal_line" => Ok((true, context::goal_line(&ctx.ws, &ctx.comp)?)),
        "plan_show" => Ok((true, context::plan_text(&ctx.ws)?)),
        "ledger_query" => ledger_query(ctx, args),
        "result_card" => result_card(ctx, args),
        "experiment_submit" => experiment_submit(ctx, args),
        "ideas_list" => ideas_list(ctx, args),
        "tombstones_list" => tombstones_list(ctx, args),
        "profile_show" => profile_show(ctx),
        "idea_propose" => idea_propose(ctx, args),
        "data_propose" => crate::xdata::propose(&ctx.ws, &ctx.role, args),
        "plan_diff_propose" => plan_diff_propose(ctx, args),
        "verdict_submit" => verdict_submit(ctx, args),
        "cv_change_propose" => cv_change_propose(ctx, args),
        "read_note" => read_note(ctx, args),
        "adapter_write" => {
            let src = args.get("source").and_then(|v| v.as_str()).unwrap_or("");
            Ok(match crate::adapter::write(&ctx.ws, &ctx.comp, src)? {
                Ok(m) => (true, m),
                Err(m) => (false, m),
            })
        }
        "prior_record" => Ok(match crate::prior_work::record(&ctx.ws, args)? {
            Ok(m) => (true, m),
            Err(m) => (false, m),
        }),
        "discussion_record" => {
            let batch = ctx.digest_batch.lock().unwrap_or_else(|e| e.into_inner()).clone();
            match crate::discussions::record(&ctx.ws, &batch, args)? {
                Ok(m) => {
                    *ctx.digest_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.clone());
                    Ok((true, m))
                }
                Err(m) => Ok((false, m)),
            }
        }
        "research_ask" => research_ask(ctx, args),
        "hook_pretool" => Ok((true, hook_pretool(ctx, args).to_string())),
        "hook_posttool" => hook_posttool(ctx, args),
        "hook_reset" => {
            // After a compaction or a clear, earlier reads and results may be gone from the
            // context: forget only those (and the pointers to them).
            // Loop counters, error signatures and the web budget stay: the socket is reachable
            // from a worker's Bash, so a reset must never wipe a guard (security audit, 0.1.26).
            let sid = args.get("session_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if let Some(s) = ctx.hooks.lock().unwrap_or_else(|e| e.into_inner()).sessions.get_mut(&sid) {
                s.reads.clear();
            }
            // Earlier results may be gone too: repeats get the content again, not a pointer.
            ctx.calls.lock().unwrap_or_else(|e| e.into_inner()).seen.clear();
            Ok((true, "reads forgotten".into()))
        }
        _ => bail!("unhandled tool {tool}"),
    }
}

fn trunc(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut t: String = flat.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

fn int_arg(args: &Value, key: &str, default: i64) -> Result<i64> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_i64().ok_or_else(|| anyhow!("'{key}' must be an integer")),
    }
}

fn ledger_query(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let limit = int_arg(args, "limit", 10)?;
    let offset = int_arg(args, "offset", 0)?;
    if limit < 1 || offset < 0 {
        return Ok((false, "limit must be >= 1 and offset >= 0".into()));
    }
    let limit = limit.min(50) as usize;
    let offset = offset as usize;
    let status = args.get("status").and_then(|v| v.as_str()).filter(|s| !s.is_empty());

    let mut rows: Vec<LedgerRow> = store::read_jsonl(&ctx.ws.ledger())?;
    if let Some(st) = status {
        rows.retain(|r| {
            serde_json::to_value(r.status).ok().and_then(|v| v.as_str().map(|s| s == st)).unwrap_or(false)
        });
    }
    rows.reverse();
    let total = rows.len();
    if total == 0 {
        return Ok((true, "ledger: no experiments".to_string() + if status.is_some() { " with that status" } else { "" }));
    }
    if offset >= total {
        return Ok((true, format!("ledger: offset {offset} is past the end ({total} rows)")));
    }
    let page: Vec<&LedgerRow> = rows.iter().skip(offset).take(limit).collect();
    let mut out = format!("ledger: showing {}-{} of {}, newest first\n", offset + 1, offset + page.len(), total);
    for r in page {
        let st = serde_json::to_value(r.status).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let ho = r.holdout.map_or("-".to_string(), |h| format!("{h:.4}"));
        let mut flags = vec![];
        if r.champion {
            flags.push("champion");
        }
        if r.banked {
            flags.push("banked");
        }
        let flags = if flags.is_empty() { "-".to_string() } else { flags.join(",") };
        out.push_str(&format!(
            "{} | {} | holdout {} | {} | idea: {} | notes: {}\n",
            r.exp,
            st,
            ho,
            flags,
            trunc(&r.idea, 80),
            trunc(&r.notes, 120)
        ));
    }
    Ok((true, out.trim_end().to_string()))
}

fn valid_exp_id(s: &str) -> bool {
    s.len() == 5 && s.starts_with('e') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

fn result_card(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let exp = args.get("exp").and_then(|v| v.as_str()).unwrap_or("");
    if !valid_exp_id(exp) {
        return Ok((false, "invalid exp id: expected the form e0007".into()));
    }
    let path = ctx.ws.cards_dir().join(format!("{exp}.json"));
    if !path.exists() {
        return Ok((false, format!("no result card for {exp} (not finished or unknown)")));
    }
    let v: Value = store::load_json(&path)?;
    // Compact card: header first (scores, acceptance, flags), field-level truncation, clean log.
    Ok((true, crate::cards::render(&v, MAX_CARD_BYTES)))
}

fn experiment_submit(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let notes = match args.get("notes").and_then(|v| v.as_str()) {
        Some(n) => n,
        None => return Ok((false, "missing required argument 'notes' (string)".into())),
    };
    let notes: String = notes.chars().take(MAX_NOTES_CHARS).collect();
    if !valid_exp_id(&ctx.exp) {
        return Ok((false, "no experiment is active for this worker".into()));
    }
    // Shared tools first (whatever the outcome): kept for later workers.
    let mut shared_msg = String::new();
    if let Some(items) = args.get("share").and_then(|v| v.as_array()) {
        for it in items.iter().take(crate::toolib::MAX_SHARE) {
            let path = it.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let about = it.get("about").and_then(|v| v.as_str()).unwrap_or("");
            match crate::toolib::share(&ctx.ws, &ctx.exp, path, about) {
                Ok(n) => shared_msg.push_str(&format!(" Shared as lib.{n}.")),
                Err(e) => shared_msg.push_str(&format!(" Not shared: {}.", trunc(&format!("{e:#}"), 200))),
            }
        }
    }
    // Exact-objective workers: a structured outcome with measured evidence (enforced here, not
    // by the prompt). A refutation or a block skips the build entirely.
    if crate::objective::is_objective(&ctx.comp) {
        let outcome = args.get("outcome").and_then(|v| v.as_str()).unwrap_or("candidate");
        if !["candidate", "refuted", "blocked"].contains(&outcome) {
            return Ok((false, "outcome must be candidate, refuted or blocked".into()));
        }
        let evidence = args.get("evidence").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let claim = args.get("claim").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if evidence.chars().count() < 30 {
            return Ok((false, "rejected: `evidence` must give the Step-1 number you measured and how (at least 30 characters). A build that only copies the champion is not a candidate: measure, then submit candidate, refuted or blocked.".into()));
        }
        if outcome == "refuted" && claim.chars().count() < 15 {
            return Ok((false, "rejected: a refutation needs `claim`: the claim your evidence falsifies, in one sentence.".into()));
        }
        if outcome == "refuted" && !evidence.chars().any(|c| c.is_ascii_digit()) {
            return Ok((false, "rejected: a refutation needs a measured number in `evidence` (an opinion is not a refutation).".into()));
        }
        // A refutation must rest on something run in this session: a Kaggle analysis or a local
        // Python check (an argument from the brief's numbers is not a measurement).
        let ran_python = ctx.hooks.lock().unwrap_or_else(|e| e.into_inner()).sessions.values().any(|h| h.bash.keys().any(|c| c.contains("python") || c.contains("HK_PY")));
        let analysed = ctx.calls.lock().unwrap_or_else(|e| e.into_inner()).counts.get("Kaggle analyses").copied().unwrap_or(0) > 0;
        if outcome == "refuted" && !ran_python && !analysed {
            return Ok((false, "rejected: nothing was measured in this session. Run the check (locally with $HK_PY if light, else kaggle_analyze), then refute with the number it gave.".into()));
        }
        // "Blocked" only after trying to measure on Kaggle: lacking local compute or the
        // champion's bytes is what kaggle_analyze is for.
        let analyses = ctx.calls.lock().unwrap_or_else(|e| e.into_inner()).counts.get("Kaggle analyses").copied().unwrap_or(0);
        if outcome == "blocked" && analyses == 0 {
            return Ok((false, "rejected: run the measurement with kaggle_analyze first (it has the champion attached and 4 cores, ~30 GB); report blocked only if that cannot do it.".into()));
        }
        if outcome != "candidate" {
            *ctx.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(json!({"outcome": outcome, "evidence": trunc(&evidence, 1500), "claim": trunc(&claim, 300)}));
            *ctx.submitted.lock().unwrap_or_else(|e| e.into_inner()) = Some(notes);
            return Ok((true, format!("accepted as {outcome}: recorded; no build is run. Wait for the harness's next message.{shared_msg}")));
        }
        *ctx.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(json!({"outcome": "candidate", "evidence": trunc(&evidence, 1500)}));
    }
    // Other competitions: a refutation or a block runs nothing (a copy of the champion submitted
    // as a candidate would only burn a smoke and a full run to measure nothing).
    if !crate::objective::is_objective(&ctx.comp) {
        let outcome = args.get("outcome").and_then(|v| v.as_str()).unwrap_or("candidate");
        if !["candidate", "refuted", "blocked"].contains(&outcome) {
            return Ok((false, "outcome must be candidate, refuted or blocked".into()));
        }
        if outcome != "candidate" {
            let evidence = args.get("evidence").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let claim = args.get("claim").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if outcome == "refuted" && (claim.chars().count() < 15 || !evidence.chars().any(|c| c.is_ascii_digit())) {
                return Ok((false, "rejected: a refutation needs `claim` (one sentence) and the number you measured in `evidence`.".into()));
            }
            if outcome == "blocked" && evidence.chars().count() < 20 {
                return Ok((false, "rejected: say in `evidence` what you lack. An allowed public input is not a block: list it in `inputs` and submit a candidate.".into()));
            }
            *ctx.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(json!({"outcome": outcome, "evidence": trunc(&evidence, 1500), "claim": trunc(&claim, 300)}));
            *ctx.submitted.lock().unwrap_or_else(|e| e.into_inner()) = Some(notes);
            return Ok((true, format!("accepted as {outcome}: recorded; nothing is run. You can stop now.{shared_msg}")));
        }
    }
    if let Err(e) = crate::paths::worker_file(&ctx.ws, &ctx.exp, &ctx.ws.exp_dir(&ctx.exp).join("solution.py")) {
        if !crate::objective::is_objective(&ctx.comp) || args.get("outcome").and_then(|v| v.as_str()).unwrap_or("candidate") == "candidate" {
            return Ok((false, format!("rejected: {}", trunc(&format!("{e:#}"), 300))));
        }
    }
    // Near-duplicates (research item 7): a solution almost identical to an earlier one on the
    // same task is refused once, naming it and how it ended; resubmitting the same code confirms
    // (a one-parameter change can be the whole idea on a deterministic objective).
    if crate::objective::is_objective(&ctx.comp) || crate::prior_work::enabled(&ctx.ws) {
        if let Some(msg) = near_duplicate(ctx) {
            return Ok((false, msg));
        }
    }
    // Declared public inputs: any source the user allowed joins this experiment's mounted inputs
    // (before the lint, so their paths are accepted); anything else is refused with the list.
    let mut inputs_msg = String::new();
    if let Some(arr) = args.get("inputs").and_then(|v| v.as_array()) {
        let refs: Vec<String> = arr.iter().filter_map(|v| v.as_str()).map(String::from).collect();
        if !refs.is_empty() {
            let mut meta = crate::step::load_meta(&ctx.ws, &ctx.exp)?;
            match crate::nbinputs::declare(&ctx.comp, &mut meta, &refs) {
                Ok(added) => {
                    if !added.is_empty() {
                        crate::step::save_meta_pub(&ctx.ws, &meta)?;
                        crate::ops::event(&ctx.ws, "inputs_declared", json!({"exp": ctx.exp, "inputs": added}))?;
                        inputs_msg = format!(" Attached: {}.", added.join(", "));
                    }
                }
                Err(e) => return Ok((false, format!("rejected: {}", trunc(&e, 1500)))),
            }
        }
    }
    let report = lint::lint_solution(&ctx.ws.exp_dir(&ctx.exp).join("solution.py"));
    if !report.ok {
        let mut out = String::from("rejected: fix these problems and call experiment_submit again:");
        for p in &report.problems {
            out.push_str("\n- ");
            out.push_str(&trunc(p, 300));
        }
        return Ok((false, out));
    }
    *ctx.submitted.lock().unwrap_or_else(|e| e.into_inner()) = Some(notes);
    Ok((true, format!("accepted: the harness will run a smoke kernel, then the full run. You can stop now.{inputs_msg}{shared_msg}")))
}

// ---------------------------------------------------------------------------------------------
// S2 tools
// ---------------------------------------------------------------------------------------------

fn enum_str<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

fn ideas_list(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let status = args.get("status").and_then(|v| v.as_str()).unwrap_or("queued");
    if !["queued", "running", "done", "rejected", "all"].contains(&status) {
        return Ok((false, "'status' must be one of queued, running, done, rejected, all".into()));
    }
    let limit = int_arg(args, "limit", 20)?;
    if limit < 1 {
        return Ok((false, "limit must be >= 1".into()));
    }
    let limit = limit.min(50) as usize;
    let mut ideas = crate::ideas::list(&ctx.ws)?;
    if status != "all" {
        ideas.retain(|i| enum_str(&i.status) == status);
    }
    let total = ideas.len();
    if total == 0 {
        return Ok((true, format!("ideas: none with status {status}")));
    }
    if status == "queued" {
        ideas.sort_by(|a, b| a.draft.priority.unwrap_or(3).cmp(&b.draft.priority.unwrap_or(3)).then(a.ts.cmp(&b.ts)));
    } else {
        ideas.reverse();
    }
    let mut out = format!("ideas ({status}): showing {} of {total}\n", total.min(limit));
    for i in ideas.iter().take(limit) {
        let mut extra = String::new();
        if let Some(e) = &i.exp {
            extra.push_str(&format!(" | exp {e}"));
        }
        if let Some(r) = i.reason.as_deref().filter(|r| !r.is_empty()) {
            extra.push_str(&format!(" | reason: {}", trunc(r, 80)));
        }
        out.push_str(&format!(
            "{} | {} | p{} | {} | {} | {}{}\n",
            i.id,
            enum_str(&i.source),
            i.draft.priority.unwrap_or(3),
            enum_str(&i.status),
            i.draft.family.as_deref().unwrap_or("-"),
            trunc(&i.draft.text, 100),
            extra
        ));
    }
    Ok((true, out.trim_end().to_string()))
}

fn tombstones_list(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let limit = int_arg(args, "limit", 20)?;
    if limit < 1 {
        return Ok((false, "limit must be >= 1".into()));
    }
    let limit = limit.min(50) as usize;
    let mut ts = crate::ideas::tombstones(&ctx.ws)?;
    if ts.is_empty() {
        return Ok((true, "tombstones: none".into()));
    }
    ts.reverse();
    let mut out = format!("tombstones: showing {} of {}, newest first\n", ts.len().min(limit), ts.len());
    for t in ts.iter().take(limit) {
        out.push_str(&format!(
            "{} | claim: {} | reason: {} | evidence: {}\n",
            t.id,
            trunc(&t.claim, 100),
            trunc(&t.reason, 160),
            if t.evidence.is_empty() { "-".to_string() } else { t.evidence.iter().map(|e| trunc(e, 40)).collect::<Vec<_>>().join(", ") }
        ));
    }
    Ok((true, out.trim_end().to_string()))
}

const MAX_PROFILE_BYTES: usize = 4096;

fn profile_show(ctx: &ServerCtx) -> Result<(bool, String)> {
    let path = ctx.ws.split_dir().join("profile.json");
    if !path.exists() {
        return Ok((false, "no data profile yet (it is written when the split is made)".into()));
    }
    let v: Value = store::load_json(&path)?;
    let mut s = serde_json::to_string(&v)?;
    if s.len() > MAX_PROFILE_BYTES {
        let mut cut = MAX_PROFILE_BYTES;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str(" …[truncated]");
    }
    Ok((true, s))
}

fn parse_drafts(args: &Value, key: &str, min: usize, max: usize) -> std::result::Result<Vec<crate::model::IdeaDraft>, String> {
    let arr = match args.get(key) {
        None | Some(Value::Null) if min == 0 => return Ok(vec![]),
        Some(Value::Array(a)) => a,
        _ => return Err(format!("'{key}' must be an array of idea objects")),
    };
    if arr.len() < min || arr.len() > max {
        return Err(format!("'{key}' must have {min}..={max} items, got {}", arr.len()));
    }
    let mut out = vec![];
    for (i, v) in arr.iter().enumerate() {
        let d: crate::model::IdeaDraft = serde_json::from_value(v.clone()).map_err(|e| format!("{key}[{i}]: {e}"))?;
        out.push(d);
    }
    Ok(out)
}

fn check_draft(ws: &Ws, d: &crate::model::IdeaDraft) -> std::result::Result<(), String> {
    if d.text.trim().is_empty() {
        return Err("'text' is empty".into());
    }
    if d.text.chars().count() > 1000 || d.mechanism.chars().count() > 2000 || d.test.chars().count() > 2000 {
        return Err("text/mechanism/test too long (1000/2000/2000 chars)".into());
    }
    if let Some(p) = d.priority {
        if !(1..=5).contains(&p) {
            return Err("'priority' must be 1..=5".into());
        }
    }
    if let Some(parent) = d.parent.as_deref().filter(|p| !p.is_empty()) {
        if !valid_exp_id(parent) {
            return Err(format!("'parent' must look like e0007, got '{}'", trunc(parent, 40)));
        }
        if !ws.exp_dir(parent).join("solution.py").exists() {
            return Err(format!("parent {parent} has no solution.py"));
        }
    }
    Ok(())
}

fn idea_propose(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let mut drafts = match parse_drafts(args, "ideas", 1, 8) {
        Ok(d) => d,
        Err(e) => return Ok((false, e)),
    };
    let source = match ctx.role.as_str() {
        "auditor" => crate::model::IdeaSource::Auditor,
        "researcher" => crate::model::IdeaSource::Research,
        _ => crate::model::IdeaSource::Strategist,
    };
    if source == crate::model::IdeaSource::Research {
        let q = ctx.question.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let raw = args.get("ideas").and_then(|a| a.as_array()).cloned().unwrap_or_default();
        if drafts.len() > 6 {
            return Ok((false, "'ideas' must have 1..=6 items for the researcher".into()));
        }
        for (d, v) in drafts.iter_mut().zip(raw.iter()) {
            let mut m = crate::research::gate::parse_meta(v);
            m.question = q.clone();
            d.research = Some(m);
            // Free text shown to other roles: no URLs (ids only).
            d.text = crate::research::guards::model_text(&d.text, 1000);
            d.mechanism = crate::research::guards::model_text(&d.mechanism, 2000);
        }
    }
    let mut lines = vec![];
    let mut accepted = 0;
    for (n, mut d) in drafts.into_iter().enumerate() {
        if d.parent.as_deref() == Some("") {
            d.parent = None;
        }
        if let Err(e) = check_draft(&ctx.ws, &d) {
            lines.push(format!("idea {}: refused: {e}", n + 1));
            continue;
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::ideas::add(&ctx.ws, d, source)));
        match r {
            Ok(Ok(Ok(idea))) => {
                accepted += 1;
                ctx.proposed.lock().unwrap_or_else(|e| e.into_inner()).push(idea.id.clone());
                lines.push(format!("idea {}: accepted {}", n + 1, idea.id));
            }
            Ok(Ok(Err(rej))) => {
                let ev = if rej.evidence.is_empty() { "-".to_string() } else { rej.evidence.iter().map(|e| trunc(e, 120)).collect::<Vec<_>>().join("; ") };
                lines.push(format!("idea {}: refused: {} (evidence: {ev})", n + 1, trunc(&rej.reason, 300)));
            }
            Ok(Err(e)) => lines.push(format!("idea {}: error: {}", n + 1, trunc(&format!("{e:#}"), 200))),
            Err(_) => lines.push(format!("idea {}: error: idea queue unavailable", n + 1)),
        }
    }
    Ok((accepted > 0, lines.join("\n")))
}

fn req_str<'a>(args: &'a Value, key: &str) -> std::result::Result<&'a str, String> {
    match args.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim()),
        Some(Value::String(_)) => Err(format!("'{key}' must not be empty")),
        _ => Err(format!("missing required argument '{key}' (string)")),
    }
}

fn plan_diff_propose(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    fn inner(args: &Value) -> std::result::Result<crate::model::PlanDiff, String> {
        let bet = req_str(args, "bet")?;
        if bet.chars().count() < 20 {
            return Err("'bet' must be at least 20 characters: say what you will try and why".into());
        }
        let family = req_str(args, "champion_family")?;
        let kill = req_str(args, "kill_criterion")?;
        if !kill.bytes().any(|b| b.is_ascii_digit()) {
            return Err("'kill_criterion' must contain a number or a date (e.g. 'no gain >= 0.003 after 3 experiments')".into());
        }
        let rationale = req_str(args, "rationale")?;
        let gain = req_str(args, "expected_gain")?;
        let review_at = match args.get("review_at") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) if s.bytes().any(|b| b.is_ascii_digit()) => Some(s.trim().to_string()),
            _ => return Err("'review_at' must be a date such as 2026-12-01".into()),
        };
        let evidence: Vec<String> = match args.get("evidence") {
            Some(Value::Array(a)) => {
                let mut v = vec![];
                for e in a {
                    match e.as_str() {
                        Some(s) if !s.trim().is_empty() => v.push(s.trim().to_string()),
                        _ => return Err("'evidence' must be an array of non-empty strings".into()),
                    }
                }
                v
            }
            _ => return Err("missing required argument 'evidence' (array of strings)".into()),
        };
        if evidence.is_empty() {
            return Err("'evidence' needs at least one item (experiment ids, result facts, sources)".into());
        }
        let cap = |s: &str| s.chars().take(2000).collect::<String>();
        Ok(crate::model::PlanDiff {
            proposed: crate::model::Plan {
                bet: cap(bet),
                champion_family: cap(family),
                kill_criterion: cap(kill),
                review_at,
            },
            rationale: cap(rationale),
            expected_gain: cap(gain),
            evidence: evidence.iter().take(20).map(|e| cap(e)).collect(),
        })
    }
    match inner(args) {
        Ok(d) => {
            *ctx.plan_diff.lock().unwrap_or_else(|e| e.into_inner()) = Some(d);
            Ok((true, "recorded; the harness opens a plan_diff gate with a 6 h veto window".into()))
        }
        Err(e) => Ok((false, e)),
    }
}

fn cv_change_propose(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let by = if ctx.role == "auditor" { "auditor" } else { "strategist" };
    let why = args.get("why").and_then(|w| w.as_str()).unwrap_or("").trim();
    if why.chars().count() < 30 {
        return Ok((false, "give the evidence for the change in `why` (at least 30 characters)".into()));
    }
    let spec: crate::cv::CvSpec = match args.get("spec").cloned().map(serde_json::from_value) {
        Some(Ok(s)) => s,
        Some(Err(e)) => return Ok((false, format!("bad spec: {e}"))),
        None => return Ok((false, "missing spec".into())),
    };
    match crate::cv::propose_change(&ctx.ws, spec, why, by) {
        Ok(gate) => Ok((true, format!("recorded as gate {gate}; the user decides (CV changes never auto-apply)"))),
        Err(e) => Ok((false, format!("refused: {e:#}"))),
    }
}

fn verdict_submit(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    if !valid_exp_id(&ctx.exp) {
        return Ok((false, "no experiment is being audited by this worker".into()));
    }
    fn inner(exp: &str, args: &Value) -> std::result::Result<crate::model::Verdict, String> {
        let verdict: crate::model::VerdictKind = match args.get("verdict") {
            Some(v) => serde_json::from_value(v.clone()).map_err(|_| "'verdict' must be one of pass, flag, fail".to_string())?,
            None => return Err("missing required argument 'verdict' (pass|flag|fail)".into()),
        };
        let leakage: crate::model::Leakage = match args.get("leakage") {
            Some(v) => serde_json::from_value(v.clone()).map_err(|_| "'leakage' must be one of none, suspected, confirmed".to_string())?,
            None => return Err("missing required argument 'leakage' (none|suspected|confirmed)".into()),
        };
        let claims_ok = match args.get("claims_ok") {
            Some(Value::Bool(b)) => *b,
            _ => return Err("missing required argument 'claims_ok' (boolean)".into()),
        };
        let notes = match args.get("notes") {
            Some(Value::String(s)) => s.chars().take(MAX_NOTES_CHARS).collect::<String>(),
            _ => return Err("missing required argument 'notes' (string)".into()),
        };
        let tombstone = match args.get("tombstone") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let claim = req_str(v, "claim").map_err(|e| format!("tombstone: {e}"))?;
                let reason = req_str(v, "reason").map_err(|e| format!("tombstone: {e}"))?;
                Some(crate::model::TombstoneDraft { claim: claim.into(), reason: reason.into() })
            }
        };
        let ideas = parse_drafts(args, "ideas", 0, 5)?;
        let directions = match args.get("directions") {
            None | Some(Value::Null) => vec![],
            Some(v) => serde_json::from_value::<Vec<crate::model::DirectionCheck>>(v.clone()).map_err(|e| format!("directions: each entry needs id and status (honoured|violated|n/a): {e}"))?,
        };
        if directions.len() > 12 {
            return Err("directions: at most 12 entries".into());
        }
        Ok(crate::model::Verdict { exp: exp.into(), verdict, leakage, claims_ok, notes, tombstone, ideas, directions })
    }
    // Facts are validated before anything is recorded, then each goes through facts::propose.
    let drafts = match crate::facts::parse_drafts(args.get("facts"), crate::facts::MAX_FACTS_PER_VERDICT) {
        Ok(d) => d,
        Err(e) => return Ok((false, e)),
    };
    match inner(&ctx.exp, args) {
        Ok(v) => {
            // Per-direction drift check (P1): a violation opens a gate and pings the user.
            let dir_lines = if v.directions.is_empty() { vec![] } else { crate::directions::record_checks(&ctx.ws, &ctx.exp, &v.directions)? };
            *ctx.verdict.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
            if drafts.is_empty() && dir_lines.is_empty() {
                return Ok((true, "recorded".into()));
            }
            let mut lines = vec!["recorded".to_string()];
            lines.extend(dir_lines.into_iter().map(|l| format!("direction {l}")));
            for (i, d) in drafts.into_iter().enumerate() {
                match crate::facts::propose(&ctx.ws, d, "auditor") {
                    Ok(crate::facts::Proposal::Accepted(f)) => {
                        ctx.facts_accepted.lock().unwrap_or_else(|e| e.into_inner()).push(f.id.clone());
                        lines.push(format!(
                            "fact {}: accepted {}{} (verified: {})",
                            i + 1,
                            f.id,
                            f.supersedes.as_deref().map(|o| format!(", supersedes {o}")).unwrap_or_default(),
                            trunc(&f.verified, 160)
                        ));
                    }
                    Ok(crate::facts::Proposal::Rejected(r)) => lines.push(format!("fact {}: rejected: {}", i + 1, trunc(&r, 300))),
                    Err(e) => lines.push(format!("fact {}: error: {}", i + 1, trunc(&format!("{e:#}"), 200))),
                }
            }
            Ok((true, lines.join("\n")))
        }
        Err(e) => Ok((false, e)),
    }
}

/// Word-shingle Jaccard similarity of two sources (normalised: comments and whitespace out). Pure.
pub fn source_similarity(a: &str, b: &str) -> Option<f64> {
    let sa: std::collections::HashSet<u64> = crate::provenance::shingles(&crate::provenance::normalize_str(a, false).ok()?).into_keys().collect();
    let sb: std::collections::HashSet<u64> = crate::provenance::shingles(&crate::provenance::normalize_str(b, false).ok()?).into_keys().collect();
    if sa.is_empty() || sb.is_empty() {
        return None;
    }
    Some(sa.intersection(&sb).count() as f64 / sa.union(&sb).count() as f64)
}

/// The once-per-code refusal of a near-duplicate submission (None: go ahead).
fn near_duplicate(ctx: &ServerCtx) -> Option<String> {
    const SIM: f64 = 0.97;
    let src = crate::paths::read_worker_file(&ctx.ws, &ctx.exp, &ctx.ws.exp_dir(&ctx.exp).join("solution.py"), 4_000_000).ok()?;
    let sha = crate::store::sha256_hex(src.as_bytes());
    if ctx.near_dup_warned.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(sha.as_str()) {
        return None;
    }
    // Own earlier runs on the same task (exact-objective competitions).
    let task = crate::step::load_meta(&ctx.ws, &ctx.exp).ok().and_then(|m| m.obj).map(|o| o.task);
    let rows: Vec<crate::model::LedgerRow> = if task.is_some() { crate::store::read_jsonl(&ctx.ws.ledger()).unwrap_or_default() } else { vec![] };
    let task = task.unwrap_or_default();
    let mut best: Option<(f64, &crate::model::LedgerRow)> = None;
    for r in rows.iter().rev().filter(|r| r.exp != ctx.exp).take(40) {
        let same_task = crate::step::load_meta(&ctx.ws, &r.exp).ok().and_then(|m| m.obj).map(|o| o.task == task).unwrap_or(false);
        if !same_task {
            continue;
        }
        let Ok(other) = std::fs::read_to_string(ctx.ws.exp_dir(&r.exp).join("solution.py")) else { continue };
        if let Some(s) = source_similarity(&src, &other) {
            if s >= SIM && best.map(|(b, _)| s > b).unwrap_or(true) {
                best = Some((s, r));
            }
        }
    }
    let Some((s, r)) = best else {
        // An old pipeline file of the imported prior work (prior_work.rs): reuse pieces, but a
        // near-copy of the old pipeline is refused once (resubmit to confirm).
        let (file, sim) = crate::prior_work::closest_copy(&ctx.ws, &src)?;
        *ctx.near_dup_warned.lock().unwrap_or_else(|e| e.into_inner()) = Some(sha);
        return Some(format!(
            "rejected once: solution.py is {:.0}% the same as the earlier work's {file}. Resuming the old pipeline tends to land in its old local optimum: change the approach, or submit the same code again to confirm this is deliberate.",
            sim * 100.0
        ));
    };
    *ctx.near_dup_warned.lock().unwrap_or_else(|e| e.into_inner()) = Some(sha);
    Some(format!(
        "rejected once: solution.py is {:.0}% the same as {} ({}: {}). If the small difference is the point, submit the same code again to confirm; otherwise change what matters, or submit refuted/blocked.",
        s * 100.0,
        r.exp,
        format!("{:?}", r.status).to_lowercase(),
        trunc(r.failure.as_deref().unwrap_or(if r.champion { "promoted" } else { "no gain" }), 160)
    ))
}

fn read_note(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let r = match req_str(args, "ref") {
        Ok(r) => r,
        Err(e) => return Ok((false, e)),
    };
    let verdict = args.get("verdict").and_then(|v| v.as_str()).unwrap_or("");
    let note = args.get("note").and_then(|v| v.as_str()).unwrap_or("");
    Ok(match crate::reads::add_note(&ctx.ws, r, verdict, note, chrono::Utc::now())? {
        Ok(m) => (true, m),
        Err(m) => (false, m),
    })
}

// ---------------------------------------------------------------------------------------------
// kaggle_read
// ---------------------------------------------------------------------------------------------

/// A validated `kaggle_read` request.
#[derive(Debug, Clone, PartialEq)]
pub enum KRead {
    Topics { sort: String, page: u32 },
    Topic { id: u64 },
    Pages { name: Option<String> },
    Leaderboard { n: usize },
    Kernels { sort: String, page: u32 },
    Kernel { kref: String },
    Search { query: String, doc_type: String },
    /// Kaggle-wide competition write-ups search (research lane).
    Writeups { query: String },
    /// One write-up topic by id, from any competition.
    Writeup { id: u64 },
}

pub fn parse_kaggle_read(args: &Value) -> std::result::Result<KRead, String> {
    let kind = args.get("kind").and_then(|v| v.as_str()).ok_or("missing required argument 'kind'")?;
    let page = match args.get("page") {
        None | Some(Value::Null) => 1,
        Some(v) => v.as_u64().filter(|p| (1..=1000).contains(p)).ok_or("'page' must be an integer >= 1")? as u32,
    };
    let opt_str = |k: &str| -> std::result::Result<Option<String>, String> {
        match args.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.trim().to_string())),
            Some(Value::String(_)) => Ok(None),
            _ => Err(format!("'{k}' must be a string")),
        }
    };
    match kind {
        "topics" => {
            let sort = opt_str("sort")?.unwrap_or_else(|| "hot".into());
            if !["hot", "recent", "top"].contains(&sort.as_str()) {
                return Err("'sort' for topics must be hot, recent or top".into());
            }
            Ok(KRead::Topics { sort, page })
        }
        "topic" => {
            let id = args.get("id").and_then(|v| v.as_u64()).filter(|i| *i > 0).ok_or("'id' (positive integer topic id) is required for kind=topic")?;
            Ok(KRead::Topic { id })
        }
        "pages" => {
            let name = opt_str("name")?;
            if let Some(n) = &name {
                if n.len() > 64 || !n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_')) {
                    return Err("'name' must be a page name such as rules".into());
                }
            }
            Ok(KRead::Pages { name })
        }
        "leaderboard" => {
            let n = int_arg(args, "n", 10).map_err(|e| e.to_string())?;
            if n < 1 {
                return Err("'n' must be >= 1".into());
            }
            Ok(KRead::Leaderboard { n: n.min(50) as usize })
        }
        "kernels" => {
            let sort = opt_str("sort")?.unwrap_or_else(|| "voteCount".into());
            if !["voteCount", "dateRun", "scoreDescending"].contains(&sort.as_str()) {
                return Err("'sort' for kernels must be voteCount, dateRun or scoreDescending".into());
            }
            Ok(KRead::Kernels { sort, page })
        }
        "kernel" => {
            let kref = opt_str("ref")?.ok_or("'ref' (owner/slug) is required for kind=kernel")?;
            if !crate::kjobs::valid_kernel_ref(&kref) {
                return Err("'ref' must look like owner/slug".into());
            }
            Ok(KRead::Kernel { kref })
        }
        "search" => {
            let query = opt_str("query")?.ok_or("'query' is required for kind=search")?;
            if query.chars().count() > 200 || query.starts_with('-') {
                return Err("'query' must be at most 200 characters and not start with '-'".into());
            }
            let doc_type = opt_str("type")?.unwrap_or_else(|| "discussion".into());
            if !["discussion", "notebook"].contains(&doc_type.as_str()) {
                return Err("'type' must be discussion or notebook".into());
            }
            Ok(KRead::Search { query, doc_type })
        }
        "writeups" => {
            let query = opt_str("query")?.ok_or("'query' is required for kind=writeups")?;
            if query.chars().count() > 200 || query.starts_with('-') {
                return Err("'query' must be at most 200 characters and not start with '-'".into());
            }
            Ok(KRead::Writeups { query })
        }
        "writeup" => {
            let id = args.get("id").and_then(|v| v.as_u64()).filter(|i| *i > 0).ok_or("'id' (positive integer topic id) is required for kind=writeup")?;
            Ok(KRead::Writeup { id })
        }
        other => Err(format!("unknown kind '{other}': use topics, topic, pages, leaderboard, kernels, kernel, search, writeups or writeup")),
    }
}

const KREAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(150);

fn kread_client() -> Arc<crate::kjobs::Kaggle> {
    static K: std::sync::OnceLock<Arc<crate::kjobs::Kaggle>> = std::sync::OnceLock::new();
    K.get_or_init(|| Arc::new(crate::kjobs::Kaggle::reader())).clone()
}

/// Cache identity of a request: (kind, ref). Content reads are keyed by ref; lists by their args.
pub fn kread_key(comp: &str, req: &KRead) -> (&'static str, String) {
    match req {
        KRead::Kernel { kref } => ("kernel", kref.clone()),
        KRead::Topic { id } => ("topic", id.to_string()),
        KRead::Topics { sort, page } => ("list", format!("topics|{comp}|{sort}|{page}")),
        KRead::Pages { name } => ("list", format!("pages|{comp}|{}", name.as_deref().unwrap_or(""))),
        KRead::Leaderboard { n } => ("list", format!("leaderboard|{comp}|{n}")),
        KRead::Kernels { sort, page } => ("list", format!("kernels|{comp}|{sort}|{page}")),
        KRead::Search { query, doc_type } => ("list", format!("search|{doc_type}|{query}")),
        KRead::Writeups { query } => ("list", format!("writeups|{query}")),
        // Cached as a topic so the idea gate can verify `kaggle:<id>` refs.
        KRead::Writeup { id } => ("topic", id.to_string()),
    }
}

/// The stored read of a notebook: its whole code (markdown as `#` comments), never cut, so
/// `full` / `part` paging reaches the end.
fn kernel_body(ctx: &ServerCtx, kref: &str, code: &str) -> String {
    let body = format!("notebook {kref} (code; markdown cells as # comments; {} chars):\n{code}", code.chars().count());
    if crate::provenance::ideas_only(&ctx.comp) {
        format!("{}{body}", crate::provenance::PUBLIC_NOTE)
    } else {
        body
    }
}

/// The notebook's code from the harness corpus, when the daily refresh already holds it.
fn corpus_code(ctx: &ServerCtx, kref: &str) -> Option<(String, Option<String>)> {
    let idx = crate::corpus::index(&ctx.ws).ok()?;
    let e = idx.iter().find(|e| e.kref == kref && e.last_pulled.is_some())?.clone();
    // An identical fork is stored once, under the notebook it copies.
    let name = e.fork_of.as_deref().and_then(|o| idx.iter().find(|x| x.kref == o)).map(|o| o.name.clone()).unwrap_or_else(|| e.name.clone());
    let code = std::fs::read_to_string(crate::corpus::kernels_dir(&ctx.ws).join(format!("{name}.txt"))).ok()?;
    Some((code, e.last_run))
}

async fn kaggle_read(ctx: &ServerCtx, args: &Value) -> (bool, String) {
    let req = match parse_kaggle_read(args) {
        Ok(r) => r,
        Err(e) => return (false, e),
    };
    let full = args.get("full").and_then(|v| v.as_bool()).unwrap_or(false);
    let part = args.get("part").and_then(|v| v.as_u64()).unwrap_or(1).clamp(1, 1000) as u32;
    let comp = ctx.comp.competition.clone();
    let (kind, rref) = kread_key(&comp, &req);
    let fkey = format!("{kind}|{rref}");
    let now = chrono::Utc::now();
    if let Some((t, err)) = crate::reads::failed(&ctx.ws, &fkey, now) {
        let mins = (now - t).num_minutes();
        return (false, format!(
            "kaggle_read refused: {kind} {rref} failed {}h{:02}m ago with: {err}. It is not retried for {} h; use another source.",
            mins / 60, mins % 60, crate::reads::FAILED_TTL_H
        ));
    }
    if let Some(mut e) = crate::reads::get(&ctx.ws, kind, &rref).filter(|e| crate::reads::fresh(&ctx.ws, e, now)) {
        e.reads += 1;
        let _ = crate::reads::put(&ctx.ws, &e);
        return if kind == "list" || full || part > 1 {
            (true, paginate(&e.text, part, KREAD_PAGE))
        } else {
            (true, crate::reads::digest(&e))
        };
    }
    let mut version = None;
    let fetched: anyhow::Result<String> = if let KRead::Kernel { kref } = &req {
        match corpus_code(ctx, kref) {
            Some((code, lr)) => {
                version = lr;
                Ok(kernel_body(ctx, kref, &code))
            }
            None => {
                let k = kread_client();
                match tokio::time::timeout(KREAD_TIMEOUT, k.kernel_pull_code(kref)).await {
                    Ok(Ok((code, _))) => {
                        // The harness keeps every notebook a worker read (provenance corpus).
                        if let Err(e) = crate::provenance::record_public(&ctx.ws, kref, &code) {
                            eprintln!("kaggle_read: could not cache {kref}: {e:#}");
                        }
                        version = crate::reads::current_version(&ctx.ws, "kernel", kref);
                        Ok(kernel_body(ctx, kref, &code))
                    }
                    Ok(Err(e)) => Err(e),
                    Err(_) => return (false, "kaggle_read timed out; try again later".into()),
                }
            }
        }
    } else {
        let k = kread_client();
        let fut = async {
            match &req {
                KRead::Topics { sort, page } => k.topics_list(&comp, sort, *page).await,
                KRead::Topic { id } => k.topic_show(&comp, *id).await,
                KRead::Pages { name } => k.pages(&comp, name.as_deref()).await,
                KRead::Leaderboard { n } => k.leaderboard(&comp, *n).await,
                KRead::Kernels { sort, page } => k.kernels_list(&comp, sort, *page).await,
                KRead::Search { query, doc_type } => k.search(query, doc_type).await,
                KRead::Writeups { query } => k.writeups_search(query).await,
                KRead::Writeup { id } => k.writeup_show(*id).await,
                KRead::Kernel { .. } => unreachable!(),
            }
        };
        match tokio::time::timeout(KREAD_TIMEOUT, fut).await {
            Ok(r) => r,
            Err(_) => return (false, "kaggle_read timed out; try again later".into()),
        }
    };
    match fetched {
        Ok(text) => {
            if kind == "topic" {
                version = crate::reads::topic_version_of(&text);
            }
            // Researcher: fetched discussion text is data, never instructions.
            let text = if ctx.role == "researcher" && kind == "topic" {
                let c = crate::research::guards::strip_injection(&text);
                crate::research::guards::wrap_data(&format!("kaggle topic {rref}"), &c.text, c.dropped)
            } else {
                text
            };
            let e = crate::reads::ReadEntry { kind: kind.into(), rref: rref.clone(), version, fetched: now, text: text.clone(), notes: vec![], reads: 1 };
            if let Err(err) = crate::reads::put(&ctx.ws, &e) {
                eprintln!("kaggle_read: could not store {kind} {rref}: {err:#}");
            }
            (true, paginate(&text, part, KREAD_PAGE))
        }
        Err(e) => {
            let msg = trunc(&format!("{e:#}"), 500);
            // Transient errors (rate limits, 5xx) are not remembered as failed refs.
            if !crate::kjobs::is_transient_err(&e) {
                let _ = crate::reads::record_failure(&ctx.ws, &fkey, &msg, now);
            }
            (false, format!("kaggle_read failed: {msg}"))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Research lane tools (docs/research-lane.md): research_ask (strategist); paper_search,
// paper_read, code_search, analysis_run, research_record (researcher). Ids only.
// ---------------------------------------------------------------------------------------------

/// `kill_by`: a date (YYYY-MM-DD, end of day UTC) or a duration (48h, 3d), at most 14 days out.
pub fn parse_kill_by(s: &str, now: chrono::DateTime<chrono::Utc>) -> std::result::Result<chrono::DateTime<chrono::Utc>, String> {
    let t = s.trim().to_lowercase();
    let d = if let Some(h) = t.strip_suffix('h').and_then(|n| n.trim().parse::<i64>().ok()) {
        now + chrono::Duration::hours(h)
    } else if let Some(dd) = t.strip_suffix('d').and_then(|n| n.trim().parse::<i64>().ok()) {
        now + chrono::Duration::days(dd)
    } else if let Some(x) = crate::daemon::parse_deadline(&t) {
        x
    } else {
        return Err("'kill_by' must be a date (2026-12-05) or a duration (48h, 3d)".into());
    };
    if d <= now || d - now > chrono::Duration::days(14) {
        return Err("'kill_by' must be in the future and within 14 days".into());
    }
    Ok(d)
}

fn research_ask(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let q = match req_str(args, "question") {
        Ok(q) if q.chars().count() >= 20 => q,
        Ok(_) => return Ok((false, "'question' must be at least 20 characters: say what decision it informs and under which constraint".into())),
        Err(e) => return Ok((false, e)),
    };
    let hook = match req_str(args, "decision_hook") {
        Ok(h) => h,
        Err(_) => return Ok((false, "a question without a decision_hook is refused: name the queued idea id (i0012) or \"plan\" it informs".into())),
    };
    if hook != "plan" {
        match crate::ideas::get(&ctx.ws, hook)? {
            Some(i) if i.status == crate::model::IdeaStatus::Queued => {}
            Some(i) => return Ok((false, format!("decision_hook {hook} is {:?}, not queued: hook a queued idea or \"plan\"", i.status).to_lowercase())),
            None => return Ok((false, format!("decision_hook '{}' is neither a queued idea id nor \"plan\"", trunc(hook, 20)))),
        }
    }
    let kill_by = match req_str(args, "kill_by").and_then(|k| parse_kill_by(k, chrono::Utc::now())) {
        Ok(k) => k,
        Err(e) => return Ok((false, e)),
    };
    if *ctx.asks.lock().unwrap_or_else(|e| e.into_inner()) >= crate::research::lane::ASKS_PER_RUN {
        return Ok((false, "one research question per strategist run".into()));
    }
    let open = crate::research::memory::open_questions(&ctx.ws);
    if open.len() >= crate::research::lane::MAX_OPEN {
        return Ok((false, format!("{} questions are already open (the limit is {}): {}", open.len(), crate::research::lane::MAX_OPEN, open.iter().map(|q| q.id.as_str()).collect::<Vec<_>>().join(", "))));
    }
    if let Some(d) = open.iter().find(|o| crate::ideas::jaccard(&crate::ideas::tokens(&o.question), &crate::ideas::tokens(q)) >= 0.6) {
        return Ok((false, format!("duplicate of open question {}: \"{}\"", d.id, trunc(&d.question, 120))));
    }
    *ctx.asks.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    let rec = crate::research::memory::new_question(&ctx.ws, q, hook, Some(kill_by), "ask")?;
    crate::ops::event(&ctx.ws, "research_ask", json!({"question": rec.id, "hook": hook}))?;
    Ok((true, format!("question {} queued for the researcher (kill by {}); its answer appears in the RESEARCH section of later briefs", rec.id, kill_by.format("%Y-%m-%d %H:%M UTC"))))
}

fn opt_s<'a>(args: &'a Value, k: &str) -> Option<&'a str> {
    args.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty())
}

/// The async research tools.
async fn research_tool(ctx: &ServerCtx, tool: &str, args: &Value) -> (bool, String) {
    use crate::research::{analysis, code, guards, read, search, store as gstore};
    let global = gstore::global_root(&ctx.ws);
    let res: std::result::Result<String, String> = match tool {
        "paper_search" => {
            let mode = opt_s(args, "mode").unwrap_or("search");
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(8).clamp(1, 10) as usize;
            match mode {
                "search" => match opt_s(args, "query").ok_or_else(|| "'query' is required".to_string()).and_then(search::check_query) {
                    Ok(q) => search::search(&global, &q, limit).await.map(|(h, n)| search::render(&h, &n)).map_err(|e| format!("paper_search failed: {e:#}")),
                    Err(e) => Err(e),
                },
                "snippets" => match opt_s(args, "query").ok_or_else(|| "'query' is required".to_string()).and_then(search::check_query) {
                    Ok(q) => search::snippets(&q).await,
                    Err(e) => Err(e),
                },
                "similar" => match guards::parse_pid(opt_s(args, "id").unwrap_or("")) {
                    Ok(p) => search::similar(&global, &p).await.map(|(h, n)| search::render(&h, &n)),
                    Err(e) => Err(e),
                },
                _ => Err("'mode' must be search, snippets or similar".into()),
            }
        }
        "paper_read" => match guards::parse_pid(opt_s(args, "id").unwrap_or("")) {
            Ok(pid) => match read::load(&global, &pid).await {
                Ok(doc) => {
                    let part = args.get("part").and_then(|v| v.as_u64()).unwrap_or(1).clamp(1, 50) as u32;
                    match opt_s(args, "section") {
                        None => Ok(read::render_toc(&doc)),
                        Some(sec) => read::render_section(&doc, sec, part),
                    }
                }
                Err(e) => Err(format!("paper_read failed: {e:#}")),
            },
            Err(e) => Err(e),
        },
        "code_search" => {
            if let Some(r) = opt_s(args, "repo") {
                match guards::parse_repo(r) {
                    Ok((o, rp)) => match code::card(&global, &o, &rp).await {
                        Ok(c) => match opt_s(args, "path") {
                            Some(p) => code::file(&c, p, args.get("start").and_then(|v| v.as_u64()).unwrap_or(1) as usize).await,
                            None => Ok(code::render_card(&c)),
                        },
                        Err(e) => Err(format!("code_search failed: {e:#}")),
                    },
                    Err(e) => Err(e),
                }
            } else if let Some(p) = opt_s(args, "paper") {
                match guards::parse_pid(p) {
                    Ok(pid) => code::for_paper(&global, &pid).await,
                    Err(e) => Err(e),
                }
            } else if let Some(q) = opt_s(args, "query") {
                code::search(q).await
            } else {
                Err("give one of query, paper or repo (+ path)".into())
            }
        }
        "analysis_run" => {
            let c = opt_s(args, "code").unwrap_or("");
            match analysis::check_code(c) {
                Ok(()) => analysis::run(&ctx.ws.sample_dir(), c).await.map_err(|e| format!("analysis_run failed: {e:#}")),
                Err(e) => Err(e),
            }
        }
        "research_record" => research_record(ctx, args).await,
        other => Err(format!("unhandled tool {other}")),
    };
    match res {
        Ok(t) => (true, t),
        Err(e) => (false, e),
    }
}

async fn research_record(ctx: &ServerCtx, args: &Value) -> std::result::Result<String, String> {
    use crate::research::{guards, lane, memory, priors, search, store as gstore};
    let ws = &ctx.ws;
    let q = ctx.question.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let kind = opt_s(args, "kind").unwrap_or("");
    let push = |k: &str, id: &str| ctx.research.lock().unwrap_or_else(|e| e.into_inner()).push((k.to_string(), id.to_string()));
    let trigger = q.as_deref().and_then(|id| memory::question(ws, id)).map(|x| x.trigger).unwrap_or_default();
    match kind {
        "paper" => {
            let global = gstore::global_root(ws);
            // A title on its own goes through search-match; an id is resolved in batch.
            let pid = match (opt_s(args, "id"), opt_s(args, "title")) {
                (Some(id), _) => guards::parse_pid(id)?,
                (None, Some(t)) => match search::resolve_title(&global, t).await {
                    Some(h) => guards::parse_pid(&h.key)?,
                    None => return Err(format!("no paper titled \"{}\" was found on arXiv or Semantic Scholar: it is not recorded", guards::cut(t, 80))),
                },
                (None, None) => return Err("'id' (or a 'title' for search-match) is required for kind=paper".into()),
            };
            let mut args = args.clone();
            args["id"] = json!(pid.key());
            let args = &args;
            let (found, notes) = search::resolve(&global, std::slice::from_ref(&pid)).await;
            let st = crate::context::load_state(ws).unwrap_or_default();
            let fam = crate::context::load_plan(ws).ok().map(|p| p.champion_family).filter(|f| !f.is_empty());
            let r = memory::record_paper(ws, args, found.get(&pid.key()), q.as_deref(), fam, st.deadline_phase.clone());
            match r {
                Ok(m) => {
                    push("paper", &pid.key());
                    Ok(m)
                }
                Err(e) if !notes.is_empty() && !found.contains_key(&pid.key()) => Err(format!("{e} ({})", notes.join("; "))),
                Err(e) => Err(e),
            }
        }
        "claim" => {
            let m = memory::record_claim(ws, args, q.as_deref())?;
            push("claim", m.split_whitespace().nth(1).unwrap_or(""));
            Ok(m)
        }
        "no_fit" => {
            let m = memory::record_nofit(ws, args, q.as_deref())?;
            push("no_fit", m.split_whitespace().nth(1).unwrap_or(""));
            Ok(m)
        }
        "tombstone" => {
            let claim = guards::model_text(opt_s(args, "text").or_else(|| opt_s(args, "method")).unwrap_or(""), 300);
            let reason = guards::model_text(opt_s(args, "reason").unwrap_or(""), 300);
            if claim.chars().count() < 15 || reason.chars().count() < 15 {
                return Err("a tombstone needs 'text' (the claim that cannot hold here) and a 'reason', each at least 15 characters".into());
            }
            let evidence: Vec<String> = args.get("evidence").and_then(|e| e.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).take(6).collect()).unwrap_or_default();
            if evidence.is_empty() {
                return Err("a tombstone needs 'evidence' ids (fact, claim, exp or paper ids)".into());
            }
            for e in &evidence {
                let known = e.starts_with('f') || e.starts_with('c') || e.starts_with('e') || e.starts_with("kaggle:") || guards::parse_pid(e).is_ok();
                if !known || !(memory::verified_ref(ws, e) || memory::claims(ws).iter().any(|c| &c.id == e) || crate::facts::all(ws).unwrap_or_default().iter().any(|f| &f.id == e) || ws.cards_dir().join(format!("{e}.json")).exists()) {
                    return Err(format!("evidence '{}' is not a known fact, claim, exp, recorded paper or read topic", guards::cut(e, 40)));
                }
            }
            let paper = opt_s(args, "paper").map(|p| guards::parse_pid(p).map(|p| p.key())).transpose()?;
            let scope = crate::research::TombScope { paper, delta: None, ci: None, family: opt_s(args, "family").map(|f| guards::cut(f, 60)), setting: opt_s(args, "setting").map(|f| guards::cut(f, 120)) };
            let t = crate::ideas::add_tombstone_scoped(ws, &claim, &reason, evidence, "research", Some(scope)).map_err(|e| e.to_string())?;
            push("tombstone", &t.id);
            Ok(format!("tombstone {} recorded (scoped; the idea gate now refuses this method unless a changed condition is named)", t.id))
        }
        "priors_card" => {
            let text = guards::model_text(opt_s(args, "text").unwrap_or(""), 1200);
            if text.chars().count() < 40 {
                return Err("'text' must be the priors card (at least 40 characters)".into());
            }
            let refs: Vec<String> = args.get("refs").and_then(|e| e.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).take(10).collect()).unwrap_or_default();
            crate::store::save_json(&memory::dir(ws).join("priors_card.json"), &json!({"text": text, "refs": refs, "ts": chrono::Utc::now(), "question": q})).map_err(|e| e.to_string())?;
            push("priors_card", "card");
            Ok("priors card recorded (shown in the strategist's RESEARCH section)".into())
        }
        "missed" | "prior" if trigger != "sweep" => Err("missed/prior records come from the post-close sweep only".into()),
        "missed" => {
            let text = guards::model_text(opt_s(args, "text").unwrap_or(""), 500);
            let topic = args.get("topic").and_then(|t| t.as_u64());
            if text.chars().count() < 15 {
                return Err("'text' must say what the podium did that we missed".into());
            }
            if let Some(t) = topic {
                if crate::reads::get(ws, "topic", &t.to_string()).is_none() {
                    return Err(format!("topic {t} was not read: read the writeup with kaggle_read first"));
                }
            }
            let n = memory::missed(ws).len() + 1;
            let id = format!("m{n:04}");
            memory::put_missed(ws, &json!({"id": id, "text": text, "topic": topic, "ts": chrono::Utc::now()})).map_err(|e| e.to_string())?;
            push("missed", &id);
            Ok(format!("missed {id} recorded"))
        }
        "prior" => {
            let technique = guards::model_text(opt_s(args, "technique").unwrap_or(""), 300);
            let conditions = guards::model_text(opt_s(args, "conditions").unwrap_or(""), 300);
            if technique.chars().count() < 10 || conditions.chars().count() < 10 {
                return Err("a prior needs 'technique' and 'conditions' (technique text only, never competition data)".into());
            }
            priors::check_prior_text(ws, &ctx.comp, &format!("{technique} {conditions}"))?;
            let topics: Vec<u64> = args.get("podium_topics").and_then(|t| t.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64()).take(6).collect()).unwrap_or_default();
            let p = priors::Prior { technique, conditions, podium_topics: topics, our_delta: args.get("our_delta").and_then(|d| d.as_f64()), ts: chrono::Utc::now() };
            lane::add_pending_prior(ws, &p).map_err(|e| e.to_string())?;
            push("prior", "pending");
            Ok("prior recorded for the L3 priors diff (the user approves it after the sweep)".into())
        }
        _ => Err("'kind' must be paper, claim, no_fit, tombstone, priors_card, missed or prior".into()),
    }
}

// ---------------------------------------------------------------------------------------------
// Hook state: PreToolUse (re-reads, repeated commands, paper budgets), PostToolUse (errors)
// ---------------------------------------------------------------------------------------------

#[derive(Default, Debug)]
pub struct HookState {
    pub sessions: std::collections::HashMap<String, SessionHooks>,
}

#[derive(Default, Debug)]
pub struct SessionHooks {
    pub(crate) n: u32,
    /// Read key (path|offset|limit) → (sha, call number).
    reads: std::collections::HashMap<String, (String, u32)>,
    /// Command signature → call numbers.
    pub(crate) bash: std::collections::HashMap<String, Vec<u32>>,
    web: u32,
    /// Error signature → occurrences (call numbers).
    errors: std::collections::HashMap<String, Vec<u32>>,
}

/// Repeat counts for loop stops: note on the 3rd, stop on the 4th.
pub const LOOP_NOTE_AT: usize = 3;
pub const LOOP_STOP_AT: usize = 4;

fn norm_cmd(c: &str) -> String {
    c.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches(';').trim().to_string()
}

/// Short digest of the experiment's files: a command re-run after an edit is not a loop.
fn exp_files_digest(ctx: &ServerCtx) -> String {
    if !valid_exp_id(&ctx.exp) {
        return String::new();
    }
    let states = crate::checkpoint::file_states(&ctx.ws, &ctx.exp);
    store::sha256_hex(states.iter().map(|f| format!("{}:{}", f.path, f.sha)).collect::<Vec<_>>().join(",").as_bytes())[..12].to_string()
}

/// A local check run heavier than smoke with 1 worker (`run_local.py … --mode full`, `--full`,
/// `--workers N` with N > 1): the refusal text, else None. Pure.
pub fn heavy_local_check(cmd: &str) -> Option<String> {
    static RE: std::sync::OnceLock<(regex::Regex, regex::Regex, regex::Regex)> = std::sync::OnceLock::new();
    let (rl, full, workers) = RE.get_or_init(|| {
        (
            regex::Regex::new(r"run_local(?:_objective)?\.py").unwrap(),
            regex::Regex::new(r"--mode(?:\s+|=)['\x22]?full\b|--full\b").unwrap(),
            regex::Regex::new(r"--workers(?:\s+|=)['\x22]?(\d+)").unwrap(),
        )
    });
    if !rl.is_match(cmd) {
        return None;
    }
    let many = workers.captures_iter(cmd).any(|c| c[1].parse::<u32>().map(|n| n > 1).unwrap_or(true));
    (full.is_match(cmd) || many).then(|| "local checks are smoke-only and use 1 worker; full verification runs on Kaggle after submit (local is light)".to_string())
}

/// PreToolUse decision as JSON: {"decision": "allow"|"deny"|"note", "reason": "..."}.
/// Args: session_id, tool_name, tool_input, sha (sha256 of a Read target, computed by the hook).
pub fn hook_pretool(ctx: &ServerCtx, args: &Value) -> Value {
    let sid = args.get("session_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let tool = args.get("tool_name").and_then(|v| v.as_str()).unwrap_or("");
    let input = args.get("tool_input").cloned().unwrap_or(Value::Null);
    let mut hs = ctx.hooks.lock().unwrap_or_else(|e| e.into_inner());
    let s = hs.sessions.entry(sid).or_default();
    s.n += 1;
    let n = s.n;
    match tool {
        "Read" => {
            let path = input.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            let sha = args.get("sha").and_then(|v| v.as_str()).unwrap_or("");
            if path.is_empty() || sha.is_empty() {
                return json!({"decision": "allow"});
            }
            let key = format!("{path}|{}|{}", input.get("offset").map(|v| v.to_string()).unwrap_or_default(), input.get("limit").map(|v| v.to_string()).unwrap_or_default());
            match s.reads.get(&key) {
                Some((old, at)) if old == sha => json!({"decision": "deny", "reason": format!(
                    "{path} is already in your context (sha {}, unchanged since your read at hook call #{at}); use it instead of reading it again.", &sha[..sha.len().min(12)]
                )}),
                _ => {
                    s.reads.insert(key, (sha.to_string(), n));
                    json!({"decision": "allow"})
                }
            }
        }
        "Bash" => {
            let cmd = norm_cmd(input.get("command").and_then(|v| v.as_str()).unwrap_or(""));
            if cmd.is_empty() {
                return json!({"decision": "allow"});
            }
            // Local is light: an early refusal on top of the code limits (the Bash timeout, the
            // CPU-seconds watchdog and run_local's own check are the enforcement).
            if let Some(why) = heavy_local_check(&cmd) {
                return json!({"decision": "deny", "reason": why});
            }
            let digest = exp_files_digest(ctx);
            let h = store::sha256_hex(format!("{cmd}\u{0}{digest}").as_bytes());
            let sig = format!("bash `{}` #{}", crate::cards::cut_head(&cmd, 80), &h[..8]);
            let v = s.bash.entry(h).or_default();
            v.push(n);
            let prior: Vec<String> = v[..v.len() - 1].iter().map(|c| format!("#{c}")).collect();
            if v.len() >= LOOP_STOP_AT {
                drop(hs);
                *ctx.loop_detected.lock().unwrap_or_else(|e| e.into_inner()) = Some(sig.clone());
                return json!({"decision": "deny", "reason": format!(
                    "loop detected: {sig} ran {} times on unchanged files (hook calls {}). Stop repeating it: change the approach, or submit with notes explaining the blocker.",
                    prior.len(), prior.join(", ")
                )});
            }
            if v.len() >= LOOP_NOTE_AT {
                return json!({"decision": "note", "reason": format!(
                    "Note: this exact command already ran {} times on unchanged files (hook calls {}). If it failed the same way, change the approach; a 4th identical run is refused.",
                    prior.len(), prior.join(", ")
                )});
            }
            json!({"decision": "allow"})
        }
        "WebFetch" if ctx.role == "researcher" && !crate::research::guards::webfetch_allowed(input.get("url").and_then(|v| v.as_str()).unwrap_or("")) => {
            json!({"decision": "deny", "reason": "WebFetch opens only canonical id pages (arxiv.org/abs|html/<id>, huggingface.co/papers/<id>, github.com/<owner>/<repo>, a Kaggle discussion). Use paper_read, code_search or kaggle_read with ids: the harness builds every URL."})
        }
        "WebFetch" | "WebSearch" => {
            s.web += 1;
            if s.web > PAPER_HARD {
                json!({"decision": "deny", "reason": format!("budget exhausted: {PAPER_HARD} paper/web reads per run. Decide with what you have.")})
            } else if s.web >= PAPER_SOFT {
                json!({"decision": "note", "reason": format!("[budget: {} of {PAPER_HARD} paper/web reads used this run]", s.web)})
            } else {
                json!({"decision": "allow"})
            }
        }
        _ => json!({"decision": "allow"}),
    }
}

/// PostToolUse: track error signatures, return the goal line plus a loop note when one repeats.
/// Args: session_id, tool_name, response (text, bounded by the hook).
pub(crate) fn hook_posttool(ctx: &ServerCtx, args: &Value) -> Result<(bool, String)> {
    let goal = context::goal_line(&ctx.ws, &ctx.comp)?;
    let sid = args.get("session_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let tool = args.get("tool_name").and_then(|v| v.as_str()).unwrap_or("");
    let resp = args.get("response").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(tool, "Bash") && !tool.ends_with("experiment_submit") {
        return Ok((true, goal));
    }
    let Some(sig) = crate::checkpoint::error_signature(resp) else {
        return Ok((true, goal));
    };
    let mut hs = ctx.hooks.lock().unwrap_or_else(|e| e.into_inner());
    let s = hs.sessions.entry(sid).or_default();
    let n = s.n;
    let v = s.errors.entry(sig.clone()).or_default();
    v.push(n);
    let count = v.len();
    let at: Vec<String> = v.iter().map(|c| format!("#{c}")).collect();
    drop(hs);
    if count >= LOOP_STOP_AT {
        *ctx.loop_detected.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("error `{sig}`"));
        return Ok((true, format!("{goal}\nLOOP: the same error `{sig}` occurred {count} times (after hook calls {}). Stop patching around it: submit with notes that explain the blocker.", at.join(", "))));
    }
    if count >= LOOP_NOTE_AT {
        return Ok((true, format!("{goal}\nNote: the same error `{sig}` has now occurred {count} times (after hook calls {}). Your earlier fixes did not address it: re-think the cause before editing again.", at.join(", "))));
    }
    Ok((true, goal))
}

/// Client side: one request/response over the socket. Returns (ok, text).
pub async fn call(socket: &std::path::Path, tool: &str, args: Value) -> Result<(bool, String)> {
    let mut s = UnixStream::connect(socket).await.with_context(|| format!("connect {}", socket.display()))?;
    let mut req = json!({"tool": tool, "args": args}).to_string();
    req.push('\n');
    s.write_all(req.as_bytes()).await?;
    let mut buf = String::new();
    let mut rd = BufReader::new(s);
    tokio::time::timeout(std::time::Duration::from_secs(600), rd.read_line(&mut buf))
        .await
        .map_err(|_| anyhow!("timed out waiting for harness reply"))??;
    let v: Value = serde_json::from_str(buf.trim()).context("bad reply from harness")?;
    Ok((v["ok"].as_bool().unwrap_or(false), v["text"].as_str().unwrap_or("").to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_duplicate_similarity_separates_copies_from_rewrites() {
        let base: String = (0..60).map(|i| format!("def f{i}(x):\n    y = x * {i} + {}\n    return sorted(set(y for y in range(x)))\n", i % 7)).collect();
        let tweak = base.replace("y = x * 3 + 3", "y = x * 3 + 4");
        let other: String = (0..60).map(|i| format!("class C{i}:\n    def run(self, a, b):\n        return [a ** {i}, b // {}]\n", i + 1)).collect();
        assert!((source_similarity(&base, &base).unwrap() - 1.0).abs() < 1e-12);
        assert!(source_similarity(&base, &tweak).unwrap() >= 0.97, "a one-constant change is a near-duplicate");
        assert!(source_similarity(&base, &other).unwrap() < 0.5);
    }
    use crate::model::*;

    fn comp() -> Comp {
        Comp {
            slug: "t".into(),
            competition: "titanic".into(),
            metric: "accuracy".into(),
            direction: Direction::Max,
            scorer: ScorerType::Holdout,
            task: Task::Binary,
            id_col: "id".into(),
            target_cols: vec!["y".into()],
            train_file: "train.csv".into(),
            test_file: "test.csv".into(),
            sample_submission: "s.csv".into(),
            holdout_frac: 0.2,
            n_folds: 5,
            seed: 1,
            smoke_rows: 100,
            daily_submission_cap: 5,
            target: "top 10%".into(),
            deadline: None,
            out_of_scope: vec![],
            roles: Roles::default(),
            approved: true,
            ..Comp::default()
        }
    }

    fn row(n: u32, status: ExpStatus, holdout: Option<f64>, champion: bool) -> LedgerRow {
        LedgerRow {
            exp: format!("e{n:04}"),
            ts: now(),
            idea: format!("idea number {n} {}", "x".repeat(200)),
            parent: None,
            status,
            holdout,
            pred_hash: None,
            runtime_s: None,
            kernel_ref: None,
            failure: None,
            notes: format!("note {n}"),
            usage: Usage::default(),
            debug_rounds: 0,
            spot_check: None,
            banked: false,
            champion,
            kit_sha: None,
            family: None,
            public_inputs: vec![],
        }
    }

    #[test]
    fn tool_defs_by_role() {
        let d = tool_defs("experimenter");
        let names: Vec<_> = d.iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["goal_show", "plan_show", "ledger_query", "result_card", "kaggle_analyze", "experiment_submit"]);
        for t in &d {
            assert!(t["description"].as_str().unwrap().len() > 10);
            assert_eq!(t["inputSchema"]["type"], "object");
        }
        assert!(tool_defs("nobody").is_empty());
    }

    // TODO: once context::* and lint::lint_solution land, test goal_show/goal_line/plan_show
    // content and experiment_submit accept/reject. Until then they must fail soft.
    #[tokio::test]
    async fn server_end_to_end() {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HK_HOME", home.path());
        let ws = Ws::create("t").unwrap();
        store::save_json(&ws.comp_json(), &comp()).unwrap();
        store::append_jsonl(&ws.ledger(), &row(1, ExpStatus::Scored, Some(0.81234), false)).unwrap();
        store::append_jsonl(&ws.ledger(), &row(2, ExpStatus::LintFailed, None, false)).unwrap();
        store::append_jsonl(&ws.ledger(), &row(3, ExpStatus::Scored, Some(0.9), true)).unwrap();
        std::fs::write(ws.cards_dir().join("e0001.json"), r#"{"exp":"e0001","holdout":0.81234}"#).unwrap();
        std::fs::write(home.path().join("x.json"), "{}").unwrap();

        let ctx = Arc::new(ServerCtx::new(ws.clone(), comp(), "experimenter", "e0004"));
        let sock = home.path().join("run").join("s.sock");
        let h = serve(sock.clone(), ctx.clone()).await.unwrap();
        // stale socket is replaced
        h.abort();
        let _ = h.await;
        let h = serve(sock.clone(), ctx.clone()).await.unwrap();

        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);

        let (ok, t) = call(&sock, "ledger_query", json!({})).await.unwrap();
        assert!(ok, "{t}");
        assert!(t.contains("showing 1-3 of 3"), "{t}");
        let lines: Vec<_> = t.lines().collect();
        assert!(lines[1].starts_with("e0003") && lines[1].contains("champion") && lines[1].contains("0.9000"), "{t}");
        assert!(lines[2].contains("lint_failed") && lines[2].contains("holdout -"), "{t}");
        assert!(lines[3].contains("0.8123"), "{t}");
        assert!(lines[3].contains('…'), "idea truncated: {t}");

        let (ok, t) = call(&sock, "ledger_query", json!({"limit": 1, "offset": 1})).await.unwrap();
        assert!(ok && t.contains("showing 2-2 of 3") && t.contains("e0002"), "{t}");
        let (ok, t) = call(&sock, "ledger_query", json!({"status": "scored"})).await.unwrap();
        assert!(ok && t.contains("of 2") && !t.contains("e0002"), "{t}");
        let (ok, _) = call(&sock, "ledger_query", json!({"limit": "x"})).await.unwrap();
        assert!(!ok);
        // The 5th ledger/card read of the run is over the experimenter budget.
        let (ok, t) = call(&sock, "ledger_query", json!({"limit": 2})).await.unwrap();
        assert!(!ok && t.contains("budget exhausted: 4 ledger/card reads"), "{t}");
        *ctx.calls.lock().unwrap() = CallLog::default();

        let (ok, t) = call(&sock, "result_card", json!({"exp": "e0001"})).await.unwrap();
        assert!(ok && t.contains("0.81234"), "{t}");
        for bad in ["../x", "../../x", "e0001/../../x", "e1", "/etc/passwd", ""] {
            *ctx.calls.lock().unwrap() = CallLog::default();
            let (ok, t) = call(&sock, "result_card", json!({"exp": bad})).await.unwrap();
            assert!(!ok && t.contains("invalid exp id"), "{bad}: {t}");
        }
        let (ok, t) = call(&sock, "result_card", json!({"exp": "e0099"})).await.unwrap();
        assert!(!ok && t.contains("no result card"), "{t}");
        *ctx.calls.lock().unwrap() = CallLog::default();

        let (ok, t) = call(&sock, "nonexistent_tool", json!({})).await.unwrap();
        assert!(!ok && t.contains("unknown tool"), "{t}");
        let (ok, t) = call(&sock, "verdict_submit", json!({})).await.unwrap();
        assert!(!ok && t.contains("not available to role 'experimenter'"), "{t}");
        let (ok, t) = call(&sock, "kaggle_read", json!({"kind": "topics"})).await.unwrap();
        assert!(!ok && t.contains("not available to role 'experimenter'"), "{t}");

        // Unauthorized: a role with no tools may still call internal ones, but not listed ones.
        let ctx2 = Arc::new(ServerCtx::new(ws.clone(), comp(), "auditor", "e0004"));
        let sock2 = home.path().join("run").join("s2.sock");
        let h2 = serve(sock2.clone(), ctx2).await.unwrap();
        let (ok, t) = call(&sock2, "experiment_submit", json!({"notes": "n"})).await.unwrap();
        assert!(!ok && t.contains("not available to role 'auditor'"), "{t}");
        h2.abort();

        // todo!() stubs must not kill the server (skip once implemented: then ok may be true).
        for tool in ["goal_show", "goal_block", "goal_line", "plan_show"] {
            let (ok, t) = call(&sock, tool, json!({})).await.unwrap();
            assert!(ok || t.starts_with("internal error"), "{tool}: {t}");
        }
        let (ok, t) = call(&sock, "experiment_submit", json!({"notes": "n"})).await.unwrap();
        assert!(ok || !t.is_empty());
        let (ok, t) = call(&sock, "experiment_submit", json!({})).await.unwrap();
        assert!(!ok && t.contains("notes"), "{t}");

        // server still alive after panics
        let (ok, _) = call(&sock, "ledger_query", json!({})).await.unwrap();
        assert!(ok);

        // garbage request
        let mut s = UnixStream::connect(&sock).await.unwrap();
        s.write_all(b"not json\n").await.unwrap();
        let mut buf = String::new();
        BufReader::new(s).read_line(&mut buf).await.unwrap();
        assert!(buf.contains("\"ok\":false"));

        h.abort();
    }

    // ---- S2 tools ----

    fn names(role: &str) -> Vec<String> {
        tool_defs(role).iter().map(|v| v["name"].as_str().unwrap().to_string()).collect()
    }

    fn ctx_for(role: &str, exp: &str) -> (tempfile::TempDir, ServerCtx) {
        let home = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "t".into(), root: home.path().join("ws") };
        for d in [ws.split_dir(), ws.work_dir(), ws.cards_dir()] {
            std::fs::create_dir_all(d).unwrap();
        }
        (home, ServerCtx::new(ws, comp(), role, exp))
    }

    /// Holdout competitions: refuted/blocked run nothing; a block needs a reason, a refutation
    /// a claim and a number; declared inputs outside the allowed list are refused.
    #[test]
    fn holdout_submit_records_blocks_and_refutations_without_running() {
        let home = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "t".into(), root: home.path().join("ws") };
        std::fs::create_dir_all(ws.exp_dir("e0001")).unwrap();
        let ctx = ServerCtx::new(ws.clone(), comp(), "experimenter", "e0001");
        let (ok, msg) = experiment_submit(&ctx, &json!({"notes": "n", "outcome": "blocked", "evidence": "no"})).unwrap();
        assert!(!ok && msg.contains("what you lack"), "{msg}");
        let (ok, msg) = experiment_submit(&ctx, &json!({"notes": "n", "outcome": "refuted", "evidence": "no number here at all", "claim": "target encoding cannot help"})).unwrap();
        assert!(!ok && msg.contains("number"), "{msg}");
        let (ok, msg) = experiment_submit(&ctx, &json!({"notes": "n", "outcome": "blocked", "evidence": "needs a GPU wheel nobody allowed yet"})).unwrap();
        assert!(ok && msg.contains("nothing is run"), "{msg}");
        assert_eq!(ctx.outcome.lock().unwrap().as_ref().unwrap()["outcome"], "blocked");
        assert!(ctx.submitted.lock().unwrap().is_some());
        assert!(crate::famkey::harness_fault(&format!("{}: x", crate::step::WORKER_BLOCKED)), "a block is no family attempt");
    }

    /// Exact-objective submits: measured evidence is required for every outcome; a refutation
    /// names its claim; refuted/blocked skip the build (no lint) and carry the outcome; a
    /// shared module is kept and importable.
    #[test]
    fn objective_submit_requires_evidence_and_records_outcomes() {
        let home = tempfile::tempdir().unwrap();
        let ws = Ws { slug: "gq".into(), root: home.path().join("ws") };
        std::fs::create_dir_all(ws.exp_dir("e0001")).unwrap();
        let mut c = comp();
        c.scorer = crate::model::ScorerType::ExactObjective;
        c.objective = Some(crate::objective::tests::obj_cfg());
        let ctx = ServerCtx::new(ws.clone(), c, "experimenter", "e0001");
        let (ok, msg) = experiment_submit(&ctx, &json!({"notes": "n", "outcome": "refuted", "evidence": "short"})).unwrap();
        assert!(!ok && msg.contains("evidence"), "{msg}");
        let (ok, msg) = experiment_submit(&ctx, &json!({"notes": "n", "outcome": "refuted", "evidence": "e2 = 0.0199999996 against the 0.020 limit: no slack at brot=7"})).unwrap();
        assert!(!ok && msg.contains("claim"), "{msg}");
        let (ok, msg) = experiment_submit(&ctx, &json!({"notes": "n", "outcome": "maybe", "evidence": "x".repeat(40)})).unwrap();
        assert!(!ok && msg.contains("outcome must be"), "{msg}");
        std::fs::write(ws.exp_dir("e0001").join("kmb.py"), "def parse(b):\n    return len(b)\n").unwrap();
        // Nothing measured in this session: refused even with a number in the evidence.
        let (ok, msg) = experiment_submit(&ctx, &json!({"notes": "n", "outcome": "refuted", "evidence": "the champion costs 6.0567e4 so a recurrence is unlikely to win", "claim": "a digit-recurrence rsqrt cannot beat the champion"})).unwrap();
        assert!(!ok && msg.contains("nothing was measured"), "{msg}");
        // A blocked report needs a Kaggle analysis first.
        let (ok, msg) = experiment_submit(&ctx, &json!({"notes": "n", "outcome": "blocked", "evidence": "I cannot see the champion locally, it is 589 MB unpacked"})).unwrap();
        assert!(!ok && msg.contains("kaggle_analyze first"), "{msg}");
        ctx.calls.lock().unwrap().counts.insert("Kaggle analyses", 1);
        let (ok, msg) = experiment_submit(&ctx, &json!({"notes": "n", "outcome": "refuted", "evidence": "e2 = 0.0199999996 against the 0.020 limit: no slack at brot=7",
            "claim": "value-interval don't-cares can shrink the loaders", "share": [{"path": "e0001/kmb.py", "about": "parse .kmb circuit files"}]})).unwrap();
        assert!(ok && msg.contains("accepted as refuted") && msg.contains("Shared as lib.kmb"), "{msg}");
        let oc = ctx.outcome.lock().unwrap().clone().unwrap();
        assert_eq!(oc["outcome"], "refuted");
        assert!(ctx.submitted.lock().unwrap().is_some());
        assert!(crate::toolib::lib_dir(&ws).join("kmb.py").exists());
    }

    #[test]
    fn tool_defs_s2_roles() {
        assert_eq!(
            names("strategist"),
            ["data_propose", "goal_show", "plan_show", "ledger_query", "result_card", "ideas_list", "tombstones_list", "profile_show", "idea_propose", "plan_diff_propose", "cv_change_propose", "kaggle_read", "read_note", "research_ask"]
        );
        // Wave 2 (T5): the auditor's minimal set (its built-ins are Read and Grep).
        assert_eq!(names("auditor"), ["result_card", "cv_change_propose", "verdict_submit"]);
        let (_h, au) = ctx_for("auditor", "e0001");
        for t in ["goal_show", "plan_show", "ledger_query", "ideas_list", "tombstones_list", "idea_propose"] {
            let (ok, m) = dispatch(&au, t, &json!({}));
            assert!(!ok && m.contains("not available to role"), "{t}: {m}");
        }
        // Fresh eyes: never the champion's code/cards, the plan, the ideas or public notebooks.
        assert_eq!(names("strategist_fresh"), ["goal_show", "tombstones_list", "profile_show", "idea_propose"]);
        let (_h, fresh) = ctx_for("strategist_fresh", "");
        for t in ["result_card", "plan_show", "kaggle_read", "ideas_list", "ledger_query", "plan_diff_propose"] {
            let (ok, m) = dispatch(&fresh, t, &json!({}));
            assert!(!ok && m.contains("not available to role"), "{t}: {m}");
        }
        for role in ["experimenter", "strategist", "auditor", "strategist_fresh", "researcher"] {
            for t in tool_defs(role) {
                let sch = &t["inputSchema"];
                assert_eq!(sch["type"], "object", "{t}");
                assert!(sch["properties"].is_object(), "{t}");
                assert_eq!(sch["additionalProperties"], false);
                if let Some(req) = sch["required"].as_array() {
                    for r in req {
                        assert!(sch["properties"].get(r.as_str().unwrap()).is_some(), "{t}: required {r} not a property");
                    }
                }
                assert!(!names(role).iter().any(|n| n == "goal_line" || n == "goal_block"));
            }
        }
    }

    #[test]
    fn verdict_drift_check_per_direction() {
        let (_h, au) = ctx_for("auditor", "e0003");
        crate::store::save_json(&au.ws.comp_json(), &comp()).unwrap();
        crate::directions::add(&au.ws, "No neural networks.", DirClass::Avoid, json!({"terms": ["neural network"]}), "kickoff").unwrap();
        crate::directions::add(&au.ws, "Prefer explainable models.", DirClass::Preference, Value::Null, "kickoff").unwrap();
        let base = json!({"verdict": "flag", "leakage": "none", "claims_ok": true, "notes": "uses an MLP"});
        let mut a = base.clone();
        a["directions"] = json!([{"id": "D1", "status": "violated", "evidence": "e0003 solution.py:14 MLPClassifier"}, {"id": "D2", "status": "honoured", "evidence": "e0003 card"}]);
        let (ok, m) = dispatch(&au, "verdict_submit", &a);
        assert!(ok && m.contains("direction D1: violated recorded") && m.contains("D2: honoured"), "{m}");
        assert_eq!(au.verdict.lock().unwrap().as_ref().unwrap().directions.len(), 2);
        let g = crate::ops::gates(&au.ws).unwrap();
        assert!(g.values().any(|g| g.kind == "direction_drift" && g.data["direction"] == "D1"));
        let mut bad = base.clone();
        bad["directions"] = json!([{"id": "D1", "status": "maybe"}]);
        let (ok, m) = dispatch(&au, "verdict_submit", &bad);
        assert!(ok && m.contains("status must be"), "{m}");
        bad["directions"] = json!([{"status": "honoured"}]);
        let (ok, m) = dispatch(&au, "verdict_submit", &bad);
        assert!(!ok && m.contains("directions"), "{m}");
        // Without directions: unchanged reply.
        let (ok, m) = dispatch(&au, "verdict_submit", &base);
        assert!(ok && m == "recorded", "{m}");
    }

    #[test]
    fn unauthorized_s2_calls_refused() {
        let (_h, ex) = ctx_for("experimenter", "e0001");
        for t in ["ideas_list", "idea_propose", "plan_diff_propose", "verdict_submit", "profile_show", "tombstones_list"] {
            let (ok, m) = dispatch(&ex, t, &json!({}));
            assert!(!ok && m.contains("not available to role"), "{t}: {m}");
        }
        let (_h, st) = ctx_for("strategist", "");
        let (ok, m) = dispatch(&st, "verdict_submit", &json!({}));
        assert!(!ok && m.contains("not available"), "{m}");
        let (_h, au) = ctx_for("auditor", "e0001");
        for t in ["idea_propose", "plan_diff_propose", "profile_show", "kaggle_read", "experiment_submit"] {
            let (ok, m) = dispatch(&au, t, &json!({}));
            assert!(!ok && m.contains("not available"), "{t}: {m}");
        }
    }

    #[test]
    fn plan_diff_validation_and_store() {
        let (_h, st) = ctx_for("strategist", "");
        let good = json!({
            "bet": "Switch to gradient boosting with target encoding on tickets",
            "champion_family": "gbdt",
            "kill_criterion": "no gain >= 0.003 after 3 experiments",
            "review_at": "2026-12-05",
            "rationale": "Linear models plateaued at 0.80",
            "expected_gain": "+0.01 holdout accuracy",
            "evidence": ["e0003", "e0005 plateau"]
        });
        for (key, bad, needle) in [
            ("bet", json!("short"), "bet"),
            ("kill_criterion", json!("when it stops working"), "kill_criterion"),
            ("evidence", json!([]), "evidence"),
            ("evidence", json!(["", "x"]), "evidence"),
            ("rationale", json!(""), "rationale"),
            ("champion_family", json!(null), "champion_family"),
            ("review_at", json!("soon"), "review_at"),
        ] {
            let mut a = good.clone();
            a[key] = bad;
            let (ok, m) = dispatch(&st, "plan_diff_propose", &a);
            assert!(!ok && m.contains(needle), "{key}: {m}");
        }
        assert!(st.plan_diff.lock().unwrap().is_none());
        let (ok, m) = dispatch(&st, "plan_diff_propose", &good);
        assert!(ok && m.contains("6 h veto"), "{m}");
        let d = st.plan_diff.lock().unwrap().clone().unwrap();
        assert_eq!(d.proposed.champion_family, "gbdt");
        assert_eq!(d.proposed.review_at.as_deref(), Some("2026-12-05"));
        assert_eq!(d.evidence.len(), 2);
        // a second call replaces
        let mut g2 = good.clone();
        g2["champion_family"] = json!("nn");
        assert!(dispatch(&st, "plan_diff_propose", &g2).0);
        assert_eq!(st.plan_diff.lock().unwrap().clone().unwrap().proposed.champion_family, "nn");
    }

    #[test]
    fn verdict_validation_and_store() {
        let (_h, au) = ctx_for("auditor", "e0004");
        let good = json!({"verdict": "flag", "leakage": "suspected", "claims_ok": false, "notes": "n".repeat(3000),
            "tombstone": {"claim": "ticket prefix helps", "reason": "e0004 shows none"},
            "ideas": [{"text": "x", "mechanism": "m", "test": "t"}]});
        for (key, bad, needle) in [
            ("verdict", json!("maybe"), "verdict"),
            ("leakage", json!("lots"), "leakage"),
            ("claims_ok", json!("yes"), "claims_ok"),
            ("notes", json!(5), "notes"),
            ("tombstone", json!({"claim": "x"}), "tombstone"),
            ("ideas", json!([{}, {}, {}, {}, {}, {}]), "ideas"),
            ("ideas", json!([{"mechanism": "no text"}]), "ideas[0]"),
        ] {
            let mut a = good.clone();
            a[key] = bad;
            let (ok, m) = dispatch(&au, "verdict_submit", &a);
            assert!(!ok && m.contains(needle), "{key}: {m}");
        }
        let mut a = good.clone();
        a.as_object_mut().unwrap().remove("claims_ok");
        assert!(!dispatch(&au, "verdict_submit", &a).0);
        assert!(au.verdict.lock().unwrap().is_none());
        let (ok, m) = dispatch(&au, "verdict_submit", &good);
        assert!(ok && m == "recorded", "{m}");
        let v = au.verdict.lock().unwrap().clone().unwrap();
        assert_eq!(v.exp, "e0004");
        assert_eq!(v.verdict, VerdictKind::Flag);
        assert_eq!(v.leakage, Leakage::Suspected);
        assert!(!v.claims_ok);
        assert_eq!(v.notes.chars().count(), 2000);
        assert_eq!(v.tombstone.unwrap().claim, "ticket prefix helps");
        assert_eq!(v.ideas.len(), 1);
        // no active experiment
        let (_h2, au2) = ctx_for("auditor", "");
        let (ok, m) = dispatch(&au2, "verdict_submit", &good);
        assert!(!ok && m.contains("no experiment"), "{m}");
    }

    #[test]
    fn idea_propose_validation() {
        let (_h, st) = ctx_for("strategist", "");
        for (a, needle) in [
            (json!({}), "ideas"),
            (json!({"ideas": []}), "1..=8"),
            (json!({"ideas": vec![json!({"text": "t"}); 9]}), "1..=8"),
            (json!({"ideas": [{"mechanism": "m"}]}), "ideas[0]"),
            (json!({"ideas": "x"}), "array"),
            (json!({"ideas": [{"text": "t", "priority": 9}]}), "priority"),
            (json!({"ideas": [{"text": "t", "parent": "../x"}]}), "parent"),
            (json!({"ideas": [{"text": "t", "parent": "e0009"}]}), "no solution.py"),
        ] {
            let (ok, m) = dispatch(&st, "idea_propose", &a);
            assert!(!ok && m.contains(needle), "{a}: {m}");
        }
        assert!(st.proposed.lock().unwrap().is_empty());
    }

    #[test]
    fn idea_propose_calls_ideas_module() {
        let (_h, st) = ctx_for("strategist", "");
        let (ok, m) = dispatch(&st, "idea_propose", &json!({"ideas": [{"text": "try catboost with ticket features", "mechanism": "native categoricals", "test": "holdout +0.005 over e0001"}]}));
        // Soft-fail while ideas.rs is a stub; otherwise accepted or refused with a reason.
        assert!(m.starts_with("idea 1: "), "{m}");
        if ok {
            assert!(m.contains("accepted i"), "{m}");
            assert_eq!(st.proposed.lock().unwrap().len(), 1);
        } else {
            assert!(m.contains("refused") || m.contains("error"), "{m}");
        }
    }

    #[test]
    fn ideas_lists_and_profile() {
        let (_h, st) = ctx_for("strategist", "");
        let (ok, m) = dispatch(&st, "ideas_list", &json!({"status": "bogus"}));
        assert!(!ok && m.contains("status"), "{m}");
        let (ok, _) = dispatch(&st, "ideas_list", &json!({"limit": "x"}));
        assert!(!ok);
        // Stubbed or real: never an uncaught panic.
        let (ok, m) = dispatch(&st, "ideas_list", &json!({}));
        assert!(ok || m.starts_with("internal error"), "{m}");
        let (ok, m) = dispatch(&st, "tombstones_list", &json!({}));
        assert!(ok || m.starts_with("internal error"), "{m}");

        let (ok, m) = dispatch(&st, "profile_show", &json!({}));
        assert!(!ok && m.contains("no data profile"), "{m}");
        let rows: Vec<Value> = (0..400).map(|i| json!({"col": format!("c{i}"), "missing": 0.1})).collect();
        std::fs::write(st.ws.split_dir().join("profile.json"), json!({"cols": rows}).to_string()).unwrap();
        *st.calls.lock().unwrap() = CallLog::default();
        let (ok, m) = dispatch(&st, "profile_show", &json!({}));
        assert!(ok && m.len() < 4200 && m.ends_with("…[truncated]"), "{}", m.len());
        std::fs::write(st.ws.split_dir().join("profile.json"), r#"{"n": 891}"#).unwrap();
        *st.calls.lock().unwrap() = CallLog::default();
        assert_eq!(dispatch(&st, "profile_show", &json!({})), (true, r#"{"n":891}"#.to_string()));
    }

    #[test]
    fn kaggle_read_arg_validation() {
        assert_eq!(parse_kaggle_read(&json!({"kind": "topics"})), Ok(KRead::Topics { sort: "hot".into(), page: 1 }));
        assert_eq!(parse_kaggle_read(&json!({"kind": "topic", "id": 6240})), Ok(KRead::Topic { id: 6240 }));
        assert_eq!(parse_kaggle_read(&json!({"kind": "leaderboard", "n": 500})), Ok(KRead::Leaderboard { n: 50 }));
        assert_eq!(parse_kaggle_read(&json!({"kind": "pages", "name": "rules"})), Ok(KRead::Pages { name: Some("rules".into()) }));
        assert!(matches!(parse_kaggle_read(&json!({"kind": "kernel", "ref": "a/b-c"})), Ok(KRead::Kernel { .. })));
        for bad in [
            json!({}),
            json!({"kind": "delete"}),
            json!({"kind": "topics", "sort": "weird"}),
            json!({"kind": "topics", "page": 0}),
            json!({"kind": "topic"}),
            json!({"kind": "topic", "id": "abc"}),
            json!({"kind": "pages", "name": "../x"}),
            json!({"kind": "kernels", "sort": "hot"}),
            json!({"kind": "kernel", "ref": "no-slash"}),
            json!({"kind": "kernel", "ref": "../a/b"}),
            json!({"kind": "kernel", "ref": "-x/y"}),
            json!({"kind": "search"}),
            json!({"kind": "search", "query": "--public"}),
            json!({"kind": "search", "query": "x", "type": "model"}),
        ] {
            assert!(parse_kaggle_read(&bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn kaggle_read_via_socket_validates_and_refuses() {
        let (_h, st) = ctx_for("strategist", "");
        let (ok, m) = dispatch_async(Arc::new(st), "kaggle_read".into(), json!({"kind": "topic"})).await;
        assert!(!ok && m.contains("'id'"), "{m}");
        let (_h, au) = ctx_for("auditor", "e0001");
        let (ok, m) = dispatch_async(Arc::new(au), "kaggle_read".into(), json!({"kind": "topics"})).await;
        assert!(!ok && m.contains("not available"), "{m}");
    }

    // ---- token efficiency: read cache, budgets, dedup, hooks, facts ----

    #[tokio::test]
    async fn read_cache_hit_miss_digest_and_failed_ref() {
        let (_h, st) = ctx_for("strategist", "");
        let ws = st.ws.clone();
        let code = format!("import pandas as pd\n{}", "x = 1\n".repeat(3000));
        crate::corpus::record_code(&ws, "alice/wcg-nb", &code, "votes").unwrap();
        let st = Arc::new(st);
        // Miss: served from the harness corpus (no network), stored in intel/reads, paginated.
        let (ok, m) = dispatch_async(st.clone(), "kaggle_read".into(), json!({"kind": "kernel", "ref": "alice/wcg-nb"})).await;
        assert!(ok && m.starts_with("[part 1 of ") && m.contains("import pandas") && m.chars().count() <= MAX_TOOL_OUTPUT, "{}", &m[..200]);
        assert!(crate::reads::get(&ws, "kernel", "alice/wcg-nb").is_some());
        // Identical repeat in the same run: pointer to the earlier call.
        let (ok, m) = dispatch_async(st.clone(), "kaggle_read".into(), json!({"kind": "kernel", "ref": "alice/wcg-nb"})).await;
        assert!(ok && m.starts_with("(same as call #1 above: kaggle_read"), "{m}");
        let (ok, m) = dispatch_async(st.clone(), "kaggle_read".into(), json!({"kind": "kernel", "ref": "alice/wcg-nb", "part": 2})).await;
        assert!(ok && m.starts_with("[part 2 of "), "{}", &m[..100]);
        // A later run: the stored digest plus notes, unless full=true.
        assert!(dispatch(&st, "read_note", &json!({"ref": "alice/wcg-nb", "verdict": "adopt", "note": "family groups by surname+ticket"})).0);
        let (_h2, st2) = ctx_for("strategist", "");
        let st2 = Arc::new(ServerCtx::new(ws.clone(), st2.comp.clone(), "strategist", ""));
        let (ok, m) = dispatch_async(st2.clone(), "kaggle_read".into(), json!({"kind": "kernel", "ref": "alice/wcg-nb"})).await;
        assert!(ok && m.starts_with("[already read: kernel alice/wcg-nb") && m.contains("adopt: family groups") && m.len() < 2400, "{m}");
        let (ok, m) = dispatch_async(st2.clone(), "kaggle_read".into(), json!({"kind": "kernel", "ref": "alice/wcg-nb", "full": true})).await;
        assert!(ok && m.starts_with("[part 1 of "), "{}", &m[..100]);
        // Failed refs are refused for 24 h with the earlier error, without a network call.
        crate::reads::record_failure(&ws, "kernel|bob/gone", "pull produced no source file", chrono::Utc::now()).unwrap();
        let (ok, m) = dispatch_async(st2.clone(), "kaggle_read".into(), json!({"kind": "kernel", "ref": "bob/gone"})).await;
        assert!(!ok && m.contains("refused") && m.contains("pull produced no source file"), "{m}");
        // read_note validation.
        let (ok, m) = dispatch(&st2, "read_note", &json!({"ref": "carol/never-read", "verdict": "reject", "note": "x"}));
        assert!(!ok && m.contains("no cached read"), "{m}");
        // The strategist brief lists the read with its note.
        assert!(crate::reads::brief_section(&ws, 5).contains("kernel alice/wcg-nb"));
    }

    #[test]
    fn budgets_soft_notice_and_hard_refusal() {
        let (_h, au) = ctx_for("auditor", "e0001");
        for i in 1..=7 {
            store::save_json(&au.ws.cards_dir().join(format!("e000{i}.json")), &json!({"exp": format!("e000{i}")})).unwrap();
        }
        let mut notes = 0;
        for i in 1..=6 {
            let (ok, m) = dispatch(&au, "result_card", &json!({"exp": format!("e000{i}")}));
            assert!(ok, "{m}");
            if m.contains("[budget: ") {
                notes += 1;
            }
        }
        assert_eq!(notes, 5, "soft notice from the 2nd read (the median) on");
        let (ok, m) = dispatch(&au, "result_card", &json!({"exp": "e0007"}));
        assert!(!ok && m.contains("budget exhausted: 6 reads"), "{m}");
        // Write tools are never budgeted or deduplicated.
        let (ok, _) = dispatch(&au, "verdict_submit", &json!({"verdict": "pass", "leakage": "none", "claims_ok": true, "notes": "n"}));
        assert!(ok);
        assert_eq!(budgets_left(&au), vec![("reads".to_string(), -1)]);
    }

    #[test]
    fn identical_calls_point_to_the_earlier_result() {
        let (_h, st) = ctx_for("strategist", "");
        let (ok, a) = dispatch(&st, "tombstones_list", &json!({}));
        assert!(ok && a.starts_with("tombstones"), "{a}");
        let (ok, b) = dispatch(&st, "tombstones_list", &json!({}));
        assert!(ok && b.starts_with("(same as call #1 above: tombstones_list {}"), "{b}");
        // A changed result is returned in full.
        crate::ideas::add_tombstone(&st.ws, "ticket prefix helps", "e0004 shows none", vec![], "auditor").unwrap();
        let (ok, c) = dispatch(&st, "tombstones_list", &json!({}));
        assert!(ok && c.contains("ticket prefix helps"), "{c}");
        // After a clear or compaction (hook_reset) the earlier result may be gone: in full again.
        let (_, d) = dispatch(&st, "tombstones_list", &json!({}));
        assert!(d.starts_with("(same as call"), "{d}");
        dispatch(&st, "hook_reset", &json!({"session_id": "s"}));
        let (ok, e) = dispatch(&st, "tombstones_list", &json!({}));
        assert!(ok && e.contains("ticket prefix helps"), "{e}");
        assert!(paginate(&"line\n".repeat(5000), 1, 7000).starts_with("[part 1 of 4; call again with part=2"));
        assert_eq!(paginate("short", 1, 7000), "short");
    }

    #[test]
    fn pretool_denies_heavy_local_checks() {
        let (_h, ex) = ctx_for("experimenter", "e0008");
        let bash = |c: &str| hook_pretool(&ex, &json!({"session_id": "s9", "tool_name": "Bash", "tool_input": {"command": c}}));
        for c in [
            "$HK_PY _sample/run_local.py e0008/solution.py --task invsqrt --mode full",
            "$HK_PY _sample/run_local.py e0008/solution.py --mode=full --workers 1",
            "cd /w && python3 _sample/run_local.py e0008/solution.py --full",
            "$HK_PY _sample/run_local.py e0008/solution.py --task invsqrt --mode smoke --workers 4",
            "nohup $HK_PY _sample/run_local.py e0008/solution.py --workers=2 &",
        ] {
            let d = bash(c);
            assert_eq!(d["decision"], "deny", "{c}");
            assert!(d["reason"].as_str().unwrap().contains("smoke-only and use 1 worker"), "{d}");
        }
        for c in ["$HK_PY _sample/run_local.py e0008/solution.py --task invsqrt --mode smoke --workers 1", "python3 other.py --mode full --workers 8"] {
            assert_eq!(bash(c)["decision"], "allow", "{c}");
        }
    }

    #[test]
    fn pretool_rereads_and_loops() {
        let (_h, ex) = ctx_for("experimenter", "e0007");
        std::fs::create_dir_all(ex.ws.exp_dir("e0007")).unwrap();
        std::fs::write(ex.ws.exp_dir("e0007").join("solution.py"), "a = 1\n").unwrap();
        let read = |sha: &str| hook_pretool(&ex, &json!({"session_id": "s1", "tool_name": "Read", "tool_input": {"file_path": "/w/e0006/solution.py"}, "sha": sha}));
        assert_eq!(read("aaaa")["decision"], "allow");
        let d = read("aaaa");
        assert_eq!(d["decision"], "deny");
        assert!(d["reason"].as_str().unwrap().contains("already in your context (sha aaaa"), "{d}");
        assert_eq!(read("bbbb")["decision"], "allow", "a changed file may be read again");
        // Another session (a fresh restart) has its own state.
        assert_eq!(hook_pretool(&ex, &json!({"session_id": "s2", "tool_name": "Read", "tool_input": {"file_path": "/w/e0006/solution.py"}, "sha": "bbbb"}))["decision"], "allow");
        // A partial read of another range is a different read.
        assert_eq!(hook_pretool(&ex, &json!({"session_id": "s1", "tool_name": "Read", "tool_input": {"file_path": "/w/e0006/solution.py", "offset": 50}, "sha": "bbbb"}))["decision"], "allow");

        let bash = || hook_pretool(&ex, &json!({"session_id": "s1", "tool_name": "Bash", "tool_input": {"command": "python3  _sample/run_local.py e0007/solution.py ;"}}));
        assert_eq!(bash()["decision"], "allow");
        assert_eq!(bash()["decision"], "allow");
        let n = bash();
        assert_eq!(n["decision"], "note");
        assert!(n["reason"].as_str().unwrap().contains("already ran 2 times"), "{n}");
        let d = bash();
        assert_eq!(d["decision"], "deny");
        assert!(d["reason"].as_str().unwrap().starts_with("loop detected: bash `python3 _sample/run_local.py e0007/solution.py`"), "{d}");
        assert!(ex.loop_detected.lock().unwrap().as_deref().unwrap().starts_with("bash `python3"));
        // After an edit to the experiment's files the same command is not a loop.
        std::fs::write(ex.ws.exp_dir("e0007").join("solution.py"), "a = 2\n").unwrap();
        assert_eq!(bash()["decision"], "allow");
        // Paper/web reads: note from the 2nd, refused after 6.
        let web = || hook_pretool(&ex, &json!({"session_id": "s1", "tool_name": "WebFetch", "tool_input": {"url": "https://arxiv.org/abs/1"}}));
        let ds: Vec<String> = (0..7).map(|_| web()["decision"].as_str().unwrap().to_string()).collect();
        assert_eq!(ds, ["allow", "note", "note", "note", "note", "note", "deny"]);
        // Through the dispatcher (internal tool, any role).
        let (ok, t) = dispatch(&ex, "hook_pretool", &json!({"session_id": "s9", "tool_name": "Glob", "tool_input": {}}));
        assert!(ok && t.contains("allow"), "{t}");
        let (ok, _) = dispatch(&ex, "hook_reset", &json!({"session_id": "s1"}));
        assert!(ok);
        assert_eq!(read("bbbb")["decision"], "allow", "reads forgotten after a compaction reset");
        // ... but never the guards: the web budget and loop counters survive a reset.
        assert_eq!(web()["decision"], "deny", "web budget kept");
        std::fs::write(ex.ws.exp_dir("e0007").join("solution.py"), "a = 1\n").unwrap();
        let after: Vec<String> = (0..1).map(|_| bash()["decision"].as_str().unwrap().to_string()).collect();
        assert_eq!(after, ["deny"], "the bash loop count on these files survived the reset");
    }

    #[test]
    fn posttool_error_signature_loop() {
        let (_h, ex) = ctx_for("experimenter", "e0007");
        store::save_json(&ex.ws.comp_json(), &comp()).unwrap();
        let post = || dispatch(&ex, "hook_posttool", &json!({"session_id": "s1", "tool_name": "Bash", "response": "Traceback (most recent call last):\nKeyError: 'Title_3'"}));
        let r: Vec<String> = (0..4).map(|_| post().1).collect();
        assert!(r[0].starts_with("GOAL:") && !r[1].contains("Note:"), "{r:?}");
        assert!(r[2].contains("the same error `KeyError: 'Title_N'` has now occurred 3 times"), "{}", r[2]);
        assert!(r[3].contains("LOOP:"), "{}", r[3]);
        assert_eq!(ex.loop_detected.lock().unwrap().as_deref(), Some("error `KeyError: 'Title_N'`"));
    }

    #[test]
    fn verdict_facts_are_verified() {
        let (_h, au) = ctx_for("auditor", "e0005");
        std::fs::write(au.ws.cards_dir().join("e0005.json"), r#"{"exp":"e0005","holdout":0.8435754189944135,"reports":[{"cv_wcg":0.8174157303370787,"cv_gender":0.7893258426966292}]}"#).unwrap();
        let v = json!({"verdict": "pass", "leakage": "none", "claims_ok": true, "notes": "n", "facts": [
            {"kind": "cv", "key": "wcg_vs_gender_cv", "claim": "WCG beats gender by +0.028 CV", "value": 0.028, "evidence": [{"exp": "e0005", "key": "cv_wcg"}, {"exp": "e0005", "key": "cv_gender"}]},
            {"kind": "metric", "claim": "holdout 0.90", "value": 0.90, "evidence": [{"exp": "e0005", "key": "holdout"}]}
        ]});
        let (ok, m) = dispatch(&au, "verdict_submit", &v);
        assert!(ok && m.starts_with("recorded\nfact 1: accepted f0001") && m.contains("fact 2: rejected: value 0.9 does not appear"), "{m}");
        assert_eq!(au.facts_accepted.lock().unwrap().as_slice(), ["f0001"]);
        let mut bad = v.clone();
        bad["facts"] = json!(vec![json!({}); 6]);
        let (ok, m) = dispatch(&au, "verdict_submit", &bad);
        assert!(!ok && m.contains("at most 5"), "{m}");
    }

    // ---- real read-only Kaggle (cargo test -p harnessd -- --ignored kaggle_read) ----

    async fn real(args: Value) -> String {
        let (_h, mut st) = ctx_for("strategist", "");
        st.comp.competition = "titanic".into();
        let (ok, m) = dispatch_async(Arc::new(st), "kaggle_read".into(), args).await;
        assert!(ok, "{m}");
        m
    }

    #[tokio::test]
    #[ignore]
    async fn kaggle_read_real_topics_and_topic() {
        let m = real(json!({"kind": "topics", "sort": "top"})).await;
        assert!(m.contains("id | title | votes"), "{m}");
        assert!(m.lines().count() > 3, "{m}");
        let m = real(json!({"kind": "topics", "sort": "recent", "page": 2})).await;
        assert!(m.lines().count() > 3, "{m}");
        let m = real(json!({"kind": "topic", "id": 6240})).await;
        assert!(m.starts_with("topic 6240 | Rolling Leaderboards"), "{m}");
        assert!(m.contains("---") && !m.contains("<p>") && m.len() <= 8300, "{}", m.len());
    }

    #[tokio::test]
    #[ignore]
    async fn kaggle_read_real_pages_leaderboard() {
        let m = real(json!({"kind": "pages"})).await;
        assert!(m.contains("titanic") && m.to_lowercase().contains("rules") && m.to_lowercase().contains("evaluation"), "{m}");
        let m = real(json!({"kind": "pages", "name": "Evaluation"})).await;
        assert!(m.to_lowercase().contains("accuracy"), "wrong competition? {m}");
        let m = real(json!({"kind": "leaderboard", "n": 5})).await;
        assert!(m.lines().count() == 6, "{m}");
    }

    #[tokio::test]
    #[ignore]
    async fn kaggle_read_real_kernels_and_pull() {
        let m = real(json!({"kind": "kernels", "sort": "voteCount"})).await;
        assert!(m.contains("alexisbcook/titanic-tutorial"), "{m}");
        let m = real(json!({"kind": "kernel", "ref": "alexisbcook/titanic-tutorial"})).await;
        assert!(m.contains("import pandas") && m.contains("# --- cell 1 ---") && m.len() <= 12400, "{m}");
        assert!(!m.contains("\"outputs\""), "{m}");
        // cached second call returns the same text
        assert_eq!(real(json!({"kind": "kernel", "ref": "alexisbcook/titanic-tutorial"})).await, m);
        let m = real(json!({"kind": "search", "query": "titanic feature engineering"})).await;
        assert!(m.contains("discussion"), "{m}");
    }
}
