//! The kickoff flow as the app sees it (docs/serve-kickoff.md B): a pure state machine over
//! `kickoff.get`, the progress lines, the round answers and the approval form.
//!
//! - [`KVm`]: the stage view of one kickoff (from [`hk_proto::KickoffView`]).
//! - [`Progress`]: onboarding items with their evidence (`KickoffView.progress`, as data).
//! - [`Answers`]: the radio state of the current round; the recommended option is preselected,
//!   so "accept all" is just sending it.
//! - [`DraftForm`]: the structured draft (`KickoffView.draft`) as editable fields with their
//!   source badge (fact / inferred / your answer / default / ask) and the must-confirm ticks the
//!   service asks for (`KickoffView.must_confirm`); sent back as `draft` to `kickoff.edit` and
//!   `kickoff.approve` (with `confirmed`). The app never parses kickoff.toml.

use hk_proto as p;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Onboarding,
    NeedsEntry,
    Interview,
    Drafting,
    Draft,
    Approved,
    Rejected,
    Unknown,
}

impl Stage {
    pub fn parse(s: &str) -> Stage {
        match s {
            "onboarding" => Stage::Onboarding,
            "needs_entry" => Stage::NeedsEntry,
            "interview" => Stage::Interview,
            "drafting" => Stage::Drafting,
            "draft" => Stage::Draft,
            "approved" => Stage::Approved,
            "rejected" => Stage::Rejected,
            _ => Stage::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Stage::Onboarding => "onboarding",
            Stage::NeedsEntry => "not entered",
            Stage::Interview => "interview",
            Stage::Drafting => "drafting",
            Stage::Draft => "approval",
            Stage::Approved => "approved",
            Stage::Rejected => "rejected",
            Stage::Unknown => "unknown",
        }
    }

}

/// Does the kickoff of `slug` wait on the user? (`kickoff.list`'s `waiting_on_user`: the
/// sidebar's "waiting on you").
pub fn waits(kickoffs: &[p::KickoffSummary], slug: &str) -> bool {
    kickoffs.iter().any(|k| k.slug == slug && k.waiting_on_user)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Opt {
    pub key: String,
    pub label: String,
    pub selects: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub id: String,
    pub coverage: String,
    pub text: String,
    pub options: Vec<Opt>,
    pub recommended: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KVm {
    pub slug: String,
    pub competition: String,
    pub stage: Stage,
    pub round: u32,
    pub max_rounds: u32,
    pub running: bool,
    pub questions: Vec<Question>,
    pub answered: usize,
    /// Coverage checklist: (item, open | resolved | n/a).
    pub coverage: Vec<(String, String)>,
    pub error: Option<String>,
    pub stop_reason: Option<String>,
    pub gate: Option<String>,
    pub blockers: Vec<String>,
    pub screen: Option<String>,
    pub user_text: String,
    pub waiting_on_user: bool,
    pub waiting_for: Option<String>,
    pub rev: String,
}

fn ss(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

impl KVm {
    pub fn from_view(k: &p::KickoffView) -> KVm {
        let x = &k.extra;
        let get = |n: &str| x.get(n).cloned().unwrap_or(Value::Null);
        let questions = k
            .questions
            .iter()
            .map(|q| Question {
                id: ss(&q["id"]),
                coverage: ss(&q["coverage"]),
                text: ss(&q["text"]),
                options: q["options"].as_array().map(|a| a.iter().map(|o| Opt { key: ss(&o["key"]), label: ss(&o["label"]), selects: ss(&o["selects"]) }).collect()).unwrap_or_default(),
                recommended: ss(&q["recommended"]),
            })
            .collect();
        let coverage = get("coverage").as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), ss(&v["status"]))).collect()).unwrap_or_default();
        KVm {
            slug: k.slug.clone(),
            competition: ss(&get("competition")),
            stage: Stage::parse(&k.stage),
            round: k.round,
            max_rounds: get("max_rounds").as_u64().unwrap_or(5) as u32,
            running: k.running,
            questions,
            answered: get("answers").as_array().map(|a| a.len()).unwrap_or(0),
            coverage,
            error: get("error").as_str().map(String::from),
            stop_reason: get("stop_reason").as_str().map(String::from),
            gate: get("gate").as_str().map(String::from),
            blockers: k.blockers.clone(),
            screen: k.screen.clone(),
            user_text: ss(&get("user_text")),
            waiting_on_user: k.waiting_on_user,
            waiting_for: get("waiting_for").as_str().map(String::from),
            rev: k.rev.clone(),
        }
    }

    /// The service's word (never inferred from the stage).
    pub fn waits_on_user(&self) -> bool {
        self.waiting_on_user
    }

    /// The rules page the user opens to join (the app never accepts terms).
    pub fn rules_url(&self) -> String {
        format!("https://www.kaggle.com/competitions/{}/rules", if self.competition.is_empty() { &self.slug } else { &self.competition })
    }
}

// ---------- onboarding progress ----------

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub key: String,
    pub value: String,
    pub tag: String,
    pub evidence: String,
    pub ts: String,
}

impl Item {
    /// A stored or pushed progress line. Contract items carry value, tag and evidence; other
    /// lines are free text, shown as sent.
    pub fn from_progress(r: &p::KickoffProgress) -> Item {
        let value = r.value.clone().unwrap_or_else(|| r.line.strip_prefix(&format!("{}: ", r.key)).unwrap_or(&r.line).to_string());
        Item { key: r.key.clone(), value, tag: r.tag.clone().unwrap_or_default(), evidence: r.evidence.clone().unwrap_or_default(), ts: r.ts.clone() }
    }
}

/// The checklist the onboarding card shows, in order: (label, key fragments that tick it).
pub const CHECKLIST: &[(&str, &[&str])] = &[
    ("Entry status", &["entered", "entry"]),
    ("Deadlines", &["deadline"]),
    ("Submission limits", &["submission", "daily"]),
    ("Id and target columns", &["id_col", "target", "columns"]),
    ("Metric → direction", &["metric", "direction"]),
    ("Probe kernel (rows, dtypes, time span)", &["probe", "rows", "dtypes", "cv"]),
    ("Feasibility", &["feasibility"]),
    ("Scorer", &["scorer"]),
    ("Public-code policy", &["public_code", "public"]),
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// The latest line per key, in arrival order.
    pub items: Vec<Item>,
}

impl Progress {
    /// From `KickoffView.progress` (oldest first).
    pub fn from_view(rows: &[p::KickoffProgress]) -> Progress {
        let mut pr = Progress::default();
        for r in rows {
            pr.push(r);
        }
        pr
    }

    pub fn push(&mut self, r: &p::KickoffProgress) {
        let it = Item::from_progress(r);
        if let Some(x) = self.items.iter_mut().find(|x| x.key == it.key) {
            *x = it;
        } else {
            self.items.push(it);
        }
    }

    /// Checklist rows: (label, the items that tick it).
    pub fn checklist(&self) -> Vec<(&'static str, Vec<&Item>)> {
        CHECKLIST.iter().map(|(label, keys)| (*label, self.items.iter().filter(|it| keys.iter().any(|k| it.key.contains(k))).collect())).collect()
    }

    pub fn unsupported(&self) -> Option<&Item> {
        self.items.iter().find(|i| i.value.starts_with("UNSUPPORTED"))
    }
}

// ---------- interview answers ----------

#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    Key(String),
    /// "Other": the user's own words.
    Own(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answers {
    /// The round these answers are for (a new round resets them).
    pub round: u32,
    pub picks: BTreeMap<String, Pick>,
    pub notes: BTreeMap<String, String>,
    pub open_notes: BTreeSet<String>,
}

impl Answers {
    /// Keep the answers for `round`, or start over (the recommended options preselected).
    pub fn sync(&mut self, round: u32, qs: &[Question]) {
        if self.round != round || qs.iter().any(|q| !self.picks.contains_key(&q.id)) {
            if self.round != round {
                *self = Answers { round, ..Default::default() };
            }
            for q in qs {
                self.picks.entry(q.id.clone()).or_insert_with(|| Pick::Key(q.recommended.clone()));
            }
        }
    }

    pub fn pick(&self, qid: &str) -> Option<&Pick> {
        self.picks.get(qid)
    }

    /// How many answers differ from the recommendation.
    pub fn changed(&self, qs: &[Question]) -> usize {
        qs.iter().filter(|q| self.picks.get(&q.id) != Some(&Pick::Key(q.recommended.clone()))).count() + self.notes.values().filter(|n| !n.trim().is_empty()).count()
    }

    /// `kickoff.answer` params. `accept_all`: the recommendations, whatever is selected.
    pub fn params(&self, slug: &str, qs: &[Question], rev: &str, accept_all: bool, go: bool) -> Value {
        let mut ans = Map::new();
        let mut notes = Map::new();
        for q in qs {
            let v = match (accept_all, self.picks.get(&q.id)) {
                (false, Some(Pick::Key(k))) => k.clone(),
                (false, Some(Pick::Own(t))) if !t.trim().is_empty() => t.trim().to_string(),
                _ => q.recommended.clone(),
            };
            ans.insert(q.id.clone(), json!(v));
            if let Some(n) = self.notes.get(&q.id).filter(|n| !n.trim().is_empty()).filter(|_| !accept_all) {
                notes.insert(q.id.clone(), json!(n.trim()));
            }
        }
        let mut p = json!({"slug": slug, "answers": ans});
        if go {
            p["go"] = json!(true);
        }
        if !notes.is_empty() {
            // The interviewer sees them as your words; kept verbatim as direction candidates.
            p["notes"] = Value::Object(notes);
        }
        if !rev.is_empty() {
            p["expect_rev"] = json!(rev);
        }
        p
    }
}

// ---------- approval form (the structured draft) ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Fact,
    Inferred,
    Answer,
    Default,
    Ask,
    None,
}

impl Tag {
    /// The service's tag keys (`DraftField.tag`, `KickoffProgress.tag`).
    pub fn parse(w: &str) -> Tag {
        match w.trim() {
            "fact" => Tag::Fact,
            "inferred" => Tag::Inferred,
            "answer" | "your answer" => Tag::Answer,
            "default" | "default (not asked)" => Tag::Default,
            "ask" | "ASK" => Tag::Ask,
            _ => Tag::None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Tag::Fact => "fact",
            Tag::Inferred => "inferred",
            Tag::Answer => "your answer",
            Tag::Default => "default",
            Tag::Ask => "you say",
            Tag::None => "",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CField {
    pub key: String,
    /// The value as edited: a string's text, or JSON text (numbers, booleans, lists).
    pub value: String,
    pub quoted: bool,
    pub tag: Tag,
    pub evidence: String,
    pub must: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlanForm {
    pub bet: String,
    pub champion_family: String,
    pub kill_criterion: String,
    pub review_at: String,
    pub phase: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DirForm {
    pub text: String,
    pub class: String,
    /// The compiled settings of a constraint, kept as the service sent them.
    pub compiled: Value,
    /// How the service enforces it (shown; recomputed by the service after an edit).
    pub enforcement: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SeedForm {
    pub text: String,
    pub mechanism: String,
    pub test: String,
    pub family: String,
    pub priority: String,
    /// Kept as sent (the form does not edit them).
    pub parent: Option<String>,
    pub refs: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DraftForm {
    pub contract: Vec<CField>,
    pub plan: PlanForm,
    pub directions: Vec<DirForm>,
    pub seeds: Vec<SeedForm>,
}

pub const DIR_CLASSES: &[&str] = &["constraint", "avoid", "idea", "preference"];

fn value_text(v: &Value) -> (String, bool) {
    match v {
        Value::String(s) => (s.clone(), true),
        Value::Null => (String::new(), false),
        o => (o.to_string(), false),
    }
}

impl DraftForm {
    /// The draft as the service sent it (`KickoffView.draft`); `must` is
    /// `KickoffView.must_confirm` (the service decides which values you tick).
    pub fn from_draft(d: &p::KickoffDraft, must: &[String]) -> DraftForm {
        DraftForm {
            contract: d
                .fields
                .iter()
                .map(|f| {
                    let (value, quoted) = value_text(&f.value);
                    CField { key: f.key.clone(), value, quoted, tag: Tag::parse(&f.tag), evidence: f.evidence.clone(), must: f.must_confirm || must.iter().any(|m| *m == f.key) }
                })
                .collect(),
            plan: PlanForm { bet: d.plan.bet.clone(), champion_family: d.plan.champion_family.clone(), kill_criterion: d.plan.kill_criterion.clone(), review_at: d.plan.review_at.clone().unwrap_or_default(), phase: d.plan.phase.clone() },
            directions: d.directions.iter().map(|x| DirForm { text: x.text.clone(), class: x.class.clone(), compiled: x.compiled.clone(), enforcement: x.enforcement.clone() }).collect(),
            seeds: d
                .seed_ideas
                .iter()
                .map(|x| SeedForm { text: x.text.clone(), mechanism: x.mechanism.clone(), test: x.test.clone(), family: x.family.clone().unwrap_or_default(), priority: x.priority.map(|p| p.to_string()).unwrap_or_default(), parent: x.parent.clone(), refs: x.refs.clone() })
                .collect(),
        }
    }

    fn field_value(c: &CField) -> Value {
        if c.quoted {
            return Value::String(c.value.clone());
        }
        // A raw value that is not valid JSON any more is sent as a string.
        match serde_json::from_str::<Value>(c.value.trim()) {
            Ok(v) if !c.value.trim().is_empty() => v,
            _ if c.value.trim().is_empty() => Value::String(String::new()),
            _ => Value::String(c.value.clone()),
        }
    }

    /// The draft for `kickoff.edit|approve` (`draft`): tags, evidence and enforcement are the
    /// service's, which it ignores on the way in.
    pub fn to_draft(&self) -> p::KickoffDraft {
        p::KickoffDraft {
            fields: self.contract.iter().map(|c| p::DraftField { key: c.key.clone(), value: Self::field_value(c), ..Default::default() }).collect(),
            plan: p::DraftPlan { bet: self.plan.bet.clone(), champion_family: self.plan.champion_family.clone(), kill_criterion: self.plan.kill_criterion.clone(), review_at: Some(self.plan.review_at.clone()).filter(|r| !r.trim().is_empty()), phase: self.plan.phase.clone() },
            directions: self.directions.iter().map(|d| p::DraftDirection { text: d.text.clone(), class: d.class.clone(), compiled: d.compiled.clone(), ..Default::default() }).collect(),
            seed_ideas: self
                .seeds
                .iter()
                .map(|x| p::IdeaDraft { text: x.text.clone(), mechanism: x.mechanism.clone(), test: x.test.clone(), family: Some(x.family.clone()).filter(|f| !f.trim().is_empty()), parent: x.parent.clone(), priority: Some(x.priority.trim().parse::<u8>().unwrap_or(3)), refs: x.refs.clone() })
                .collect(),
            ..Default::default()
        }
    }

    pub fn field(&self, key: &str) -> Option<&CField> {
        self.contract.iter().find(|c| c.key == key)
    }

    /// Fields the user must tick before approving.
    pub fn must_keys(&self) -> Vec<&str> {
        self.contract.iter().filter(|c| c.must).map(|c| c.key.as_str()).collect()
    }

    /// Fields still unknown ("ask"): approval waits for a value.
    pub fn asks(&self) -> Vec<&str> {
        self.contract.iter().filter(|c| c.tag == Tag::Ask && c.value.trim().is_empty()).map(|c| c.key.as_str()).collect()
    }

    /// Plain checks the form can make before sending (the service checks the rest).
    pub fn problems(&self) -> Vec<String> {
        let mut v = vec![];
        let words = self.plan.bet.split_whitespace().count();
        if words == 0 {
            v.push("the bet is empty".into());
        } else if words > 120 {
            v.push(format!("the bet has {words} words (max 120)"));
        }
        if self.plan.kill_criterion.trim().is_empty() {
            v.push("the kill criterion is empty".into());
        }
        if self.directions.len() > 12 {
            v.push(format!("{} directions (max 12 active)", self.directions.len()));
        }
        if self.seeds.len() > 5 {
            v.push(format!("{} seed ideas (max 5)", self.seeds.len()));
        }
        for d in &self.directions {
            if !DIR_CLASSES.contains(&d.class.as_str()) {
                v.push(format!("direction \"{}\" has no class", crate::screens::clip(&d.text, 40)));
            }
        }
        for a in self.asks() {
            v.push(format!("{a} needs a value"));
        }
        v
    }
}

/// The approval form state: the draft, the edits, the ticks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Approval {
    /// The draft as the service sent it.
    pub pristine: DraftForm,
    pub form: DraftForm,
    /// Which draft the pristine form came from (its JSON).
    pub source: String,
    pub ticked: BTreeSet<String>,
    /// The service's checks of the draft (plan errors, warnings), shown on the form.
    pub plan_errors: Vec<String>,
    pub warnings: Vec<String>,
    /// A new draft arrived while you had edits: they are kept; this says so.
    pub changed_elsewhere: bool,
}

impl Approval {
    /// Take a (new) draft from the service. Edits survive a refresh.
    pub fn sync(&mut self, d: &p::KickoffDraft, must: &[String]) {
        let src = serde_json::to_string(&(d, must)).unwrap_or_default();
        if src == self.source {
            return;
        }
        let f = DraftForm::from_draft(d, must);
        let dirty = self.dirty();
        self.pristine = f.clone();
        if dirty && !self.source.is_empty() {
            self.changed_elsewhere = true;
        } else {
            self.form = f;
            self.changed_elsewhere = false;
        }
        self.plan_errors = d.plan_errors.clone();
        self.warnings = d.warnings.clone();
        self.source = src;
    }

    pub fn dirty(&self) -> bool {
        self.form != self.pristine
    }

    pub fn reset(&mut self) {
        self.form = self.pristine.clone();
        self.changed_elsewhere = false;
    }

    pub fn untick_missing(&self) -> Vec<String> {
        self.form.must_keys().into_iter().filter(|k| !self.ticked.contains(*k)).map(String::from).collect()
    }

    /// The ticked must-confirm keys (`kickoff.approve` `confirmed`).
    pub fn confirmed(&self) -> Vec<String> {
        self.form.must_keys().into_iter().filter(|k| self.ticked.contains(*k)).map(String::from).collect()
    }

    /// Why Approve is off (empty: it can be pressed).
    pub fn approve_blockers(&self, service_blockers: &[String]) -> Vec<String> {
        let mut v: Vec<String> = service_blockers.iter().map(|b| format!("blocked: {b}")).collect();
        let missing = self.untick_missing();
        if !missing.is_empty() {
            v.push(format!("tick {}", missing.join(", ")));
        }
        v.extend(self.form.problems());
        v
    }

    pub fn set_field(&mut self, key: &str, value: String) {
        if let Some(c) = self.form.contract.iter_mut().find(|c| c.key == key) {
            if c.value != value {
                // An unknown field had no type: a number or boolean typed into it stays one.
                if c.tag == Tag::Ask {
                    c.quoted = serde_json::from_str::<Value>(value.trim()).map(|v| v.is_string()).unwrap_or(true);
                }
                c.value = value;
                c.tag = Tag::Answer;
                c.evidence = "edited in the app".into();
            }
        }
    }
}

/// The sample draft of the tests (shared with the app-level tests).
#[cfg(test)]
pub fn tests_draft() -> (p::KickoffDraft, Vec<String>) {
    (tests::draft(), tests::must())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A draft as `kickoff.get` sends it (stage draft).
    pub fn draft() -> p::KickoffDraft {
        serde_json::from_value(json!({
            "fields": [
                {"key": "cv", "value": "stratified", "tag": "inferred", "evidence": "probe: no time or group flags; adversarial AUC 0.52", "must_confirm": true},
                {"key": "direction", "value": "max", "tag": "fact", "evidence": "Evaluation page: \"AUC # higher is better\"", "must_confirm": true},
                {"key": "gpu_hours_week", "value": 6, "tag": "answer", "evidence": "answer 2", "must_confirm": true},
                {"key": "hidden_rows", "value": "", "tag": "ask", "evidence": "not on the Code Requirements page", "must_confirm": true},
                {"key": "holdout_frac", "value": 0.2, "tag": "default", "evidence": "harness default"},
                {"key": "metric", "value": "auc", "tag": "fact", "evidence": "Evaluation page quote", "must_confirm": true},
                {"key": "target_cols", "value": ["rainfall"], "tag": "fact", "evidence": "sample_submission.csv header"}
            ],
            "plan": {"bet": "Baseline: LightGBM on the raw columns", "champion_family": "gbdt", "kill_criterion": "Drop it if auc < 0.85 by 2026-12-04", "review_at": "2026-12-04", "phase": "baseline"},
            "plan_errors": [],
            "directions": [
                {"text": "No external data.", "class": "constraint", "enforcement": "allowed_sources: competition only", "compiled": {"external_data": false}},
                {"text": "Try \"TabPFN\" early.", "class": "idea", "enforcement": "a user idea in the reserved share"}
            ],
            "seed_ideas": [{"text": "LightGBM baseline with target-encoded day of year", "mechanism": "seasonality", "test": "holdout auc > 0.86", "family": "gbdt", "priority": 2, "refs": []}],
            "warnings": ["the holdout is small"],
            "blockers": []
        }))
        .unwrap()
    }

    pub fn must() -> Vec<String> {
        ["cv", "direction", "gpu_hours_week", "hidden_rows", "metric"].iter().map(|s| s.to_string()).collect()
    }

    fn q(id: &str, rec: &str) -> Question {
        Question { id: id.into(), coverage: "gpu".into(), text: "?".into(), options: vec![Opt { key: "a".into(), label: "A".into(), selects: "x".into() }, Opt { key: "b".into(), label: "B".into(), selects: "y".into() }], recommended: rec.into() }
    }

    #[test]
    fn stages_and_waiting() {
        let v: p::KickoffView = serde_json::from_value(json!({"slug": "s5", "stage": "interview", "round": 2, "running": false, "competition": "playground-series-s5e3", "max_rounds": 5,
            "questions": [{"id": "1", "coverage": "gpu", "text": "GPU?", "options": [{"key": "a", "label": "0 h", "selects": "gpu:0"}], "recommended": "a"}],
            "answers": [{"qid": "x"}], "coverage": {"gpu": {"status": "open"}}, "gate": null, "waiting_on_user": true})).unwrap();
        let k = KVm::from_view(&v);
        assert_eq!((k.stage, k.round, k.max_rounds, k.answered), (Stage::Interview, 2, 5, 1));
        assert_eq!(k.questions[0].options[0].selects, "gpu:0");
        assert!(k.waits_on_user(), "the service says so");
        assert_eq!(k.rules_url(), "https://www.kaggle.com/competitions/playground-series-s5e3/rules");
        let mut v2 = v.clone();
        v2.waiting_on_user = false;
        assert!(!KVm::from_view(&v2).waits_on_user(), "never inferred from the stage");
    }

    #[test]
    fn progress_items() {
        let rows = vec![
            p::KickoffProgress { ts: "1".into(), key: "entered".into(), line: "entered: false [fact; userHasEntered=false]".into(), value: Some("false".into()), tag: Some("fact".into()), evidence: Some("userHasEntered=false".into()) },
            p::KickoffProgress { ts: "2".into(), key: "entered".into(), line: "entered: true [fact; userHasEntered=true]".into(), value: Some("true".into()), tag: Some("fact".into()), evidence: Some("userHasEntered=true".into()) },
            p::KickoffProgress { ts: "3".into(), key: "probe".into(), line: "probe kernel: pushing a private CPU kernel ...".into(), ..Default::default() },
        ];
        let pr = Progress::from_view(&rows);
        assert_eq!(pr.items.len(), 2, "the latest line per key");
        assert_eq!((pr.items[0].value.as_str(), pr.items[0].tag.as_str()), ("true", "fact"));
        assert_eq!(pr.items[0].evidence, "userHasEntered=true");
        assert_eq!(pr.items[1].value, "probe kernel: pushing a private CPU kernel ...", "free text is shown as sent");
        assert_eq!(pr.items[1].tag, "");
        assert_eq!(pr.checklist()[0].1.len(), 1);
        assert!(pr.checklist()[1].1.is_empty());
    }

    #[test]
    fn answers_preselect_and_params() {
        let qs = vec![q("1", "b"), q("2", "a")];
        let mut a = Answers::default();
        a.sync(1, &qs);
        assert_eq!(a.pick("1"), Some(&Pick::Key("b".into())), "recommended preselected");
        assert_eq!(a.changed(&qs), 0);
        a.picks.insert("2".into(), Pick::Key("b".into()));
        a.notes.insert("1".into(), "only on weekends".into());
        assert_eq!(a.changed(&qs), 2);
        let pr = a.params("s5", &qs, "r1", false, false);
        assert_eq!(pr["answers"], json!({"1": "b", "2": "b"}));
        assert_eq!(pr["notes"]["1"], "only on weekends");
        assert_eq!(pr["expect_rev"], "r1");
        assert!(pr.get("go").is_none());
        // Enter = accept all: the recommendations, whatever is selected; G = go.
        let all = a.params("s5", &qs, "", true, true);
        assert_eq!(all["answers"], json!({"1": "b", "2": "a"}));
        assert_eq!(all["go"], true);
        assert!(all.get("notes").is_none() && all.get("expect_rev").is_none());
        // Own words; an empty "other" falls back to the recommendation.
        a.picks.insert("1".into(), Pick::Own("  ".into()));
        a.picks.insert("2".into(), Pick::Own("2 h, nights only".into()));
        assert_eq!(a.params("s5", &qs, "", false, false)["answers"], json!({"1": "b", "2": "2 h, nights only"}));
        // A new round starts over.
        a.sync(2, &[q("1", "a")]);
        assert_eq!(a.pick("1"), Some(&Pick::Key("a".into())));
        assert!(a.notes.is_empty());
    }

    #[test]
    fn draft_round_trip() {
        let d = draft();
        let f = DraftForm::from_draft(&d, &must());
        assert_eq!(f.contract.len(), 7);
        let dir = f.field("direction").unwrap();
        assert_eq!((dir.value.as_str(), dir.tag, dir.must), ("max", Tag::Fact, true));
        assert!(dir.evidence.contains("AUC # higher"));
        let g = f.field("gpu_hours_week").unwrap();
        assert_eq!((g.value.as_str(), g.quoted, g.tag), ("6", false, Tag::Answer));
        assert_eq!(f.field("holdout_frac").unwrap().tag, Tag::Default);
        assert!(!f.field("holdout_frac").unwrap().must);
        assert_eq!(f.field("target_cols").unwrap().value, "[\"rainfall\"]");
        assert_eq!(f.asks(), vec!["hidden_rows"]);
        assert_eq!(f.directions[0].enforcement, "allowed_sources: competition only");
        assert_eq!(f.directions[0].compiled, json!({"external_data": false}));
        assert_eq!(f.seeds[0].priority, "2");
        assert_eq!(f.plan.review_at, "2026-12-04");
        // Form → draft keeps every value and its type.
        let back = f.to_draft();
        for (a, b) in back.fields.iter().zip(&d.fields) {
            assert_eq!((&a.key, &a.value), (&b.key, &b.value));
        }
        assert_eq!(back.plan, d.plan);
        assert_eq!(back.directions[0].compiled, d.directions[0].compiled);
        assert_eq!(back.seed_ideas[0].priority, Some(2));
        assert_eq!(DraftForm::from_draft(&back, &must()).contract.iter().map(|c| &c.value).collect::<Vec<_>>(), f.contract.iter().map(|c| &c.value).collect::<Vec<_>>());
    }

    #[test]
    fn approval_ticks_edits_and_refresh() {
        let mut a = Approval::default();
        a.sync(&draft(), &must());
        assert!(!a.dirty());
        assert_eq!(a.warnings, vec!["the holdout is small"]);
        let mk = a.form.must_keys();
        assert_eq!(mk, vec!["cv", "direction", "gpu_hours_week", "hidden_rows", "metric"]);
        let b = a.approve_blockers(&[]);
        assert!(b.iter().any(|x| x.starts_with("tick cv")), "{b:?}");
        assert!(b.iter().any(|x| x == "hidden_rows needs a value"));
        for k in mk.iter().map(|s| s.to_string()).collect::<Vec<_>>() {
            a.ticked.insert(k);
        }
        assert_eq!(a.confirmed().len(), 5);
        a.set_field("hidden_rows", "200000".into());
        assert!(a.dirty());
        assert_eq!(a.form.field("hidden_rows").unwrap().tag, Tag::Answer);
        assert_eq!(a.form.to_draft().fields.iter().find(|f| f.key == "hidden_rows").unwrap().value, json!(200000), "a number typed into an unknown field");
        assert!(a.approve_blockers(&[]).is_empty(), "{:?}", a.approve_blockers(&[]));
        assert_eq!(a.approve_blockers(&["unsupported scorer".into()]), vec!["blocked: unsupported scorer"]);
        // A new draft from the service keeps the edits and says so.
        let mut newer = draft();
        newer.plan.bet = "Baseline: CatBoost on the raw columns".into();
        a.sync(&newer, &must());
        assert!(a.changed_elsewhere && a.dirty());
        assert_eq!(a.form.field("hidden_rows").unwrap().value, "200000");
        a.reset();
        assert_eq!(a.form.plan.bet, "Baseline: CatBoost on the raw columns");
        assert!(!a.changed_elsewhere);
        // A raw value that is not JSON is sent as a string.
        a.set_field("gpu_hours_week", "six".into());
        assert_eq!(a.form.to_draft().fields.iter().find(|f| f.key == "gpu_hours_week").unwrap().value, json!("six"));
        // Plan checks.
        a.form.plan.bet = "word ".repeat(121);
        assert!(a.form.problems().iter().any(|p| p.contains("121 words")));
    }
}
