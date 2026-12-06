//! Method names and what kind of call each is.
//!
//! The class decides where a call is allowed: a held service (`hk serve --hold`) answers
//! `Read` and `Write` but refuses `Dispatch` (anything that starts Claude, Kaggle or other
//! outside work); the mock server answers `Read` only.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodClass {
    /// No side effects.
    Read,
    /// Changes configuration or workspace records; starts no outside work.
    Write,
    /// Starts outside work (Claude, Kaggle, Slack, GitHub, systemd canaries). Usually long.
    Dispatch,
    /// Turns the connection into an event stream.
    Stream,
}

use MethodClass::*;

macro_rules! methods {
    ($($konst:ident = $name:literal : $class:ident),* $(,)?) => {
        $(pub const $konst: &str = $name;)*
        /// Every method with its class.
        pub const METHODS: &[(&str, MethodClass)] = &[$(($name, $class)),*];
    };
}

methods! {
    // Handshake and health.
    HELLO = "hello": Read,
    STATUS = "status": Read,
    DOCTOR_RUN = "doctor.run": Dispatch,
    DRAIN = "drain": Write,
    SERVICE_HOLD = "service.hold": Write,
    SERVICE_RELEASE = "service.release": Write,
    APP_FOCUS = "app.focus": Read,
    APP_PRESENCE = "app.presence": Read,
    LOGS_TAIL = "logs.tail": Read,
    // Long operations.
    OP_LIST = "op.list": Read,
    OP_GET = "op.get": Read,
    OP_CANCEL = "op.cancel": Write,
    // Competitions.
    COMP_LIST = "comp.list": Read,
    COMP_GET = "comp.get": Read,
    COMP_RESCAN = "comp.rescan": Read,
    // Roles: model, effort and turns per role (global defaults and per competition).
    ROLES_GET = "roles.get": Read,
    ROLES_SET = "roles.set": Write,
    // Concurrency across competitions (Claude slots, Kaggle sessions); applies at the next start.
    CONCURRENCY_GET = "concurrency.get": Read,
    CONCURRENCY_SET = "concurrency.set": Write,
    COMPUTE_OCCUPANCY = "compute.occupancy": Read,
    COMP_PAUSE = "comp.pause": Write,
    COMP_RESUME = "comp.resume": Write,
    COMP_SETTINGS_GET = "comp.settings.get": Read,
    COMP_SETTINGS_SET = "comp.settings.set": Write,
    COMP_ALLOW = "comp.allow": Write,
    COMP_RENAME = "comp.rename": Write,
    COMP_PIN = "comp.pin": Write,
    COMP_ORDER = "comp.order": Write,
    COMP_ORDER_SET = "comp.order.set": Write,
    COMP_ARCHIVE = "comp.archive": Write,
    COMP_MUTE = "comp.mute": Write,
    COMP_SNOOZE = "comp.snooze": Write,
    COMP_NOTES_GET = "comp.notes.get": Read,
    COMP_NOTES_SET = "comp.notes.set": Write,
    COMP_SEEN = "comp.seen": Write,
    COMP_CREATE = "comp.create": Dispatch,
    // Kickoff.
    KICKOFF_START = "kickoff.start": Dispatch,
    KICKOFF_GET = "kickoff.get": Read,
    KICKOFF_LIST = "kickoff.list": Read,
    KICKOFF_ANSWER = "kickoff.answer": Dispatch,
    KICKOFF_EDIT = "kickoff.edit": Write,
    KICKOFF_APPROVE = "kickoff.approve": Write,
    KICKOFF_CANCEL = "kickoff.cancel": Write,
    // Gates and plan.
    GATE_LIST = "gate.list": Read,
    GATE_APPROVE = "gate.approve": Write,
    GATE_REJECT = "gate.reject": Write,
    GATE_UNDO = "gate.undo": Write,
    // Final-pick gate: the user's per-pick choice, as-is or the finished refit (E2).
    GATE_CHOOSE = "gate.choose": Write,
    PLAN_GET = "plan.get": Read,
    PLAN_VETO = "plan.veto": Write,
    PLAN_APPLY = "plan.apply": Write,
    PLAN_HISTORY = "plan.history": Read,
    // Ideas and directions.
    IDEA_ADD = "idea.add": Write,
    IDEA_EDIT = "idea.edit": Write,
    IDEA_WITHDRAW = "idea.withdraw": Write,
    IDEAS_LIST = "ideas.list": Read,
    TOMBSTONES_LIST = "tombstones.list": Read,
    DIRECTIONS_LIST = "directions.list": Read,
    DIRECTIONS_ADD = "directions.add": Write,
    DIRECTIONS_EDIT = "directions.edit": Write,
    DIRECTIONS_RETIRE = "directions.retire": Write,
    // Results.
    LEDGER_QUERY = "ledger.query": Read,
    LEDGER_SERIES = "ledger.series": Read,
    OVERVIEW_GLANCE = "overview.glance": Read,
    EXP_TREE = "exp.tree": Read,
    STAGES_FUNNEL = "stages.funnel": Read,
    LEDGER_EXPORT = "ledger.export": Read,
    EXP_GET = "exp.get": Read,
    EXP_DIFF = "exp.diff": Read,
    EXP_STAGES = "exp.stages": Read,
    FACTS_LIST = "facts.list": Read,
    AUDITS_LIST = "audits.list": Read,
    DIGEST_GET = "digest.get": Read,
    DIGEST_SEND = "digest.send": Dispatch,
    // Actions (long ops).
    ACT_STEP = "act.step": Dispatch,
    ACT_RERUN = "act.rerun": Dispatch,
    ACT_STRATEGIST = "act.strategist": Dispatch,
    ACT_AUDIT = "act.audit": Dispatch,
    ACT_RECONCILE = "act.reconcile": Dispatch,
    ACT_SPLIT = "act.split": Dispatch,
    ACT_SUBMIT = "act.submit": Write,
    ACT_LB = "act.lb": Dispatch,
    ACT_FRONTIER = "act.frontier": Dispatch,
    // Workers.
    WORKER_STOP = "worker.stop": Write,
    EXP_STOP = "exp.stop": Write,
    // Research lane.
    RESEARCH_QUESTIONS = "research.questions": Read,
    RESEARCH_PAPERS = "research.papers": Read,
    RESEARCH_CLAIMS = "research.claims": Read,
    RESEARCH_REPORT = "research.report": Read,
    RESEARCH_ASK = "research.ask": Write,
    RESEARCH_TOGGLE = "research.toggle": Write,
    // Kaggle.
    JOBS_LIST = "jobs.list": Read,
    QUOTA_GET = "quota.get": Read,
    GPU_LEDGER = "gpu.ledger": Read,
    PACKAGE_STATUS = "package.status": Read,
    CV_STATUS = "cv.status": Read,
    OBJECTIVE_STATUS = "objective.status": Read,
    OBJECTIVE_BANK = "objective.bank": Read,
    OBJECTIVE_RUN = "objective.run": Dispatch,
    OBJECTIVE_FINISH = "objective.finish": Dispatch,
    OBJECTIVE_INGEST = "objective.ingest": Dispatch,
    OBJECTIVE_INGEST_COLLECT = "objective.ingest_collect": Dispatch,
    OBJECTIVE_ASSEMBLE = "objective.assemble": Dispatch,
    OBJECTIVE_PROBE = "objective.probe": Dispatch,
    OBJECTIVE_MIRROR = "objective.mirror": Dispatch,
    OBJECTIVE_DRIFT_CHECK = "objective.drift_check": Dispatch,
    OBJECTIVE_REVERIFY = "objective.reverify": Dispatch,
    // Git.
    GIT_STATUS = "git.status": Read,
    GIT_LINK = "git.link": Dispatch,
    GIT_PUSH = "git.push": Dispatch,
    // Limits.
    LIMITS_GET = "limits.get": Read,
    LIMITS_SET = "limits.set": Write,
    LIMITS_WINDOW_UPSERT = "limits.window.upsert": Write,
    LIMITS_WINDOW_RM = "limits.window.rm": Write,
    LIMITS_OVERRIDE = "limits.override": Write,
    LIMITS_BATTERY = "limits.battery": Write,
    LIMITS_TEST = "limits.test": Dispatch,
    LIMITS_STATUS = "limits.status": Read,
    // Usage.
    USAGE_GET = "usage.get": Read,
    USAGE_SET = "usage.set": Write,
    // A live check of Claude usage through `claude` (uses your login; no model call).
    USAGE_REFRESH = "usage.refresh": Write,
    TOKENS_REPORT = "tokens.report": Read,
    // Colab lane.
    COLAB_STATUS = "colab.status": Read,
    COLAB_SET_ENABLED = "colab.set_enabled": Write,
    // Slack and secrets.
    SLACK_TEST = "slack.test": Dispatch,
    SLACK_MANIFEST = "slack.manifest": Read,
    SLACK_PING_GATE = "slack.ping_gate": Write,
    SLACK_CONFIG_SET = "slack.config.set": Write,
    NOTIFY_SETTINGS_GET = "notify.settings.get": Read,
    NOTIFY_SETTINGS_SET = "notify.settings.set": Write,
    SECRETS_SET = "secrets.set": Write,
    SECRETS_STATUS = "secrets.status": Read,
    // Transcripts and events.
    RUNS_LIST = "runs.list": Read,
    TRANSCRIPT_READ = "transcript.read": Read,
    TRANSCRIPT_LINE = "transcript.line": Read,
    EVENTS_QUERY = "events.query": Read,
    EVENTS_SUBSCRIBE = "events.subscribe": Stream,
    // Misc (Inspect prompt drawer, Python).
    DEBUG_CONTEXT = "debug.context": Read,
    PY_SHOW = "py.show": Read,
    PY_SETUP = "py.setup": Dispatch,
}

/// The class of a method (None: unknown).
pub fn class_of(method: &str) -> Option<MethodClass> {
    METHODS.iter().find(|(m, _)| *m == method).map(|(_, c)| *c)
}

/// Old names the service still answers (M1 CLI, kickoff flow).
pub const ALIASES: &[(&str, &str)] = &[("kickoff.state", KICKOFF_GET), ("kickoff.reject", KICKOFF_CANCEL), ("kickoff.status", KICKOFF_GET)];

pub fn canonical(method: &str) -> &str {
    ALIASES.iter().find(|(a, _)| *a == method).map(|(_, m)| *m).unwrap_or(method)
}
