//! `hk`: the Kaggle harness CLI (M1 thin slice). See docs/m1-thin-slice.md.

mod accept;
mod fallback;
mod leakscan;
mod selfaudit;
#[cfg(test)]
mod testenv;
mod analyze;
mod toolib;
mod adaptive;
mod pressure;
mod logfile;
mod presence;
mod retention;
mod events;
#[cfg(test)]
mod safety_tests;
mod bank;
mod blend;
mod carrier;
mod context;
mod daemon;
mod engine;
mod exec;
mod agent;
mod notify;
mod slackcmd;
mod slackfmt;
mod slackout;
mod slackrt;
mod socket;
mod digest;
mod usage;
mod gitsync;
mod ideas;
mod limits;
mod kernel;
mod isolate;
mod prior_work;
mod vault;
mod reseed;
mod lbtrust;
mod famkey;
mod drift;
mod signal;
mod polish;
mod adapter;
mod discussions;
mod kjobs;
mod sessions;
mod cv;
mod gpu;
mod package;
mod lanes;
mod lint;
mod mcp;
mod model;
mod objective;
mod objstep;
mod ops;
mod py;
mod paths;
mod provenance;
mod colab;
mod concurrency;
mod colab_job;
mod public_track;
mod corpus;
mod nbinputs;
mod transfer;
mod xdata;
mod family;
mod twins;
mod refit;
mod rescore;
mod server;
mod stages;
mod expstop;
mod step;
mod store;
mod streaks;
mod wire;
mod cards;
mod charge;
mod checks;
mod checkpoint;
mod facts;
mod hklib;
mod reads;
mod research;
mod roles;
mod tokens;
// hk serve (docs/serve-kickoff.md part A)
mod api;
mod ctl;
mod doctor;
mod sdnotify;
mod serve;
mod service;
mod kickoff;
// hk new: kickoff (docs/serve-kickoff.md part B)
mod directions;
mod metrics;
mod onboard;

use anyhow::Result;
use clap::{Parser, Subcommand};

/// "<git sha>[-dirty] <UTC build time>" (build.rs), shown in `hello` (G13).
pub fn build_id() -> String {
    format!("{} {}", env!("HK_GIT_SHA"), env!("HK_BUILD_TIME"))
}
use model::*;
use paths::Ws;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "hk", version, about = "Kaggle harness: keeps autonomous Claude workers on the real goal")]
struct Cli {
    /// Run against an isolated instance (G50): unit `hk-<name>.service`, harness home
    /// `~/.local/share/kaggle-harness-<name>`, socket `$XDG_RUNTIME_DIR/hk-<name>/`. Same as
    /// `HK_INSTANCE=<name>`.
    #[arg(long, global = true)]
    instance: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Competition workspaces.
    Comp {
        #[command(subcommand)]
        cmd: CompCmd,
    },
    /// Kick off a competition: your goals, onboarding facts, a short interview, then approval.
    New {
        /// Competition URL or slug, e.g. https://www.kaggle.com/competitions/titanic.
        target: String,
        /// Workspace slug (default: from the competition).
        #[arg(long)]
        slug: Option<String>,
        /// Your goals and directions (otherwise read from stdin; a blank line ends it).
        #[arg(long)]
        text: Option<String>,
        /// Scripted run (tests): a JSON file with text, per-round answers and whether to approve.
        #[arg(long, hide = true)]
        answers: Option<PathBuf>,
    },
    /// Your directions for a competition: list, add, retire, edit (enforced by the harness).
    Directions {
        slug: String,
        #[command(subcommand)]
        cmd: Option<DirectionsCmd>,
    },
    /// Run the harness-owned split kernel (holdout, folds, local sample).
    Split { slug: String },
    /// Run one experiment: worker → lint → smoke → full → score → ledger.
    Step {
        slug: String,
        /// The idea to test.
        #[arg(long)]
        idea: String,
        /// Build on this experiment's solution.
        #[arg(long)]
        parent: Option<String>,
        /// exact_objective: the experiment's target task (overrides the idea's).
        #[arg(long)]
        task: Option<String>,
        /// Run even though the competition is paused.
        #[arg(long)]
        force: bool,
    },
    /// Re-run an existing solution unchanged (no worker) as a new experiment.
    Rerun {
        slug: String,
        exp: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        force: bool,
    },
    /// Adopt your own re-run on Kaggle of an experiment's full kernel (after you stopped it
    /// there and it was recorded as failed): a new experiment tracks and scores that run.
    Adopt {
        slug: String,
        exp: String,
    },
    /// Run the autonomous loop (strategist → experiments → auditor), or one iteration with --once.
    Run {
        slug: String,
        #[arg(long)]
        once: bool,
        /// Run even though the competition is paused.
        #[arg(long)]
        force: bool,
    },
    /// Finish experiments interrupted by a restart (pending kernels, Running ideas).
    Reconcile {
        slug: String,
        #[arg(long)]
        force: bool,
    },
    /// Add your own idea to the queue (reserved share, 48 h deadline).
    Idea {
        slug: String,
        text: String,
        /// Build on this experiment.
        #[arg(long)]
        parent: Option<String>,
        #[arg(long, default_value_t = 2)]
        priority: u8,
    },
    /// List ideas (queued and running; --all for every idea).
    Ideas {
        slug: String,
        #[arg(long)]
        all: bool,
    },
    /// List tombstones (falsified paths).
    Tombstones { slug: String },
    /// Run the strategist now.
    Strategist {
        slug: String,
        #[arg(long, default_value = "manual run")]
        reason: String,
        #[arg(long)]
        diverge: bool,
        #[arg(long)]
        force: bool,
    },
    /// Audit a scored experiment now.
    Audit {
        slug: String,
        exp: String,
        #[arg(long)]
        force: bool,
    },
    /// Show the ledger, newest first.
    Ledger {
        slug: String,
        #[arg(short, default_value_t = 20)]
        n: usize,
    },
    /// Show Kaggle jobs, newest first.
    Jobs {
        slug: String,
        #[arg(short, default_value_t = 20)]
        n: usize,
    },
    /// Human gates.
    Gate {
        #[command(subcommand)]
        cmd: GateCmd,
    },
    /// Open a gate to submit an experiment's predictions as an LB probe.
    Submit { slug: String, exp: String },
    /// Fetch the public LB score of an earlier submission.
    Lb { slug: String, exp: String },
    /// Refresh the frontier (top-3 public LB).
    Frontier { slug: String },
    /// Local compute limits for agent workers (enforced by cgroups; agents can't change them).
    Limits {
        #[command(subcommand)]
        cmd: LimitsCmd,
    },
    /// Git: link a competition to its GitHub repo, push, show status.
    Git {
        #[command(subcommand)]
        cmd: GitCmd,
    },
    /// Slack: set up the bot, send a test message.
    Slack {
        #[command(subcommand)]
        cmd: SlackCmd,
    },
    /// Claude usage pacing (how much of your Claude limits the harness may use).
    Usage {
        #[command(subcommand)]
        cmd: UsageCmd,
    },
    /// Task-tiered model routing (off by default; docs/token-efficiency.md "Tiered routing").
    Tiers {
        #[command(subcommand)]
        cmd: TiersCmd,
    },
    /// The Colab compute lane (docs/colab.md): status, on/off, rates, sweep.
    Colab {
        #[command(subcommand)]
        cmd: ColabCmd,
    },
    /// Print (or --send to Slack) the daily digest of a competition.
    Digest {
        slug: String,
        #[arg(long)]
        send: bool,
    },
    /// exact_objective competitions: per-task bank, verification, public artifacts, probes.
    Objective {
        #[command(subcommand)]
        cmd: ObjectiveCmd,
    },
    /// Reuse earlier work on a competition without resuming it (opt-in).
    PriorWork {
        #[command(subcommand)]
        cmd: PriorWorkCmd,
    },
    /// Competition adapters for non-tabular competitions (docs/adaptive-validation.md).
    Adapter {
        #[command(subcommand)]
        cmd: AdapterCmd,
    },
    /// The harness's Python 3.13 (kickmix needs it; workers get it as $HK_PY).
    Py {
        #[command(subcommand)]
        cmd: PyCmd,
    },
    /// Show Kaggle GPU/TPU quota.
    Quota,
    /// docs/mechanics.md: GPU ledger and pacing, Kaggle sessions, lanes, CV changes, packages.
    Mech {
        #[command(subcommand)]
        cmd: MechCmd,
    },
    /// Research lane: `hk research <slug>` reports runs, tokens, ideas, experiments, hit rate and
    /// accepted Δ for research versus other sources (and lane on vs off).
    #[command(args_conflicts_with_subcommands = true)]
    Research {
        #[command(subcommand)]
        cmd: Option<ResearchCmd>,
        slug: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Token telemetry per role: cost per scored experiment/promotion, cache share, wasted calls,
    /// and spend vs score gain (per dollar and per weighted token) by role, idea family and model.
    Tokens {
        slug: Option<String>,
        /// One spend-and-gain line per competition instead.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
        /// Save this report as the regression baseline.
        #[arg(long)]
        save_baseline: bool,
        /// Fail if cost/experiment rose > 20% or the cache share fell > 5 points vs the baseline.
        #[arg(long)]
        check: bool,
    },
    /// Debugging aids.
    Debug {
        #[command(subcommand)]
        cmd: DebugCmd,
    },
    /// Run the supervisor in the foreground (the systemd unit runs this; normally `hk start`).
    Serve {
        /// Start paused: the control socket and reads only, nothing dispatched until released.
        #[arg(long)]
        hold: bool,
    },
    /// Serve the control-socket protocol from a recorded fixture (app development; read-only).
    MockServe {
        /// A fixture directory (from `hk mock-record`).
        #[arg(long)]
        fixture: PathBuf,
        /// Socket path (default $XDG_RUNTIME_DIR/hk/mock.sock).
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Replay speed (2 = twice as fast).
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// Restart the replay when it ends.
        #[arg(long = "loop")]
        looped: bool,
    },
    /// (dev) Record a mock-serve fixture from a workspace.
    #[command(hide = true)]
    MockRecord {
        #[arg(long)]
        slug: String,
        #[arg(long)]
        out: PathBuf,
        /// The harness home to read (default $HK_HOME).
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Start the supervisor service. It never starts on its own; it stays up until `hk stop`.
    Start,
    /// Stop the supervisor service and every worker it started.
    Stop,
    /// The systemd user unit (never enabled): install, uninstall, status, logs, upgrade.
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
    /// Check what the supervisor needs: claude version pin and login, bwrap, Kaggle, gh, Python 3.13.
    Doctor {
        /// Accept the installed claude version as the new pin.
        #[arg(long)]
        repin: bool,
    },
    /// (internal) alerts from the systemd units.
    #[command(hide = true)]
    Alert {
        #[arg(long)]
        supervisor_failed: bool,
        #[arg(long)]
        stop_post: bool,
    },
    /// (internal) stdio MCP server for a worker.
    #[command(hide = true)]
    Mcp {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        role: String,
    },
    /// Which agent loop a role runs on: `own` (the harness's, docs/own-loop.md) or `claude`.
    #[command(hide = true)]
    Engine {
        role: String,
        /// own | claude | code-on | code-off | clear-on | clear-off
        engine: String,
    },
    /// (internal) A worker's tool server, run inside its jail (own loop).
    #[command(hide = true)]
    ExecServer,
    /// (internal) The own loop's MCP bridge inside claude's jail: forwards tool calls to the harness.
    #[command(hide = true)]
    ToolBridge {
        #[arg(long)]
        socket: PathBuf,
    },
    /// (internal) Claude Code hook entry point.
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        cmd: HookCmd,
    },
}

#[derive(Subcommand)]
enum DirectionsCmd {
    List,
    /// Add a direction (your words, kept verbatim).
    Add {
        text: String,
        /// constraint | avoid | idea | preference (default: classified by the model).
        #[arg(long)]
        class: Option<String>,
    },
    Retire { id: String },
    Edit {
        id: String,
        text: String,
        #[arg(long)]
        class: Option<String>,
    },
}

#[derive(Subcommand)]
enum CompCmd {
    /// Create a workspace and draft the objective contract (opens the mission gate).
    New {
        slug: String,
        /// Kaggle competition ref, e.g. "titanic".
        #[arg(long)]
        competition: String,
        /// holdout (default) | exact_objective
        #[arg(long, default_value = "holdout")]
        scorer: String,
        /// exact_objective: the harness evaluator to pin (e.g. quantum).
        #[arg(long)]
        evaluator: Option<String>,
        /// exact_objective: the official metric kernel (its docker image is pinned).
        #[arg(long)]
        metric_kernel: Option<String>,
        /// exact_objective: copy the desktop data mirror from this directory instead of downloading.
        #[arg(long)]
        mirror_from: Option<PathBuf>,
        #[arg(long)]
        no_mirror: bool,
        #[arg(long)]
        build_lanes: Option<u32>,
        /// Required for the holdout scorer.
        #[arg(long)]
        metric: Option<String>,
        #[arg(long, value_parser = parse_direction)]
        direction: Option<Direction>,
        #[arg(long, value_parser = parse_task)]
        task: Option<Task>,
        #[arg(long)]
        id_col: Option<String>,
        /// Comma-separated target column(s).
        #[arg(long)]
        target_cols: Option<String>,
        #[arg(long, default_value = "train.csv")]
        train_file: String,
        #[arg(long, default_value = "test.csv")]
        test_file: String,
        #[arg(long, default_value = "sample_submission.csv")]
        sample_submission: String,
        #[arg(long, default_value_t = 0.2)]
        holdout_frac: f64,
        #[arg(long, default_value_t = 5)]
        folds: u32,
        #[arg(long, default_value_t = 42)]
        seed: u64,
        #[arg(long, default_value_t = 2000)]
        smoke_rows: u32,
        #[arg(long, default_value_t = 5)]
        daily_cap: u32,
        #[arg(long, default_value = "top-3 on the private leaderboard")]
        target: String,
        #[arg(long)]
        deadline: Option<String>,
        /// Entry (rules acceptance) deadline, RFC3339 or YYYY-MM-DD (UTC).
        #[arg(long)]
        entry_deadline: Option<String>,
        #[arg(long)]
        merger_deadline: Option<String>,
        /// Competition end; defaults to --deadline.
        #[arg(long)]
        final_deadline: Option<String>,
        /// ideas-only | ensemble-allowed (default: from the scorer).
        #[arg(long, value_parser = parse_public_code)]
        public_code: Option<PublicCodePolicy>,
        /// Never submit LB probes automatically.
        #[arg(long)]
        no_auto_lb_probe: bool,
        /// Daily submissions the harness never uses on its own.
        #[arg(long, default_value_t = 1)]
        submission_reserve: u32,
        #[arg(long, default_value_t = 2.0)]
        workspace_cap_gb: f64,
        /// The experimenter's model (default: the global role defaults, `hk-app` Settings › Models).
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        max_turns: Option<u32>,
    },
    /// Allow an external source (dataset, model, competition, kernel) for kernels.
    Allow {
        slug: String,
        #[arg(name = "ref")]
        reference: String,
        /// dataset | model | competition | kernel
        #[arg(long, value_parser = parse_source_kind)]
        kind: SourceKind,
        #[arg(long)]
        licence: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Goal block, counts and open gates.
    Status { slug: String },
    /// Pause the loop for this competition.
    Pause { slug: String },
    /// Resume the loop.
    Resume { slug: String },
    /// List workspaces.
    List,
    /// Set a contract value the pages didn't settle. Keys: public_share (the public LB's share
    /// of the test data, 0.2 or 20%; "none" clears it).
    Set { slug: String, key: String, value: String },
}

#[derive(clap::Args, Clone, Default)]
struct LimitArgs {
    /// CPU cores (hard quota, fractional allowed).
    #[arg(long)]
    cpus: Option<f64>,
    /// RAM in GB for the whole worker, no swap.
    #[arg(long)]
    memory_gb: Option<f64>,
    /// on | off
    #[arg(long)]
    gpu: Option<String>,
    /// VRAM cap in MiB, or "none".
    #[arg(long)]
    gpu_mem_mb: Option<String>,
    #[arg(long)]
    tasks: Option<u32>,
    #[arg(long)]
    work_disk_gb: Option<f64>,
    #[arg(long)]
    tmp_mb: Option<u64>,
}

impl LimitArgs {
    fn apply(&self, l: &mut limits::Limits) -> Result<()> {
        if let Some(v) = self.cpus { l.cpus = v; }
        if let Some(v) = self.memory_gb { l.memory_gb = v; }
        if let Some(v) = &self.gpu {
            l.gpu = match v.as_str() { "on" | "true" | "yes" => true, "off" | "false" | "no" => false, _ => anyhow::bail!("--gpu on|off") };
        }
        if let Some(v) = &self.gpu_mem_mb {
            l.gpu_mem_mb = if v == "none" { None } else { Some(v.parse()?) };
        }
        if let Some(v) = self.tasks { l.tasks = v; }
        if let Some(v) = self.work_disk_gb { l.work_disk_gb = v; }
        if let Some(v) = self.tmp_mb { l.tmp_mb = v; }
        Ok(())
    }
}

#[derive(Subcommand)]
enum GitCmd {
    /// Link to a private GitHub repo (owner/name or URL); the harness commits on branch `harness`.
    Link { slug: String, remote: String },
    /// Commit the current state and push now.
    Push { slug: String },
    /// Show the link, last push and recent harness commits.
    Status { slug: String },
}

#[derive(Subcommand)]
enum SlackCmd {
    /// Interactive setup (token prompt is hidden).
    Setup,
    /// Post a test message.
    Test,
    /// Poll Slack once: run any commands you sent and apply gate reactions.
    Poll,
    /// Open a harmless test gate in a competition and post it to Slack (react 👍 or 👎).
    PingGate { slug: String },
    /// Print the Slack app manifest for Socket Mode (paste it at api.slack.com/apps).
    Manifest,
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Install the binary (~/.local/lib/hk) and write hk.service + hk-alert.service (with
    /// `--instance e2e`: hk-e2e.service, its own home, HK_NO_SUBMIT=1). Never enables them.
    Install,
    /// Stop the service and remove the unit files (binaries stay).
    Uninstall,
    /// Unit state, loops, governors, Slack owner.
    Status,
    /// The service journal; with a slug only that competition's lines.
    Logs {
        slug: Option<String>,
        #[arg(short, long)]
        follow: bool,
        #[arg(short, default_value_t = 200)]
        n: usize,
    },
    /// Build hk and hk-app, install both, drain (10 min grace), restart the service.
    Upgrade {
        #[arg(long, default_value_t = 600)]
        grace_s: u64,
    },
    /// The service's own log file (~/.local/share/kaggle-harness/logs/hk.log, rotated).
    LogFile {
        #[arg(short, default_value_t = 200)]
        n: usize,
        #[arg(long)]
        grep: Option<String>,
    },
    /// Print this binary's build id (git sha and build time).
    BuildId,
}

#[derive(Subcommand)]
enum ColabCmd {
    /// This month's compute units, the balance and the harness VMs.
    Status,
    /// Let the harness use Colab (within colab.json's monthly cap).
    On,
    /// Stop using Colab (running jobs finish).
    Off,
    /// Set a machine's compute-unit rate per hour (e.g. `rate T4 1.96`, `rate cpu-hm 0.26`).
    Rate { key: String, cu_per_hour: f64 },
    /// Stop every harness-named VM whose job is missing or finished.
    Sweep,
    /// Release one VM by endpoint (for an unnamed VM the harness left behind).
    Release { endpoint: String },
    /// Clear the lane block after you checked the VM it names.
    Unblock,
    /// Run a 20-second job on a standard CPU VM through every phase (about 0.01 CU).
    Selftest,
}

#[derive(Subcommand)]
enum TiersCmd {
    /// Whether routing is on, and each tier's benchmark record.
    Status,
    /// Turn routing on. Refused unless at least one tier has a passing benchmark record
    /// (at least 10 pairs; lower 90% bound of tier − base at or above −0.005).
    Enable,
    /// Turn routing off (every run uses its role's model).
    Disable,
    /// Store a tier's benchmark record from a JSON file:
    /// `{"deltas": [tier − base per pair, direction-adjusted], "benches": [...], "base_model": "...", "tier_model": "..."}`.
    Record { tier: String, file: PathBuf },
}

#[derive(Subcommand)]
enum UsageCmd {
    /// Show the pacing config and the current decision.
    Show,
    /// Set the share of the seven-day window the harness may use and the five-hour cap.
    Set {
        #[arg(long)]
        seven_day_share: Option<f64>,
        #[arg(long)]
        five_hour_cap: Option<f64>,
    },
    /// Clear the overage stop (after turning extra usage off in your Claude account).
    ClearOverage,
}

#[derive(Subcommand)]
enum LimitsCmd {
    /// Show the default profile, time windows, and which one is active now.
    Show,
    /// Change the default profile.
    Set {
        #[command(flatten)]
        l: LimitArgs,
    },
    /// Window commands.
    Window {
        #[command(subcommand)]
        cmd: WindowCmd,
    },
    /// Prove the active limits hold on this machine (CPU burn and memory canaries).
    Test,
    /// Running worker scopes and their current usage.
    Status,
    /// The on-battery profile (AC adapter offline): set limits, --derived (half CPUs, no GPU), or --off.
    Battery {
        #[command(flatten)]
        l: LimitArgs,
        #[arg(long)]
        off: bool,
        #[arg(long)]
        derived: bool,
    },
}

#[derive(Subcommand)]
enum WindowCmd {
    /// Add or replace a time window (unset limits inherit the default profile).
    Add {
        name: String,
        /// Local time HH:MM.
        #[arg(long)]
        start: String,
        /// Local time HH:MM (may be earlier than start: crosses midnight).
        #[arg(long)]
        end: String,
        /// e.g. mon-fri, sat,sun, all.
        #[arg(long, default_value = "all")]
        days: String,
        #[command(flatten)]
        l: LimitArgs,
    },
    /// Remove a time window.
    Rm { name: String },
}

#[derive(Subcommand)]
enum PriorWorkCmd {
    /// Import earlier work on a competition (a folder, its git bundles, or a git link) and
    /// distil it into checked claims. Nothing is used until you approve them.
    Import { slug: String, source: String },
    /// Show the distilled claims.
    List { slug: String },
    /// Use the claims: briefs, family ordering and the 30% cap start; workers can read the copy.
    Approve { slug: String },
    /// Remove the imported work and its claims.
    Drop { slug: String },
}

#[derive(Subcommand)]
enum AdapterCmd {
    /// Draft or revise the competition adapter (an Opus run with Kaggle probes and self-tests).
    Draft {
        slug: String,
        /// Guidance for the author (e.g. "group by scaffold").
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Run the self-test of the current adapter.py in a Kaggle kernel.
    Selftest { slug: String },
    /// Open the approval gate (only after a passing self-test of this exact source).
    Gate { slug: String },
    /// Show the adapter's state: sha, pin, last self-test.
    Show { slug: String },
    /// Put a competition on the adapter path (before its first split; tabular competitions
    /// keep the built-in path).
    Enable { slug: String },
}

#[derive(Subcommand)]
enum ObjectiveCmd {
    /// Goal block, per-task champions and the overall score (computed now).
    Status { slug: String },
    /// The per-task bank (latest row per artifact).
    Bank {
        slug: String,
        #[arg(long)]
        task: Option<String>,
    },
    /// Run one experiment with a given solution (no worker): build kernel, verify, accept.
    Run {
        slug: String,
        #[arg(long)]
        task: String,
        #[arg(long)]
        solution: PathBuf,
        #[arg(long, default_value = "harness-run solution")]
        idea: String,
    },
    /// Finish an in-flight experiment (blocking).
    Finish { slug: String, exp: String },
    /// Ingest public artifacts: snapshot, re-verify per task, bank with attribution.
    Ingest {
        slug: String,
        /// Public notebook refs (default: the top --top by score in the corpus).
        #[arg(long = "ref")]
        refs: Vec<String>,
        #[arg(long, default_value_t = 5)]
        top: usize,
        #[arg(long = "task")]
        tasks: Vec<String>,
        /// Accepted for compatibility: ingest always runs in the Kaggle ingest kernel (local is light).
        #[arg(long, hide = true)]
        kaggle: bool,
    },
    /// Collect finished ingest kernels (blocking).
    IngestCollect { slug: String },
    /// Assemble a zip from the per-task champions and validate it (no submission).
    Assemble { slug: String },
    /// Open an LB probe gate (calibration first, then one-task deltas). Never submits by itself.
    Probe { slug: String },
    /// Build the desktop data mirror (no dqi.kmb).
    Mirror {
        slug: String,
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Check the competition data for changes now (data_sha drift).
    DriftCheck { slug: String },
    /// Re-verify the bank after a data change.
    Reverify { slug: String },
    /// The champion carrier (a private Kaggle dataset per workspace): its state; `--sync` makes
    /// it hold the current champions now (creates or versions the dataset; never public).
    Carrier {
        slug: String,
        #[arg(long)]
        sync: bool,
    },
}

#[derive(Subcommand)]
enum ResearchCmd {
    /// Questions and their status (open, answered, closed, expired) with the attribution chain.
    Questions { slug: String },
    /// Turn the research lane on for a competition (A/B: the report splits by lane on/off).
    On { slug: String },
    /// Turn the research lane off for a competition.
    Off { slug: String },
    /// Set the competition's domain for the priors library (tabular, llm, vision, timeseries, science, optimization, rl).
    Domain { slug: String, domain: String },
    /// The optional Semantic Scholar API key: `set` reads it from stdin; `clear`; `status`.
    Key { action: String },
    /// Run the researcher once now (dev): --trigger onboarding, or ask with --question.
    Run {
        slug: String,
        #[arg(long, default_value = "onboarding")]
        trigger: String,
        #[arg(long)]
        question: Option<String>,
    },
}

#[derive(Subcommand)]
enum PyCmd {
    /// Show the resolved interpreter and what the jail binds.
    Show,
    /// Create <hk_home>/py313 with numpy and scipy (copied from --from VENV, or pip).
    Setup {
        #[arg(long)]
        from: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum GateCmd {
    List {
        slug: String,
        #[arg(long)]
        all: bool,
    },
    Approve { slug: String, id: String },
    Reject { slug: String, id: String },
    /// Final-pick gate: submit EXP as-is or as its finished refit when you approve the gate
    /// (docs/mechanics.md §6). Submits nothing by itself.
    Choose {
        slug: String,
        id: String,
        exp: String,
        /// asis | refit
        choice: String,
    },
}

#[derive(Subcommand)]
enum DebugCmd {
    /// Print the exact system prompt, brief and command a worker would get.
    Context {
        slug: String,
        role: String,
        #[arg(long, default_value = "baseline: a simple, robust model")]
        idea: String,
        #[arg(long)]
        parent: Option<String>,
    },
}

#[derive(Subcommand)]
enum HookCmd {
    Goal {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        event: String,
    },
    /// PreToolUse: refuse re-reads of unchanged files and command loops.
    Pretool {
        #[arg(long)]
        socket: PathBuf,
    },
}

fn parse_direction(s: &str) -> Result<Direction, String> {
    match s {
        "max" => Ok(Direction::Max),
        "min" => Ok(Direction::Min),
        _ => Err("use max or min".into()),
    }
}

fn parse_public_code(s: &str) -> Result<PublicCodePolicy, String> {
    match s {
        "ideas-only" => Ok(PublicCodePolicy::IdeasOnly),
        "ensemble-allowed" => Ok(PublicCodePolicy::EnsembleAllowed),
        _ => Err("use ideas-only or ensemble-allowed".into()),
    }
}

fn parse_source_kind(s: &str) -> Result<SourceKind, String> {
    match s {
        "dataset" => Ok(SourceKind::Dataset),
        "model" => Ok(SourceKind::Model),
        "competition" => Ok(SourceKind::Competition),
        "kernel" => Ok(SourceKind::Kernel),
        _ => Err("use dataset, model, competition or kernel".into()),
    }
}

fn parse_task(s: &str) -> Result<Task, String> {
    match s {
        "binary" => Ok(Task::Binary),
        "multiclass" => Ok(Task::Multiclass),
        "regression" => Ok(Task::Regression),
        _ => Err("use binary, multiclass or regression".into()),
    }
}

/// `hk mech ...` (docs/mechanics.md).
#[derive(Subcommand)]
enum MechCmd {
    /// Kaggle GPU quota, the weekly ledger, billing multipliers.
    Gpu,
    /// Kaggle sessions held across every hk process (the cross-process governor).
    Sessions,
    /// Experiment lanes of a competition and its apply queue.
    Lanes { slug: String },
    /// Propose a CV change (opens a `cv_change` gate; it never auto-applies).
    Cv {
        slug: String,
        scheme: String,
        #[arg(long)]
        time_col: Option<String>,
        #[arg(long)]
        group_col: Option<String>,
        #[arg(long, default_value = "")]
        why: String,
    },
    /// Start the package job (code competitions) for an experiment or blend; the loop advances it.
    Package {
        slug: String,
        exp: String,
        /// Advance the job one step now (instead of waiting for the loop).
        #[arg(long)]
        step: bool,
    },
}

async fn mech_cmd(cmd: MechCmd) -> Result<()> {
    match cmd {
        MechCmd::Gpu => println!("{}", gpu::status_text(&kjobs::Kaggle::new()?).await?),
        MechCmd::Sessions => {
            let g = sessions::governor();
            let (gp, cp) = g.in_use();
            println!("sessions: GPU {gp}/{} (effective {}), CPU {cp}/{} (effective {})", g.gpu_cap, g.effective_cap(sessions::Kind::Gpu, chrono::Utc::now()), g.cpu_cap, g.effective_cap(sessions::Kind::Cpu, chrono::Utc::now()));
            for r in g.records() {
                println!("- {} {} {} (pid {}, until {})", r.kind.as_str(), r.comp, r.kref.as_deref().unwrap_or("(reservation)"), r.pid, r.expires.format("%m-%d %H:%M"));
            }
        }
        MechCmd::Lanes { slug } => {
            let ws = Ws::open(&slug)?;
            for l in lanes::all(&ws)?.into_iter().filter(|l| l.in_flight()) {
                println!("{} {:?} {} smoke={} full={} {}", l.exp, l.stage, l.kind, l.smoke.as_ref().map(|p| p.kref.as_str()).unwrap_or("-"), l.full.as_ref().map(|p| format!("{} ({})", p.kref, p.accel)).unwrap_or("-".into()), l.wait.as_deref().unwrap_or(""));
            }
            println!("apply queue: {}", lanes::queue(&ws)?.join(" "));
        }
        MechCmd::Cv { slug, scheme, time_col, group_col, why } => {
            let ws = Ws::open(&slug)?;
            let s = cv::Scheme::parse(&scheme).ok_or_else(|| anyhow::anyhow!("unknown scheme {scheme}"))?;
            let id = cv::propose_change(&ws, cv::CvSpec { scheme: s, time_col, group_col, why: why.clone(), ..Default::default() }, &why, "user")?;
            println!("opened gate {id}; approve with `hk gate approve {slug} {id}`");
        }
        MechCmd::Package { slug, exp, step } => {
            let ws = Ws::open(&slug)?;
            let comp = ops::load_comp(&ws)?;
            if package::active(&ws)?.iter().all(|j| j.exp != exp) {
                let j = package::start(&ws, &comp, &exp, "user")?;
                println!("package job for {} ({} member(s))", j.exp, j.members.len());
            }
            if step {
                let kg = kjobs::Kaggle::new()?;
                println!("{}", package::advance(&ws, &comp, &kg).await?.unwrap_or_else(|| "nothing to do yet".into()));
            }
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if let Some(i) = cli.instance.as_deref() {
        if i != "default" && !paths::valid_instance(i) {
            eprintln!("error: invalid instance name '{i}' (lowercase letters and digits, at most 20)");
            std::process::exit(2);
        }
        // Children (workers, hooks) and every path helper see it.
        std::env::set_var("HK_INSTANCE", i);
    }
    // Worker-side entry points (inside the jail) stay lean: no git/Slack wiring there.
    let worker_side = matches!(cli.cmd, Cmd::Mcp { .. } | Cmd::Hook { .. } | Cmd::ExecServer | Cmd::ToolBridge { .. });
    if !worker_side {
        wire::init();
    }
    let r = run(cli).await;
    if !worker_side {
        wire::flush().await;
    }
    if let Err(e) = r {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Comp { cmd } => match cmd {
            CompCmd::New {
                slug,
                competition,
                scorer,
                evaluator,
                metric_kernel,
                mirror_from,
                no_mirror,
                build_lanes,
                metric,
                direction,
                task,
                id_col,
                target_cols,
                train_file,
                test_file,
                sample_submission,
                holdout_frac,
                folds,
                seed,
                smoke_rows,
                daily_cap,
                target,
                deadline,
                entry_deadline,
                merger_deadline,
                final_deadline,
                public_code,
                no_auto_lb_probe,
                submission_reserve,
                workspace_cap_gb,
                model,
                effort,
                max_turns,
            } => {
                let objective_scorer = match scorer.as_str() {
                    "holdout" => false,
                    "exact_objective" | "exact-objective" => true,
                    other => anyhow::bail!("unsupported --scorer {other} (holdout | exact_objective)"),
                };
                if !objective_scorer && (metric.is_none() || direction.is_none() || task.is_none() || id_col.is_none() || target_cols.is_none()) {
                    anyhow::bail!("the holdout scorer needs --metric, --direction, --task, --id-col and --target-cols");
                }
                if objective_scorer && evaluator.is_none() {
                    anyhow::bail!("--scorer exact_objective needs --evaluator (e.g. quantum)");
                }
                let comp = Comp {
                    slug: slug.clone(),
                    competition,
                    metric: metric.unwrap_or_else(|| "geomean_ratio".into()),
                    direction: direction.unwrap_or(Direction::Max),
                    scorer: if objective_scorer { ScorerType::ExactObjective } else { ScorerType::Holdout },
                    task: task.unwrap_or(Task::Regression),
                    id_col: id_col.unwrap_or_default(),
                    target_cols: target_cols.unwrap_or_default().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
                    train_file,
                    test_file,
                    sample_submission,
                    holdout_frac,
                    n_folds: folds,
                    seed,
                    smoke_rows,
                    daily_submission_cap: daily_cap,
                    target,
                    deadline,
                    out_of_scope: vec![],
                    roles: cli_roles(model, effort, max_turns)?,
                    approved: false,
                    autonomy: Autonomy { auto_lb_probe: !no_auto_lb_probe, submission_reserve, max_probes_per_day: None, reserve_opens_utc_hour: None },
                    entry_deadline,
                    merger_deadline,
                    final_deadline,
                    workspace_cap_gb,
                    allowed_sources: vec![],
                    public_code_policy: public_code,
                    objective: None,
                    ..Comp::default()
                };
                let ws = ops::comp_new(comp)?;
                if objective_scorer {
                    let kg = kjobs::Kaggle::new().ok();
                    let ev = evaluator.unwrap_or_default();
                    // The quantum evaluator is derived from this metric kernel; its image is pinned.
                    let default_metric = (ev == "quantum").then(|| "metric/google-quantum-ai-metric".to_string());
                    let ob = objective::Onboard {
                        evaluator: ev,
                        metric_kernel: metric_kernel.or(default_metric),
                        mirror_from,
                        no_mirror,
                        build_lanes,
                    };
                    for n in objective::onboard(&ws, kg.as_ref(), &ob).await? {
                        println!("  {n}");
                    }
                }
                println!("created {}\nreview {} then `hk gate list {slug}`", ws.root.display(), ws.mission_md().display());
            }
            CompCmd::Allow { slug, reference, kind, licence, note } => ops::allow_source(&Ws::open(&slug)?, AllowedSource { reference, kind, licence, note })?,
            CompCmd::Status { slug } => ops::status(&Ws::open(&slug)?)?,
            CompCmd::Pause { slug } => {
                ops::set_paused(&Ws::open(&slug)?, true)?;
                // The service owns the running agents: its rescan stops the loop and evicts them now.
                poke_supervisor().await;
            }
            CompCmd::Resume { slug } => {
                ops::set_paused(&Ws::open(&slug)?, false)?;
                poke_supervisor().await;
            }
            CompCmd::Set { slug, key, value } => {
                let ws = Ws::open(&slug)?;
                let mut comp = ops::load_comp(&ws)?;
                match key.as_str() {
                    "public_share" => {
                        comp.public_share = lbtrust::parse_share(&value)?;
                    }
                    other => anyhow::bail!("unknown key '{other}' (settable: public_share)"),
                }
                store::save_json(&ws.comp_json(), &comp)?;
                ops::event(&ws, "comp_set", serde_json::json!({"key": key, "value": value}))?;
                println!("{slug}: {key} = {value}");
            }
            CompCmd::List => {
                let dir = paths::hk_home().join("comps");
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for e in rd.flatten() {
                        println!("{}", e.file_name().to_string_lossy());
                    }
                }
            }
        },
        Cmd::New { target, slug, text, answers } => {
            kickoff::cli_new(&target, slug, text, answers).await?;
            poke_supervisor().await;
        }
        Cmd::Directions { slug, cmd } => {
            let (method, params) = match cmd.unwrap_or(DirectionsCmd::List) {
                DirectionsCmd::List => ("directions.list", serde_json::json!({"slug": slug})),
                DirectionsCmd::Add { text, class } => ("directions.add", serde_json::json!({"slug": slug, "text": text, "class": class, "source": "cli"})),
                DirectionsCmd::Retire { id } => ("directions.retire", serde_json::json!({"slug": slug, "id": id})),
                DirectionsCmd::Edit { id, text, class } => ("directions.edit", serde_json::json!({"slug": slug, "id": id, "text": text, "class": class})),
            };
            let params = {
                let mut p = params;
                if p.get("class").map(|c| c.is_null()).unwrap_or(false) {
                    p.as_object_mut().unwrap().remove("class");
                }
                p
            };
            let v = kickoff::rpc(method, params).await?;
            poke_supervisor().await;
            if method == "directions.list" {
                let ds: Vec<UserDirection> = serde_json::from_value(v["directions"].clone())?;
                println!("{}", directions::render(&ds));
                let ws = Ws::open(&slug)?;
                let n = directions::escalate_stale(&ws)?;
                if n > 0 {
                    println!("{n} stale preference(s) escalated");
                }
            } else {
                let d: UserDirection = serde_json::from_value(v["direction"].clone())?;
                println!("{}", directions::render(&[d]));
            }
        }
        Cmd::Split { slug } => step::split(&Ws::open(&slug)?).await?,
        Cmd::Step { slug, idea, parent, task, force } => {
            let ws = Ws::open(&slug)?;
            ops::refuse_if_paused(&ws, force)?;
            let row = step::step_idea_task(&ws, &idea, parent.as_deref(), None, task.as_deref()).await?.row;
            println!(
                "{} {:?} holdout {}{}",
                row.exp,
                row.status,
                row.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()),
                row.failure.as_deref().map(|f| format!("\n  failure: {f}")).unwrap_or_default()
            );
        }
        Cmd::Rerun { slug, exp, reason, force } => {
            let ws = Ws::open(&slug)?;
            ops::refuse_if_paused(&ws, force)?;
            if let Some(nb) = step::rerun_gpu_notebook(&ws, &exp) {
                let id = step::queue_rerun(&ws, &exp, &reason, None)?;
                println!("{exp} reproduces the GPU notebook {nb}: queued idea {id}; the daemon runs it on a GPU (this command runs on CPU only)");
                return Ok(());
            }
            let row = step::rerun(&ws, &exp, &reason).await?;
            println!("{} {:?} holdout {}", row.exp, row.status, row.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()));
        }
        Cmd::Adopt { slug, exp } => {
            let ws = Ws::open(&slug)?;
            let e = crate::lanes::adopt(&ws, &crate::kjobs::Kaggle::new()?, &exp).await?;
            println!("{e}: tracks your re-run of {exp}'s kernel; the daemon scores it like any run");
        }
        Cmd::Run { slug, once, force } => {
            let ws = Ws::open(&slug)?;
            ops::refuse_if_paused(&ws, force)?;
            let bg = tokio::spawn(wire::background(slug.clone()));
            let r = daemon::run(&ws, once).await;
            bg.abort();
            r?
        }
        Cmd::Reconcile { slug, force } => {
            let ws = Ws::open(&slug)?;
            ops::refuse_if_paused(&ws, force)?;
            daemon::reconcile_cmd(&ws).await?
        }
        Cmd::Idea { slug, text, parent, priority } => {
            let ws = Ws::open(&slug)?;
            let draft = IdeaDraft { text, parent, priority: Some(priority), ..Default::default() };
            match ideas::add(&ws, draft, IdeaSource::User)? {
                Ok(i) => println!(
                    "added {} (deadline {}){}",
                    i.id,
                    i.deadline.map(|d| d.format("%m-%d %H:%M UTC").to_string()).unwrap_or_default(),
                    i.reason.map(|r| format!("\n  {r}")).unwrap_or_default()
                ),
                Err(r) => println!("refused: {}\n  {}", r.reason, r.evidence.join("\n  ")),
            }
        }
        Cmd::Ideas { slug, all } => ops::ideas_print(&Ws::open(&slug)?, all)?,
        Cmd::Tombstones { slug } => ops::tombstones_print(&Ws::open(&slug)?)?,
        Cmd::Strategist { slug, reason, diverge, force } => {
            let ws = Ws::open(&slug)?;
            ops::refuse_if_paused(&ws, force)?;
            daemon::run_strategist(&ws, &reason, diverge).await?;
        }
        Cmd::Audit { slug, exp, force } => {
            let ws = Ws::open(&slug)?;
            ops::refuse_if_paused(&ws, force)?;
            let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
            let row = rows.into_iter().rev().find(|r| r.exp == exp).ok_or_else(|| anyhow::anyhow!("{exp} not in ledger"))?;
            daemon::run_auditor(&ws, &row).await?;
        }
        Cmd::Ledger { slug, n } => ops::ledger(&Ws::open(&slug)?, n)?,
        Cmd::Jobs { slug, n } => ops::jobs(&Ws::open(&slug)?, n)?,
        Cmd::Gate { cmd } => match cmd {
            GateCmd::List { slug, all } => ops::gate_list(&Ws::open(&slug)?, all)?,
            GateCmd::Approve { slug, id } => {
                let ws = Ws::open(&slug)?;
                ops::gate_decide(&ws, &id, true).await?;
                api::gates::record_via(&ws, &id, "via cli", "approved");
                poke_supervisor().await;
            }
            GateCmd::Reject { slug, id } => {
                let ws = Ws::open(&slug)?;
                ops::gate_decide(&ws, &id, false).await?;
                api::gates::record_via(&ws, &id, "via cli", "rejected");
            }
            GateCmd::Choose { slug, id, exp, choice } => {
                ops::set_final_choice(&Ws::open(&slug)?, &id, &exp, &choice)?;
                println!("{id}: {exp} will be submitted {} when you approve the gate (`hk gate approve {slug} {id}`)", if choice == "refit" { "as its refit" } else { "as-is" });
            }
        },
        Cmd::Submit { slug, exp } => {
            let ws = Ws::open(&slug)?;
            let id = ops::submit_request(&ws, &exp)?;
            println!("opened gate {id}. Approve with `hk gate approve {slug} {id}`");
        }
        Cmd::Lb { slug, exp } => ops::lb_fetch(&Ws::open(&slug)?, &exp).await?,
        Cmd::Frontier { slug } => ops::frontier(&Ws::open(&slug)?).await?,
        Cmd::Limits { cmd } => limits_cmd(cmd).await?,
        Cmd::Git { cmd } => match cmd {
            GitCmd::Link { slug, remote } => println!("{}", gitsync::link(&Ws::open(&slug)?, &remote).await?),
            GitCmd::Push { slug } => {
                let ws = Ws::open(&slug)?;
                if let Some(sha) = gitsync::commit(&ws, "manual sync", &[]).await? {
                    println!("committed {}", &sha[..sha.len().min(10)]);
                }
                println!("{}", gitsync::push(&ws, "manual").await?);
            }
            GitCmd::Status { slug } => {
                let ws = Ws::open(&slug)?;
                match gitsync::load(&ws)? {
                    None => println!("not linked (`hk git link {slug} <owner/name>`)"),
                    Some(c) => {
                        println!("remote {} branch {} prefix {}/ (push every {} min)", c.remote, c.branch, c.prefix, c.push_every_min);
                        let rows: Vec<serde_json::Value> = store::read_jsonl(&ws.root.join("commits.jsonl"))?;
                        for r in rows.iter().rev().take(10) {
                            println!("  {} {}", r["sha"].as_str().unwrap_or("").get(..10).unwrap_or(""), r["message"].as_str().unwrap_or(""));
                        }
                    }
                }
            }
        },
        Cmd::Slack { cmd } => match cmd {
            SlackCmd::Setup => notify::setup_interactive().await?,
            SlackCmd::PingGate { slug } => {
                let ws = Ws::open(&slug)?;
                let id = ops::open_gate(&ws, "ping", "Test gate: react 👍 or 👎, or tap a button (does nothing)", serde_json::json!({}))?;
                println!("opened {id}; it is posted to Slack via the event queue");
            }
            SlackCmd::Poll => {
                println!("handled {} input(s)", slackrt::poll_once_cli().await?);
            }
            SlackCmd::Manifest => print!("{}", notify::manifest()),
            SlackCmd::Test => {
                anyhow::ensure!(notify::configured(), "Slack is not set up: run `hk slack setup`");
                let c = notify::Client::load().expect("configured");
                let mode = if c.cfg.socket_ready() { "Socket Mode" } else { "polling (no app token yet)" };
                let m = slackfmt::Msg::new(None, slackfmt::Level::Post, "Test message from the Kaggle harness").ctx(format!("{mode} · {}", slackfmt::when(chrono::Utc::now())));
                c.post_msg(&m, None).await?;
                println!("sent");
            }
        },
        Cmd::Colab { cmd } => {
            let save = |c: &colab::ColabCfg| crate::store::save_json(&colab::cfg_path(), c);
            match cmd {
                ColabCmd::Status => println!("{}", colab_job::status_text().await),
                ColabCmd::On => {
                    let mut c = colab::load_cfg();
                    c.enabled = true;
                    save(&c)?;
                    println!("Colab lane on (cap {:.0} CU/month, keeps {:.0} CU for you; auto: {})", c.monthly_cap_cu, c.user_reserve_cu, c.auto.join(", "));
                }
                ColabCmd::Off => {
                    let mut c = colab::load_cfg();
                    c.enabled = false;
                    save(&c)?;
                    println!("Colab lane off");
                }
                ColabCmd::Rate { key, cu_per_hour } => {
                    if !(0.0..=100.0).contains(&cu_per_hour) {
                        anyhow::bail!("a rate between 0 and 100 CU/h");
                    }
                    let mut c = colab::load_cfg();
                    c.rates.insert(key.clone(), cu_per_hour);
                    save(&c)?;
                    println!("{key}: {cu_per_hour} CU/h");
                }
                ColabCmd::Sweep => println!("stopped: {:?}", colab_job::sweep().await?),
                ColabCmd::Release { endpoint } => {
                    colab_job::release_endpoint(&endpoint).await?;
                    println!("released {endpoint}");
                }
                ColabCmd::Selftest => println!("{}", colab_job::selftest().await?),
                ColabCmd::Unblock => {
                    let _ = std::fs::remove_file(colab_job::blocked_path());
                    println!("Colab lane unblocked");
                }
            }
        }
        Cmd::Tiers { cmd } => {
            let home = paths::hk_home();
            match cmd {
                TiersCmd::Status => println!("{}", roles::tiers_status_in(&home)),
                TiersCmd::Enable => println!("{}", roles::tiers_enable_in(&home)?),
                TiersCmd::Disable => {
                    roles::tiers_disable_in(&home)?;
                    println!("tiered routing off: every run uses its role's model");
                }
                TiersCmd::Record { tier, file } => {
                    let b: roles::TierBench = serde_json::from_str(&std::fs::read_to_string(&file)?)?;
                    println!("{}", roles::tiers_record_in(&home, &tier, b)?);
                }
            }
        }
        Cmd::Usage { cmd } => match cmd {
            UsageCmd::Show => {
                let cfg = usage::load_cfg()?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
                let mut seen = None;
                for s in std::fs::read_dir(paths::hk_home().join("comps")).into_iter().flatten().flatten() {
                    if let Ok(ws) = Ws::open(&s.file_name().to_string_lossy()) {
                        if let Ok(st) = context::load_state(&ws) {
                            if let Some(rl) = st.last_rate {
                                seen = Some(rl);
                            }
                        }
                    }
                }
                if let Some(r) = usage::load_reading() {
                    println!("account-wide reading {} ({})", r.ts.format("%Y-%m-%d %H:%M UTC"), r.source);
                    seen = Some(r.rate);
                }
                match seen {
                    Some(rl) => println!("{}", usage::describe(&usage::Windows::from_rate_limit(&rl), &cfg, chrono::Utc::now())),
                    None => println!("no usage reading yet (it arrives with the first worker run)"),
                }
                if let Some(o) = usage::overage_stopped() {
                    println!("OVERAGE STOP since {}: nothing is dispatched (`hk usage clear-overage`)", o["ts"].as_str().unwrap_or("?"));
                }
            }
            UsageCmd::ClearOverage => {
                if usage::clear_overage_stop()? {
                    println!("overage stop cleared; dispatch resumes on the next tick");
                    poke_supervisor().await;
                } else {
                    println!("no overage stop");
                }
            }
            UsageCmd::Set { seven_day_share, five_hour_cap } => {
                let mut cfg = usage::load_cfg()?;
                if let Some(v) = seven_day_share { cfg.seven_day_share = v; }
                if let Some(v) = five_hour_cap { cfg.five_hour_cap = v; }
                usage::save_cfg(&cfg)?;
                println!("saved");
            }
        },
        Cmd::Digest { slug, send } => {
            let ws = Ws::open(&slug)?;
            let text = digest::build(&ws)?;
            if send {
                let c = notify::Client::load().ok_or_else(|| anyhow::anyhow!("Slack is not set up: run `hk slack setup`"))?;
                c.post_msg(&digest::build_msg(&ws, chrono::Utc::now())?, None).await?;
                digest::mark_sent(&ws)?;
                println!("sent");
            } else {
                println!("{text}");
            }
        }
        Cmd::Objective { cmd } => objective_cmd(cmd).await?,
        Cmd::Adapter { cmd } => adapter_cmd(cmd).await?,
        Cmd::PriorWork { cmd } => prior_work_cmd(cmd).await?,
        Cmd::Py { cmd } => match cmd {
            PyCmd::Show => match py::resolve() {
                Some(p) => {
                    println!("HK_PY = {}", p.python.display());
                    for (s, d) in p.binds {
                        println!("  ro-bind {} -> {}", s.display(), d.display());
                    }
                }
                None => println!("no CPython 3.13 found (`uv python install 3.13`, then `hk py setup`)"),
            },
            PyCmd::Setup { from } => println!("{}", py::setup(from.as_deref())?),
        },
        Cmd::Quota => {
            let q = kjobs::Kaggle::new()?.quota().await?;
            println!("{}", serde_json::to_string_pretty(&q)?);
        }
        Cmd::Mech { cmd } => mech_cmd(cmd).await?,
        Cmd::Debug { cmd } => match cmd {
            DebugCmd::Context { slug, role, idea, parent } => {
                anyhow::ensure!(role == "experimenter", "S1 has only the experimenter role");
                let ws = Ws::open(&slug)?;
                let comp = ops::load_comp(&ws)?;
                let exp = "e9999";
                let brief = context::experimenter_brief(&ws, &comp, exp, &idea, parent.as_deref())?;
                let sock = paths::runtime_dir().join(format!("{slug}-{exp}.sock"));
                let spec = step::worker_spec(&ws, &comp, exp, brief.clone(), &sock, 0)?;
                let (prog, args) = engine::build_command(&spec, "<session-uuid>");
                println!("===== SYSTEM PROMPT =====\n{}\n===== BRIEF =====\n{brief}\n===== COMMAND =====\n{prog} {}", spec.system_prompt, args.join(" "));
                println!("===== TOKENS (rough) ===== ~{}", (spec.system_prompt.len() + brief.len()) / 4);
            }
        },
        // HK_SERVE_HOLD=1 (`systemctl --user set-environment`) starts the unit paused.
        Cmd::Serve { hold } => serve::main_cli(hold || std::env::var("HK_SERVE_HOLD").map(|v| v == "1").unwrap_or(false)).await?,
        Cmd::MockServe { fixture, socket, speed, looped } => api::mock::main_cli(fixture, socket, speed, looped).await?,
        Cmd::MockRecord { slug, out, from } => println!("{}", api::mock::record(&from.unwrap_or_else(paths::hk_home), &slug, &out)?),
        Cmd::Start => service::start().await?,
        Cmd::Stop => service::stop().await?,
        Cmd::Service { cmd } => match cmd {
            ServiceCmd::Install => service::install().await?,
            ServiceCmd::Uninstall => service::uninstall().await?,
            ServiceCmd::Status => service::status().await?,
            ServiceCmd::Logs { slug, follow, n } => service::logs(slug, follow, n).await?,
            ServiceCmd::Upgrade { grace_s } => service::upgrade(grace_s).await?,
            ServiceCmd::LogFile { n, grep } => {
                for l in logfile::tail(&paths::hk_home(), n, grep.as_deref()) {
                    println!("{l}");
                }
            }
            ServiceCmd::BuildId => println!("{}", build_id()),
        },
        Cmd::Doctor { repin } => {
            let home = paths::hk_home();
            let need_py = serve::discover(&home, chrono::Utc::now()).iter().filter(|(_, a)| **a == serve::Activity::Active).any(|(s, _)| Ws::open(s).ok().and_then(|ws| ops::load_comp(&ws).ok()).map(|c| c.scorer == ScorerType::ExactObjective).unwrap_or(false));
            let mut env = doctor::DoctorEnv::real(home, need_py);
            env.repin = repin;
            let checks = doctor::run(&env).await;
            println!("{}", doctor::render(&checks));
            if checks.iter().any(|c| c.level == doctor::Lvl::Fail) {
                anyhow::bail!("doctor: some checks failed");
            }
        }
        Cmd::Alert { supervisor_failed, stop_post } => {
            if supervisor_failed {
                service::alert_failed().await?;
            }
            if stop_post {
                service::alert_stop_post().await?;
            }
        }
        Cmd::Mcp { socket, role } => mcp::mcp_main(socket, role).await?,
        Cmd::ExecServer => exec::serve_stdio()?,
        Cmd::ToolBridge { socket } => mcp::bridge_main(socket).await?,
        Cmd::Engine { role, engine } => {
            agent::set_engine(&role, &engine)?;
            println!("{role}: {engine} loop from the next run");
        }
        Cmd::Hook { cmd } => match cmd {
            HookCmd::Goal { socket, event } => mcp::hook_main(socket, event).await?,
            HookCmd::Pretool { socket } => mcp::pretool_main(socket).await?,
        },
        Cmd::Research { cmd, slug, json } => research_cmd(cmd, slug, json).await?,
        Cmd::Tokens { slug, all, json, save_baseline, check } => {
            let home = paths::hk_home();
            if all {
                let mut reps = vec![];
                for s in slackcmd::slugs(&home) {
                    let ws = Ws::open(&s)?;
                    let runs = tokens::collect(&ws)?.runs;
                    reps.push(charge::report(&ws, &home, &runs)?);
                }
                if json {
                    println!("{}", serde_json::to_string_pretty(&reps)?);
                } else {
                    println!("{}", charge::render_all(&reps));
                }
                return Ok(());
            }
            let slug = slug.ok_or_else(|| anyhow::anyhow!("usage: hk tokens <slug> (or --all)"))?;
            let ws = Ws::open(&slug)?;
            let rep = tokens::collect(&ws)?;
            let spend = charge::report(&ws, &home, &rep.runs)?;
            if json {
                // The token report as before, with the spend report added under "spend".
                let mut v = serde_json::to_value(&rep)?;
                v["spend"] = serde_json::to_value(&spend)?;
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                println!("{}\n\n{}", tokens::render(&rep), charge::render(&spend));
            }
            if save_baseline {
                let b = tokens::baseline_of(&rep).ok_or_else(|| anyhow::anyhow!("no scored experiments: nothing to baseline"))?;
                store::save_json(&tokens::baseline_path(&ws), &b)?;
                println!("baseline saved: ${:.3}/scored exp, cache share {:.1}%", b.cost_per_scored, b.cache_share * 100.0);
            }
            if check {
                let b: tokens::Baseline = store::load_json(&tokens::baseline_path(&ws))?;
                if let Err(v) = tokens::check_regression(&rep, &b) {
                    anyhow::bail!("token regression: {}", v.join("; "));
                }
                println!("token check ok against the baseline");
            }
        }
    }
    Ok(())
}


async fn research_cmd(cmd: Option<ResearchCmd>, slug: Option<String>, json: bool) -> Result<()> {
    match cmd {
        None => {
            let slug = slug.ok_or_else(|| anyhow::anyhow!("usage: hk research <slug> (or a subcommand)"))?;
            let ws = Ws::open(&slug)?;
            let r = research::report(&ws);
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!("{}", research::render_report(&slug, &r));
            }
        }
        Some(ResearchCmd::Questions { slug }) => {
            let ws = Ws::open(&slug)?;
            let qs = research::memory::questions(&ws);
            if qs.is_empty() {
                println!("no research questions");
            }
            for q in qs {
                println!("{} [{} {}] hook {} empties {} runs {}{}\n  {}", q.id, q.trigger, q.status, q.hook, q.empties, q.runs, q.kill_by.map(|k| format!(" kill by {}", k.format("%Y-%m-%d %H:%M"))).unwrap_or_default(), q.question);
                if !q.outcome.is_empty() {
                    println!("  outcome: {}", q.outcome.join(", "));
                }
            }
        }
        Some(ResearchCmd::On { slug }) => {
            research::lane::set_enabled(&Ws::open(&slug)?, true)?;
            println!("research lane on for {slug}");
        }
        Some(ResearchCmd::Off { slug }) => {
            research::lane::set_enabled(&Ws::open(&slug)?, false)?;
            println!("research lane off for {slug}");
        }
        Some(ResearchCmd::Domain { slug, domain }) => {
            if !research::priors::DOMAINS.contains(&domain.as_str()) {
                anyhow::bail!("domain must be one of {}", research::priors::DOMAINS.join(", "));
            }
            let ws = Ws::open(&slug)?;
            let mut ls = research::lane::load(&ws);
            ls.domain = Some(domain.clone());
            research::lane::save(&ws, &ls)?;
            println!("{slug}: research domain {domain}");
        }
        Some(ResearchCmd::Key { action }) => {
            let p = research::net::s2_key_path();
            match action.as_str() {
                "set" => {
                    let mut k = String::new();
                    std::io::stdin().read_line(&mut k)?;
                    let k = k.trim();
                    if k.len() < 20 || k.contains(char::is_whitespace) {
                        anyhow::bail!("that does not look like a Semantic Scholar API key");
                    }
                    paths::ensure_dir(p.parent().unwrap())?;
                    use std::io::Write;
                    use std::os::unix::fs::OpenOptionsExt;
                    let tmp = p.with_extension("tmp");
                    let _ = std::fs::remove_file(&tmp);
                    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
                    f.write_all(k.as_bytes())?;
                    drop(f);
                    std::fs::rename(&tmp, &p)?;
                    println!("Semantic Scholar key saved (fingerprint {})", &store::sha256_hex(k.as_bytes())[..8]);
                }
                "clear" => {
                    let _ = std::fs::remove_file(&p);
                    println!("Semantic Scholar key removed: searches use the shared unauthenticated pool");
                }
                "status" => match research::net::s2_key() {
                    Some(k) => println!("Semantic Scholar key set (fingerprint {})", &store::sha256_hex(k.as_bytes())[..8]),
                    None => println!("no Semantic Scholar key: the shared unauthenticated pool (1 request per 4 s, often busy)"),
                },
                other => anyhow::bail!("unknown action '{other}': set | clear | status"),
            }
        }
        Some(ResearchCmd::Run { slug, trigger, question }) => {
            let ws = Ws::open(&slug)?;
            let comp = ops::load_comp(&ws)?;
            let phase = context::load_state(&ws)?.deadline_phase.unwrap_or_else(|| "explore".into());
            if let Err(why) = research::lane::can_run(&ws, &phase, &trigger) {
                anyhow::bail!("research budget: {why}");
            }
            let q = match trigger.as_str() {
                "onboarding" => {
                    let mut ls = research::lane::load(&ws);
                    let domain = research::priors::domain_of(&comp, ls.domain.as_deref());
                    ls.onboarded = true;
                    research::lane::save(&ws, &ls)?;
                    research::memory::new_question(&ws, &format!("Onboarding priors for this {domain} competition: which recurring winning techniques and past podium writeups apply to our data, metric and compute?"), "plan", None, "onboarding")?
                }
                "ask" => {
                    let text = question.ok_or_else(|| anyhow::anyhow!("--question is required for --trigger ask"))?;
                    research::memory::new_question(&ws, &text, "plan", Some(chrono::Utc::now() + chrono::Duration::days(3)), "ask")?
                }
                other => anyhow::bail!("--trigger must be onboarding or ask (got {other})"),
            };
            let rec = research::lane::run_researcher(&ws, &comp, &q).await?;
            println!("{}", serde_json::to_string_pretty(&rec)?);
        }
    }
    Ok(())
}

async fn objective_cmd(cmd: ObjectiveCmd) -> Result<()> {
    let open = |slug: &str| -> Result<(Ws, Comp)> {
        let ws = Ws::open(slug)?;
        let comp = ops::load_comp(&ws)?;
        anyhow::ensure!(objective::is_objective(&comp), "{slug} is not an exact_objective competition");
        Ok((ws, comp))
    };
    match cmd {
        ObjectiveCmd::Status { slug } => {
            let (ws, comp) = open(&slug)?;
            println!("{}", objective::goal_block(&ws, &comp)?);
            let fl = objstep::in_flight(&ws)?;
            println!("in flight: {}", if fl.is_empty() { "none".to_string() } else { fl.iter().map(|m| format!("{} {} ({})", m.exp, m.obj.as_ref().map(|o| o.task.as_str()).unwrap_or(""), m.obj.as_ref().map(|o| o.stage.as_str()).unwrap_or(""))).collect::<Vec<_>>().join(", ") });
        }
        ObjectiveCmd::Bank { slug, task } => {
            let (ws, comp) = open(&slug)?;
            let champs = objective::champions(&ws)?;
            for r in objective::bank_latest(&ws)?.into_iter().filter(|r| task.as_ref().map(|t| *t == r.task).unwrap_or(true)) {
                let c = champs.get(&r.task).map(|c| c.sha256 == r.sha256).unwrap_or(false);
                let reference = comp.objective.as_ref().unwrap().reference_costs.get(&r.task).copied().unwrap_or(f64::NAN);
                println!(
                    "{} {:<9} {} cost {:.6e} ratio {:>9.4} worst {} salts {}/{} {:?} {} {}",
                    if c { "C" } else { " " },
                    r.task,
                    &r.sha256[..12],
                    r.cost_score,
                    reference / r.cost_score,
                    r.cost_audit_worst.map(|w| format!("{w:.6e}")).unwrap_or("-".into()),
                    r.salts_passed,
                    r.salts_total,
                    r.status,
                    r.source.label(),
                    r.licence
                );
            }
            let (s, _) = objective::overall(&ws, &comp)?;
            println!("overall (computed now): {s:.5}");
        }
        ObjectiveCmd::Run { slug, task, solution, idea } => {
            let (ws, comp) = open(&slug)?;
            let kg = kjobs::Kaggle::new()?;
            let src = std::fs::read_to_string(&solution)?;
            let t0 = std::time::Instant::now();
            let (exp, early) = objstep::dispatch_solution(&ws, &comp, &kg, &idea, &task, &src).await?;
            let c = match early {
                Some(c) => c,
                None => objstep::finish_blocking(&ws, &comp, &kg, &exp).await?,
            };
            println!("{} {:?} overall {} ({:.0} s){}", c.row.exp, c.row.status, c.row.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()), t0.elapsed().as_secs_f64(), c.row.failure.map(|f| format!("\n  failure: {f}")).unwrap_or_default());
        }
        ObjectiveCmd::Finish { slug, exp } => {
            let (ws, comp) = open(&slug)?;
            let kg = kjobs::Kaggle::new()?;
            let c = objstep::finish_blocking(&ws, &comp, &kg, &exp).await?;
            println!("{} {:?} overall {}", c.row.exp, c.row.status, c.row.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()));
        }
        ObjectiveCmd::Ingest { slug, refs, top, tasks, kaggle: _ } => {
            let (ws, comp) = open(&slug)?;
            let kg = kjobs::Kaggle::new()?;
            let t0 = std::time::Instant::now();
            let rep = objective::ingest(&ws, &comp, &kg, &refs, top, &tasks).await?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
            println!("ingest took {:.0} s", t0.elapsed().as_secs_f64());
        }
        ObjectiveCmd::IngestCollect { slug } => {
            let (ws, comp) = open(&slug)?;
            let kg = kjobs::Kaggle::new()?;
            for p in step::pending_latest(&ws)?.into_iter().filter(|p| p.mode == "ingest" && p.status == PendingStatus::Pending) {
                let name = p.exp.trim_start_matches("_ingest/").to_string();
                let rep = objective::collect_ingest(&ws, &comp, &kg, &name, true).await?;
                println!("{name}: {}", serde_json::to_string_pretty(&rep)?);
            }
        }
        ObjectiveCmd::Assemble { slug } => {
            let (ws, comp) = open(&slug)?;
            let kg = kjobs::Kaggle::new()?;
            let mut picks = std::collections::BTreeMap::new();
            for t in &comp.objective.as_ref().unwrap().tasks {
                picks.insert(t.clone(), objective::champion(&ws, t)?.filter(|r| r.status == TaskBankStatus::Verified));
            }
            let a = objective::assemble_zip(&ws, &comp, &kg, &picks).await?;
            println!("{}", serde_json::to_string_pretty(&a)?);
        }
        ObjectiveCmd::Probe { slug } => {
            let (ws, comp) = open(&slug)?;
            let kg = kjobs::Kaggle::new()?;
            match objective::probe(&ws, &comp, &kg).await? {
                objective::ProbeOutcome::Gate { gate, summary } => println!("opened gate {gate}: {summary}\napprove with `hk gate approve {slug} {gate}` (this submits to Kaggle)"),
                objective::ProbeOutcome::Nothing(why) => println!("no probe: {why}"),
            }
        }
        ObjectiveCmd::Mirror { slug, from } => {
            let (ws, comp) = open(&slug)?;
            let kg = kjobs::Kaggle::reader();
            println!("{}", objective::mirror(&ws, &comp, &kg, from.as_deref()).await?);
            let sha = objective::local_data_sha(&ws, &comp).await?;
            let drift = objective::observe_data_sha(&ws, &ops::load_comp(&ws)?, &sha, "desktop mirror")?;
            println!("data_sha {}{}", &sha[..12], if drift { " (CHANGED: bank voided, re-verification needed)" } else { "" });
        }
        ObjectiveCmd::DriftCheck { slug } => {
            let (ws, comp) = open(&slug)?;
            let kg = kjobs::Kaggle::new()?;
            match objective::check_drift(&ws, &comp, &kg).await? {
                Some(s) => println!("data changed: new data_sha {}", &s[..12]),
                None => println!("no change"),
            }
        }
        ObjectiveCmd::Reverify { slug } => {
            let (ws, comp) = open(&slug)?;
            let kg = kjobs::Kaggle::new().ok();
            println!("{}", objective::reverify_bank(&ws, &comp, kg.as_ref()).await?);
        }
        ObjectiveCmd::Carrier { slug, sync } => {
            let (ws, comp) = open(&slug)?;
            if sync {
                carrier::mark_dirty(&ws, "manual sync")?;
                println!("{:?}", carrier::sync_once(&ws, &carrier::SyncOpts::real()).await?);
            }
            println!("{}", carrier::describe(&ws, &comp)?);
        }
    }
    Ok(())
}

async fn limits_cmd(cmd: LimitsCmd) -> Result<()> {
    let mut cfg = limits::load()?;
    match cmd {
        LimitsCmd::Show => {
            let (name, l) = limits::active_now(&cfg);
            println!("default: {}", limits::describe(&cfg.default));
            for w in &cfg.windows {
                println!(
                    "window {}: {}-{} {} → {}",
                    w.name,
                    w.start,
                    w.end,
                    if w.days.is_empty() { "every day".to_string() } else { w.days.join(",") },
                    limits::describe(&w.limits)
                );
            }
            if let Some(o) = cfg.override_.as_ref().filter(|o| o.expires_at > chrono::Utc::now()) {
                println!("override: {} until {} (set via {})", o.profile.as_deref().unwrap_or("custom"), o.expires_at.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M"), o.set_via);
            }
            if cfg.battery_off {
                println!("battery: off");
            } else {
                println!("battery{}: {}{}", if cfg.battery.is_some() { "" } else { " (derived)" }, limits::describe(&limits::battery_limits(&cfg)), if limits::on_battery(&limits::power_supply_dir()) { " ← on battery now" } else { "" });
            }
            println!("active now: {name} ({}), the whole harness's share", limits::describe(&l));
            let b = &cfg.local;
            println!(
                "local is light: helpers 1 core; worker Bash ≤ {} s per command, ≤ {} CPU-s per run; verify/extract/train never local; downloads ≤ {} MB per artifact, mirror ≤ {} MB, free disk ≥ max({} GB, {} %), home ≤ {} GB",
                b.bash_max_ms / 1000, b.worker_cpu_s, b.artifact_mb, b.comp_mirror_total_mb, b.free_floor_gb, b.free_floor_pct, b.home_cap_gb
            );
            println!("{}", crate::adaptive::summary_line());
            println!("config: {} (hidden from workers)", limits::cfg_path().display());
        }
        LimitsCmd::Set { l } => {
            l.apply(&mut cfg.default)?;
            limits::save(&cfg)?;
            println!("default: {}", limits::describe(&cfg.default));
        }
        LimitsCmd::Window { cmd } => match cmd {
            WindowCmd::Add { name, start, end, days, l } => {
                let mut lim = cfg.default.clone();
                l.apply(&mut lim)?;
                let w = limits::Window { name: name.clone(), days: limits::parse_days(&days)?, start, end, limits: lim };
                cfg.windows.retain(|x| x.name != name);
                cfg.windows.push(w);
                limits::save(&cfg)?;
                println!("window {name} saved; windows are checked in order, first match wins");
            }
            WindowCmd::Rm { name } => {
                let n = cfg.windows.len();
                cfg.windows.retain(|x| x.name != name);
                anyhow::ensure!(cfg.windows.len() < n, "no window {name}");
                limits::save(&cfg)?;
                println!("removed window {name}");
            }
        },
        LimitsCmd::Battery { l, off, derived } => {
            if off {
                cfg.battery_off = true;
            } else if derived {
                cfg.battery_off = false;
                cfg.battery = None;
            } else {
                cfg.battery_off = false;
                let mut b = limits::battery_limits(&cfg);
                l.apply(&mut b)?;
                cfg.battery = Some(b);
            }
            limits::save(&cfg)?;
            println!("battery: {}", if cfg.battery_off { "off".to_string() } else { limits::describe(&limits::battery_limits(&cfg)) });
        }
        LimitsCmd::Test => {
            let (name, l) = limits::active_now(&cfg);
            println!("testing profile '{name}': {}", limits::describe(&l));
            println!("{}", limits::canary(&l).await?);
        }
        LimitsCmd::Status => {
            let out = std::process::Command::new("systemctl")
                .args(["--user", "list-units", "--type=scope", "--no-legend", "--plain", &paths::scope_glob()])
                .output()?;
            let s = String::from_utf8_lossy(&out.stdout);
            if s.trim().is_empty() {
                println!("no running worker scopes");
            }
            for line in s.lines() {
                let unit = line.split_whitespace().next().unwrap_or("");
                if let Some(cg) = limits::scope_cgroup(unit).await {
                    let (cpu, mem) = limits::scope_usage(&cg);
                    println!("{unit}: cpu {:.0} s total, memory {:.2} GB, {} procs", cpu as f64 / 1e6, mem as f64 / 1e9, limits::scope_pids(&cg).len());
                }
            }
        }
    }
    Ok(())
}

/// If the supervisor is running, ask it to rescan competitions now (a CLI approval, resume or
/// direction change takes effect at once instead of on the 60 s rescan). Silent otherwise.
async fn poke_supervisor() {
    if ctl::socket_path().exists() {
        let _ = ctl::call("comp.rescan", serde_json::json!({})).await;
    }
}

async fn adapter_cmd(cmd: AdapterCmd) -> Result<()> {
    match cmd {
        AdapterCmd::Draft { slug, note } => {
            let ws = paths::Ws::open(&slug)?;
            println!("{}", daemon::run_adapter_author(&ws, &note).await?);
        }
        AdapterCmd::Selftest { slug } => {
            let ws = paths::Ws::open(&slug)?;
            let comp = ops::load_comp(&ws)?;
            let (ok, text) = adapter::selftest(&ws, &comp, &kjobs::Kaggle::new()?).await?;
            println!("{text}");
            if !ok {
                std::process::exit(1);
            }
        }
        AdapterCmd::Gate { slug } => {
            let ws = paths::Ws::open(&slug)?;
            let comp = ops::load_comp(&ws)?;
            println!("adapter gate {} opened", adapter::open_gate(&ws, &comp)?);
        }
        AdapterCmd::Enable { slug } => {
            let ws = paths::Ws::open(&slug)?;
            let mut comp = ops::load_comp(&ws)?;
            if ws.split_dir().join("split.json").exists() && comp.scorer != model::ScorerType::Adapter {
                anyhow::bail!("{slug} already has a tabular split; switching to an adapter needs a new competition workspace");
            }
            comp.scorer = model::ScorerType::Adapter;
            store::save_json(&ws.comp_json(), &comp)?;
            ops::event(&ws, "adapter_enabled", serde_json::json!({}))?;
            println!("{slug} now uses an adapter: draft it with `hk adapter draft {slug}`; experiments wait until you approve it");
        }
        AdapterCmd::Show { slug } => {
            let ws = paths::Ws::open(&slug)?;
            let comp = ops::load_comp(&ws)?;
            match adapter::current(&ws) {
                None => println!("no adapter.py yet (`hk adapter draft {slug}`)"),
                Some((_, sha)) => {
                    let pin = comp.adapter.as_ref().map(|a| if a.sha == sha { "pinned (approved)".to_string() } else { format!("CHANGED since the pin {}", &a.sha[..12]) }).unwrap_or_else(|| "not approved".into());
                    println!("adapter.py sha {}: {pin}", &sha[..12]);
                    if let Ok(st) = store::load_json::<serde_json::Value>(&adapter::dir(&ws).join("selftest.json")) {
                        let same = st["sha"].as_str() == Some(sha.as_str());
                        println!("last self-test{}:\n{}", if same { "" } else { " (of an older version)" }, adapter::report_text(&st["result"]));
                    }
                }
            }
        }
    }
    Ok(())
}

/// `hk comp new --model/--effort/--max-turns`: an experimenter override, checked like the app's
/// picker (unset: the global defaults).
fn cli_roles(model: Option<String>, effort: Option<String>, max_turns: Option<u32>) -> Result<Roles> {
    let p = hk_proto::RolePatch { model, effort, max_turns, ..Default::default() };
    let cur = roles::resolve("experimenter", None).cfg;
    roles::validate("experimenter", &p, true, &cur).map_err(|e| anyhow::anyhow!(e))?;
    let mut r = Roles::default();
    roles::apply(&mut r.0, "experimenter", &p);
    Ok(r)
}

async fn prior_work_cmd(cmd: PriorWorkCmd) -> Result<()> {
    match cmd {
        PriorWorkCmd::Import { slug, source } => {
            let ws = paths::Ws::open(&slug)?;
            let m = prior_work::import(&ws, &source)?;
            println!("copied {} text and code files ({:.1} MB) from {source}; reading them (an Opus run) ...", m.files, m.bytes as f64 / 1e6);
            println!("{}", prior_work::run_reader(&ws).await?);
            let n = prior_work::records(&ws).len();
            let id = ops::open_gate(&ws, "prior_work", &format!("{n} claims read from the earlier work ({source}); approve to use them"), serde_json::json!({"source": source, "claims": n}))?;
            println!("review and approve gate {id} in the app (Gates) or Slack to use them");
        }
        PriorWorkCmd::List { slug } => {
            let ws = paths::Ws::open(&slug)?;
            let m = prior_work::meta(&ws);
            println!("from {} ({} files){}", m.source, m.files, if m.approved { ", approved" } else { ", NOT approved yet" });
            for r in prior_work::records(&ws) {
                println!("{} {:<9} {}{}\n      {} | \"{}\"", r.id, r.kind, r.claim, r.family.as_ref().map(|f| format!(" [family: {f}]")).unwrap_or_default(), r.evidence, r.quote);
            }
        }
        PriorWorkCmd::Approve { slug } => {
            let ws = paths::Ws::open(&slug)?;
            println!("{} claims in use for {slug}", prior_work::approve(&ws)?);
        }
        PriorWorkCmd::Drop { slug } => {
            let ws = paths::Ws::open(&slug)?;
            let _ = std::fs::remove_dir_all(prior_work::dir(&ws));
            println!("prior work removed from {slug}");
        }
    }
    Ok(())
}
