//! `hk`: the Kaggle harness CLI (M1 thin slice). See docs/m1-thin-slice.md.

mod accept;
mod context;
mod daemon;
mod engine;
mod ideas;
mod limits;
mod kernel;
mod kjobs;
mod lint;
mod mcp;
mod model;
mod ops;
mod paths;
mod rescore;
mod server;
mod step;
mod store;

use anyhow::Result;
use clap::{Parser, Subcommand};
use model::*;
use paths::Ws;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "hk", version, about = "Kaggle harness: keeps autonomous Claude workers on the real goal")]
struct Cli {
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
    },
    /// Re-run an existing solution unchanged (no worker) as a new experiment.
    Rerun {
        slug: String,
        exp: String,
        #[arg(long)]
        reason: String,
    },
    /// Run the autonomous loop (strategist → experiments → auditor), or one iteration with --once.
    Run {
        slug: String,
        #[arg(long)]
        once: bool,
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
    },
    /// Audit a scored experiment now.
    Audit { slug: String, exp: String },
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
    /// Show Kaggle GPU/TPU quota.
    Quota,
    /// Debugging aids.
    Debug {
        #[command(subcommand)]
        cmd: DebugCmd,
    },
    /// (internal) stdio MCP server for a worker.
    #[command(hide = true)]
    Mcp {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        role: String,
    },
    /// (internal) Claude Code hook entry point.
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        cmd: HookCmd,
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
        #[arg(long)]
        metric: String,
        #[arg(long, value_parser = parse_direction)]
        direction: Direction,
        #[arg(long, value_parser = parse_task)]
        task: Task,
        #[arg(long)]
        id_col: String,
        /// Comma-separated target column(s).
        #[arg(long)]
        target_cols: String,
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
        #[arg(long, default_value = "sonnet")]
        model: String,
        #[arg(long, default_value = "medium")]
        effort: String,
        #[arg(long, default_value_t = 40)]
        max_turns: u32,
    },
    /// Goal block, counts and open gates.
    Status { slug: String },
    /// Pause the loop for this competition.
    Pause { slug: String },
    /// Resume the loop.
    Resume { slug: String },
    /// List workspaces.
    List,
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
enum GateCmd {
    List {
        slug: String,
        #[arg(long)]
        all: bool,
    },
    Approve { slug: String, id: String },
    Reject { slug: String, id: String },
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
}

fn parse_direction(s: &str) -> Result<Direction, String> {
    match s {
        "max" => Ok(Direction::Max),
        "min" => Ok(Direction::Min),
        _ => Err("use max or min".into()),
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

#[tokio::main]
async fn main() {
    if let Err(e) = run(Cli::parse()).await {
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
                model,
                effort,
                max_turns,
            } => {
                let comp = Comp {
                    slug: slug.clone(),
                    competition,
                    metric,
                    direction,
                    scorer: ScorerType::Holdout,
                    task,
                    id_col,
                    target_cols: target_cols.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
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
                    roles: Roles { experimenter: RoleCfg { model, effort, max_turns }, ..Roles::default() },
                    approved: false,
                };
                let ws = ops::comp_new(comp)?;
                println!("created {}\nreview {} then `hk gate list {slug}`", ws.root.display(), ws.mission_md().display());
            }
            CompCmd::Status { slug } => ops::status(&Ws::open(&slug)?)?,
            CompCmd::Pause { slug } => ops::set_paused(&Ws::open(&slug)?, true)?,
            CompCmd::Resume { slug } => ops::set_paused(&Ws::open(&slug)?, false)?,
            CompCmd::List => {
                let dir = paths::hk_home().join("comps");
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for e in rd.flatten() {
                        println!("{}", e.file_name().to_string_lossy());
                    }
                }
            }
        },
        Cmd::Split { slug } => step::split(&Ws::open(&slug)?).await?,
        Cmd::Step { slug, idea, parent } => {
            let ws = Ws::open(&slug)?;
            let row = step::step(&ws, &idea, parent.as_deref()).await?;
            println!(
                "{} {:?} holdout {}{}",
                row.exp,
                row.status,
                row.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()),
                row.failure.as_deref().map(|f| format!("\n  failure: {f}")).unwrap_or_default()
            );
        }
        Cmd::Rerun { slug, exp, reason } => {
            let row = step::rerun(&Ws::open(&slug)?, &exp, &reason).await?;
            println!("{} {:?} holdout {}", row.exp, row.status, row.holdout.map(|h| format!("{h:.5}")).unwrap_or("-".into()));
        }
        Cmd::Run { slug, once } => daemon::run(&Ws::open(&slug)?, once).await?,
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
        Cmd::Strategist { slug, reason, diverge } => {
            daemon::run_strategist(&Ws::open(&slug)?, &reason, diverge).await?;
        }
        Cmd::Audit { slug, exp } => {
            let ws = Ws::open(&slug)?;
            let rows: Vec<LedgerRow> = store::read_jsonl(&ws.ledger())?;
            let row = rows.into_iter().rev().find(|r| r.exp == exp).ok_or_else(|| anyhow::anyhow!("{exp} not in ledger"))?;
            daemon::run_auditor(&ws, &row).await?;
        }
        Cmd::Ledger { slug, n } => ops::ledger(&Ws::open(&slug)?, n)?,
        Cmd::Jobs { slug, n } => ops::jobs(&Ws::open(&slug)?, n)?,
        Cmd::Gate { cmd } => match cmd {
            GateCmd::List { slug, all } => ops::gate_list(&Ws::open(&slug)?, all)?,
            GateCmd::Approve { slug, id } => ops::gate_decide(&Ws::open(&slug)?, &id, true).await?,
            GateCmd::Reject { slug, id } => ops::gate_decide(&Ws::open(&slug)?, &id, false).await?,
        },
        Cmd::Submit { slug, exp } => {
            let ws = Ws::open(&slug)?;
            let id = ops::submit_request(&ws, &exp)?;
            println!("opened gate {id}. Approve with `hk gate approve {slug} {id}`");
        }
        Cmd::Lb { slug, exp } => ops::lb_fetch(&Ws::open(&slug)?, &exp).await?,
        Cmd::Frontier { slug } => ops::frontier(&Ws::open(&slug)?).await?,
        Cmd::Limits { cmd } => limits_cmd(cmd).await?,
        Cmd::Quota => {
            let q = kjobs::Kaggle::new()?.quota().await?;
            println!("{}", serde_json::to_string_pretty(&q)?);
        }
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
        Cmd::Mcp { socket, role } => mcp::mcp_main(socket, role).await?,
        Cmd::Hook { cmd } => match cmd {
            HookCmd::Goal { socket, event } => mcp::hook_main(socket, event).await?,
        },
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
            println!("active now: {name} ({})", limits::describe(&l));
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
        LimitsCmd::Test => {
            let (name, l) = limits::active_now(&cfg);
            println!("testing profile '{name}': {}", limits::describe(&l));
            println!("{}", limits::canary(&l).await?);
        }
        LimitsCmd::Status => {
            let out = std::process::Command::new("systemctl")
                .args(["--user", "list-units", "--type=scope", "--no-legend", "--plain", "hk-*"])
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
