//! Screen data: the reads the milestone 5–7 screens need beyond the shell's view model.
//!
//! Each read is a [`DKey`]. The screens say which keys they want for what is on screen
//! ([`super::wanted`]); a key is fetched once, kept, and fetched again when an event of one of
//! its topics (for its competition) arrives after the read was sent. The model stamps the seq
//! of the last event per `topic|slug` ([`crate::model::Vm::stamp`]), so no event payload is
//! parsed here. Results are parsed once, when they arrive, into a [`DVal`].

use hk_proto::{self as p, methods as m, topics};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DKey {
    /// `kickoff.get` (progress lines, the structured draft and the must-confirm keys with it).
    Kickoff(String),
    /// `plan.get`.
    Plan(String),
    /// `plan.history`: every applied plan version.
    PlanHistory(String),
    /// `ideas.list {all}`.
    Ideas(String),
    /// `tombstones.list {all}`.
    Tombstones(String),
    /// `directions.list`.
    Directions(String),
    /// `exp.get`.
    Exp(String, String),
    /// The last log lines of a competition (stage card, recent results).
    Log(String),
    /// `runs.list` (the worker strip).
    Runs(String),
    /// `exp.stages`: one experiment's stage timeline (the task-stage card).
    Stages(String, String),
    /// `research.questions {all}`.
    RQuestions(String),
    /// `research.papers`.
    RPapers(String),
    /// `research.claims`.
    RClaims(String),
    /// `research.report`: the payoff report.
    RReport(String),
}

impl DKey {
    pub fn slug(&self) -> &str {
        match self {
            DKey::Kickoff(s) | DKey::Plan(s) | DKey::PlanHistory(s) | DKey::Ideas(s) | DKey::Tombstones(s) | DKey::Directions(s) | DKey::Exp(s, _) | DKey::Log(s) | DKey::Runs(s) | DKey::Stages(s, _) | DKey::RQuestions(s) | DKey::RPapers(s) | DKey::RClaims(s) | DKey::RReport(s) => s,
        }
    }

    pub fn method(&self) -> (&'static str, Value) {
        match self {
            DKey::Kickoff(s) => (m::KICKOFF_GET, json!({"slug": s})),
            DKey::Plan(s) => (m::PLAN_GET, json!({"slug": s})),
            DKey::PlanHistory(s) => (m::PLAN_HISTORY, json!({"slug": s})),
            DKey::Ideas(s) => (m::IDEAS_LIST, json!({"slug": s, "all": true})),
            DKey::Tombstones(s) => (m::TOMBSTONES_LIST, json!({"slug": s, "all": true})),
            DKey::Directions(s) => (m::DIRECTIONS_LIST, json!({"slug": s})),
            DKey::Exp(s, e) => (m::EXP_GET, json!({"slug": s, "exp": e})),
            DKey::Log(s) => (m::EVENTS_QUERY, json!({"slug": s, "limit": 120})),
            DKey::Runs(s) => (m::RUNS_LIST, json!({"slug": s})),
            DKey::Stages(s, e) => (m::EXP_STAGES, json!({"slug": s, "exp": e})),
            DKey::RQuestions(s) => (m::RESEARCH_QUESTIONS, json!({"slug": s, "all": true})),
            DKey::RPapers(s) => (m::RESEARCH_PAPERS, json!({"slug": s})),
            DKey::RClaims(s) => (m::RESEARCH_CLAIMS, json!({"slug": s})),
            DKey::RReport(s) => (m::RESEARCH_REPORT, json!({"slug": s})),
        }
    }

    /// The event topics after which the read is stale.
    pub fn topics(&self) -> &'static [&'static str] {
        match self {
            DKey::Kickoff(_) => &[topics::KICKOFF, topics::COMP, topics::GATE],
            DKey::Plan(_) => &[topics::PLAN, topics::GATE],
            DKey::PlanHistory(_) => &[topics::PLAN, topics::GATE],
            DKey::Ideas(_) => &[topics::IDEA, topics::LEDGER],
            DKey::Tombstones(_) => &[topics::IDEA, topics::DIRECTION],
            DKey::Directions(_) => &[topics::DIRECTION],
            DKey::Exp(..) => &[topics::LEDGER],
            DKey::Log(_) => &[topics::LOG],
            DKey::Runs(_) => &[topics::TRANSCRIPT, topics::EXP],
            DKey::Stages(..) => &[topics::EXP, topics::LOG],
            DKey::RQuestions(_) | DKey::RPapers(_) | DKey::RClaims(_) => &[topics::RESEARCH, topics::IDEA],
            DKey::RReport(_) => &[topics::RESEARCH, topics::IDEA, topics::LEDGER],
        }
    }

    pub fn label(&self) -> String {
        format!("read {}", self.method().0)
    }

    /// Parse a reply.
    pub fn parse(&self, v: Value) -> DVal {
        fn de<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, String> {
            serde_json::from_value(v).map_err(|e| format!("unexpected reply: {e}"))
        }
        let r = match self {
            DKey::Kickoff(_) => de::<p::KickoffView>(v).map(|k| DVal::Kickoff(Box::new(k))),
            DKey::Log(_) => de::<p::EventsPage>(v).map(|pg| DVal::Log(pg.events)),
            DKey::Plan(_) => de::<p::PlanView>(v).map(|x| DVal::Plan(Box::new(x))),
            DKey::PlanHistory(_) => de::<p::PlanHistory>(v).map(|x| DVal::PlanHistory(Box::new(x))),
            DKey::Ideas(_) => de::<p::IdeasList>(v).map(|l| DVal::Ideas(l.ideas)),
            DKey::Tombstones(_) => de::<p::TombstoneList>(v).map(|l| DVal::Tombstones(l.tombstones)),
            DKey::Directions(_) => de::<p::DirectionsList>(v).map(|l| DVal::Directions(l)),
            DKey::Exp(..) => de::<p::ExpDetail>(v).map(|x| DVal::Exp(Box::new(x))),
            DKey::Runs(_) => de::<p::RunsList>(v).map(|l| DVal::Runs(l.runs)),
            DKey::Stages(..) => de::<p::ExpStages>(v).map(DVal::Stages),
            DKey::RQuestions(_) => de::<p::ResearchQuestions>(v).map(DVal::RQuestions),
            DKey::RPapers(_) => de::<p::ResearchPapers>(v).map(|x| DVal::RPapers(x.papers)),
            DKey::RClaims(_) => de::<p::ResearchClaims>(v).map(|x| DVal::RClaims(x.claims)),
            DKey::RReport(_) => de::<p::ResearchReport>(v).map(|x| DVal::RReport(Box::new(x))),
        };
        r.unwrap_or_else(DVal::Err)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DVal {
    Kickoff(Box<p::KickoffView>),
    Log(Vec<p::LogEvent>),
    Plan(Box<p::PlanView>),
    PlanHistory(Box<p::PlanHistory>),
    Ideas(Vec<p::Idea>),
    Tombstones(Vec<p::Tombstone>),
    Directions(p::DirectionsList),
    Exp(Box<p::ExpDetail>),
    Runs(Vec<p::RunInfo>),
    Stages(p::ExpStages),
    RQuestions(p::ResearchQuestions),
    RPapers(Vec<p::ResearchPaper>),
    RClaims(Vec<p::ResearchClaim>),
    RReport(Box<p::ResearchReport>),
    /// The read failed (the message is shown where the data would be).
    Err(String),
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub val: DVal,
    /// The event seq when the read was sent.
    pub at: u64,
}

/// The cache: what arrived, what is in flight, what must be read again when it lands.
#[derive(Debug, Default)]
pub struct Store {
    pub vals: BTreeMap<DKey, Entry>,
    pub inflight: BTreeMap<DKey, u64>,
    pub again: BTreeSet<DKey>,
    /// Read again when next wanted, whatever the stamps say (after a resync or a new service
    /// process): the old data stays on screen meanwhile.
    pub dirty: BTreeSet<DKey>,
}

impl Store {
    pub fn get(&self, k: &DKey) -> Option<&DVal> {
        self.vals.get(k).map(|e| &e.val)
    }

    /// Should `k` be read now? (never read, or a newer event of its topics arrived).
    pub fn stale(&self, k: &DKey, stamp: u64) -> bool {
        if self.dirty.contains(k) {
            return true;
        }
        match self.vals.get(k) {
            None => true,
            Some(e) => stamp > e.at,
        }
    }

    /// Mark `k` as requested at `seq`; false when one is already in flight (it is queued).
    pub fn begin(&mut self, k: &DKey, seq: u64) -> bool {
        if self.inflight.contains_key(k) {
            self.again.insert(k.clone());
            return false;
        }
        self.inflight.insert(k.clone(), seq);
        self.dirty.remove(k);
        true
    }

    /// A reply landed. Returns true when the key must be read again (queued meanwhile).
    pub fn land(&mut self, k: &DKey, val: DVal) -> bool {
        let at = self.inflight.remove(k).unwrap_or(0);
        // A failed re-read keeps the data we had (a mock refuses some reads).
        let keep = matches!(val, DVal::Err(_)) && self.vals.get(k).is_some_and(|e| !matches!(e.val, DVal::Err(_)));
        if keep {
            if let Some(e) = self.vals.get_mut(k) {
                e.at = at;
            }
        } else {
            self.vals.insert(k.clone(), Entry { val, at });
        }
        self.again.remove(k)
    }

    /// Everything is read again when wanted (a resync, or a new service process whose seq
    /// starts again); what is on screen stays until the new reads land. Replies of the old
    /// connection never come, so nothing stays in flight.
    pub fn invalidate(&mut self) {
        self.dirty = self.vals.keys().cloned().collect();
        for e in self.vals.values_mut() {
            e.at = 0;
        }
        self.inflight.clear();
        self.again.clear();
    }

    /// After a reconnect: what failed is read again when wanted; nothing stays in flight.
    pub fn retry_errors(&mut self) {
        for (k, e) in &self.vals {
            if matches!(e.val, DVal::Err(_)) {
                self.dirty.insert(k.clone());
            }
        }
        self.inflight.clear();
        self.again.clear();
    }

    pub fn kickoff(&self, slug: &str) -> Option<&p::KickoffView> {
        match self.get(&DKey::Kickoff(slug.into())) {
            Some(DVal::Kickoff(k)) => Some(k),
            _ => None,
        }
    }

    pub fn log(&self, k: &DKey) -> &[p::LogEvent] {
        match self.get(k) {
            Some(DVal::Log(l)) => l,
            _ => &[],
        }
    }

    pub fn plan(&self, slug: &str) -> Option<&p::PlanView> {
        match self.get(&DKey::Plan(slug.into())) {
            Some(DVal::Plan(x)) => Some(x),
            _ => None,
        }
    }

    pub fn plan_history(&self, slug: &str) -> Option<&p::PlanHistory> {
        match self.get(&DKey::PlanHistory(slug.into())) {
            Some(DVal::PlanHistory(x)) => Some(x),
            _ => None,
        }
    }

    pub fn stages(&self, slug: &str, exp: &str) -> Option<&p::ExpStages> {
        match self.get(&DKey::Stages(slug.into(), exp.into())) {
            Some(DVal::Stages(x)) => Some(x),
            _ => None,
        }
    }

    pub fn r_questions(&self, slug: &str) -> Option<&p::ResearchQuestions> {
        match self.get(&DKey::RQuestions(slug.into())) {
            Some(DVal::RQuestions(x)) => Some(x),
            _ => None,
        }
    }

    pub fn r_papers(&self, slug: &str) -> Option<&[p::ResearchPaper]> {
        match self.get(&DKey::RPapers(slug.into())) {
            Some(DVal::RPapers(x)) => Some(x),
            _ => None,
        }
    }

    pub fn r_claims(&self, slug: &str) -> Option<&[p::ResearchClaim]> {
        match self.get(&DKey::RClaims(slug.into())) {
            Some(DVal::RClaims(x)) => Some(x),
            _ => None,
        }
    }

    pub fn r_report(&self, slug: &str) -> Option<&p::ResearchReport> {
        match self.get(&DKey::RReport(slug.into())) {
            Some(DVal::RReport(x)) => Some(x),
            _ => None,
        }
    }

    pub fn ideas(&self, slug: &str) -> Option<&[p::Idea]> {
        match self.get(&DKey::Ideas(slug.into())) {
            Some(DVal::Ideas(x)) => Some(x),
            _ => None,
        }
    }

    pub fn tombstones(&self, slug: &str) -> &[p::Tombstone] {
        match self.get(&DKey::Tombstones(slug.into())) {
            Some(DVal::Tombstones(x)) => x,
            _ => &[],
        }
    }

    pub fn directions(&self, slug: &str) -> Option<&p::DirectionsList> {
        match self.get(&DKey::Directions(slug.into())) {
            Some(DVal::Directions(x)) => Some(x),
            _ => None,
        }
    }

    pub fn exp(&self, slug: &str, exp: &str) -> Option<&p::ExpDetail> {
        match self.get(&DKey::Exp(slug.into(), exp.into())) {
            Some(DVal::Exp(x)) => Some(x),
            _ => None,
        }
    }

    pub fn runs(&self, slug: &str) -> &[p::RunInfo] {
        match self.get(&DKey::Runs(slug.into())) {
            Some(DVal::Runs(x)) => x,
            _ => &[],
        }
    }

    pub fn error(&self, k: &DKey) -> Option<&str> {
        match self.get(k) {
            Some(DVal::Err(e)) => Some(e),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_inflight_and_requeue() {
        let mut s = Store::default();
        let k = DKey::Plan("titanic".into());
        assert!(s.stale(&k, 0), "never read");
        assert!(s.begin(&k, 5));
        assert!(!s.begin(&k, 6), "one in flight: the second is queued");
        let again = s.land(&k, k.parse(json!({"slug": "titanic", "plan": {"bet": "b"}, "pending": [], "rev": "r"})));
        assert!(again, "the queued read must run");
        assert!(!s.stale(&k, 5), "read at seq 5");
        assert!(s.stale(&k, 7), "an event at seq 7 makes it stale");
        assert_eq!(s.plan("titanic").unwrap().plan.bet, "b");
        // A failed re-read keeps the old data.
        assert!(s.begin(&k, 8));
        s.land(&k, DVal::Err("refused".into()));
        assert_eq!(s.plan("titanic").unwrap().plan.bet, "b");
        assert!(!s.stale(&k, 8));
        // A resync: read again, but keep showing the plan meanwhile.
        s.invalidate();
        assert!(s.stale(&k, 0));
        assert_eq!(s.plan("titanic").unwrap().plan.bet, "b");
        assert!(s.begin(&k, 0));
        assert!(!s.dirty.contains(&k));
    }

    #[test]
    fn parses_each_kind() {
        let k = DKey::Kickoff("x".into());
        assert!(matches!(k.parse(json!({"slug": "x", "stage": "interview", "round": 2, "questions": []})), DVal::Kickoff(_)));
        assert!(matches!(k.parse(json!("nonsense")), DVal::Err(_)));
        let l = DKey::Log("x".into());
        match l.parse(json!({"events": [{"slug": "x", "ts": "t", "kind": "step_start", "data": {}}], "total": 1})) {
            DVal::Log(v) => assert_eq!(v[0].kind, "step_start"),
            o => panic!("{o:?}"),
        }
        assert_eq!(DKey::Exp("x".into(), "e0001".into()).method().0, m::EXP_GET);
        assert_eq!(DKey::Ideas("x".into()).method().1["all"], true);
        let st = DKey::Stages("x".into(), "e0006".into());
        assert_eq!(st.method(), (m::EXP_STAGES, json!({"slug": "x", "exp": "e0006"})));
        match st.parse(json!({"slug": "x", "exp": "e0006", "stages": [{"exp": "e0006", "stage": "worker", "status": "started", "ts": "t"}], "current": "worker"})) {
            DVal::Stages(s) => assert_eq!(s.current.as_deref(), Some("worker")),
            o => panic!("{o:?}"),
        }
        assert!(matches!(DKey::PlanHistory("x".into()).parse(json!({"slug": "x", "versions": [], "rev": "r"})), DVal::PlanHistory(_)));
        assert!(matches!(DKey::RQuestions("x".into()).parse(json!({"questions": [], "open": 0, "max_open": 3, "enabled": true})), DVal::RQuestions(_)));
        assert!(DKey::RReport("x".into()).topics().contains(&topics::RESEARCH));
    }
}
