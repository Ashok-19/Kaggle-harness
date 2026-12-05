//! The ideas list (one status at a time: queued / running / done / rejected / dead ends),
//! research paper cards from idea refs, and the directions rules: what each class becomes, and
//! which edits loosen a direction (those ask for confirmation; tightening is one click).

use hk_proto as p;

/// The list's status filter (Ideas & Plan, docs/ui-ia-plan.md §3.5). Dead ends are the
/// tombstones: claims ruled out by evidence or by your avoid directions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IdeaFilter {
    #[default]
    Queued,
    Running,
    Done,
    Rejected,
    DeadEnds,
}

impl IdeaFilter {
    pub const ALL: [IdeaFilter; 5] = [IdeaFilter::Queued, IdeaFilter::Running, IdeaFilter::Done, IdeaFilter::Rejected, IdeaFilter::DeadEnds];

    pub fn key(self) -> &'static str {
        match self {
            IdeaFilter::Queued => "queued",
            IdeaFilter::Running => "running",
            IdeaFilter::Done => "done",
            IdeaFilter::Rejected => "rejected",
            IdeaFilter::DeadEnds => "dead_ends",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            IdeaFilter::Queued => "Queued",
            IdeaFilter::Running => "Running",
            IdeaFilter::Done => "Done",
            IdeaFilter::Rejected => "Rejected",
            IdeaFilter::DeadEnds => "Dead ends",
        }
    }

    /// Lenient: the stored key, a label, or the old board names; anything else is None (the
    /// caller falls back to Queued and nothing else in the layout is lost).
    pub fn parse(s: &str) -> Option<IdeaFilter> {
        match s.trim().to_lowercase().replace([' ', '-'], "_").as_str() {
            "queued" | "board" => Some(IdeaFilter::Queued),
            "running" => Some(IdeaFilter::Running),
            "done" => Some(IdeaFilter::Done),
            "rejected" | "withdrawn" => Some(IdeaFilter::Rejected),
            "dead_ends" | "deadends" | "tombstones" => Some(IdeaFilter::DeadEnds),
            _ => None,
        }
    }

    /// The filter an idea of this status shows under.
    pub fn of_status(status: &str) -> IdeaFilter {
        match status {
            "queued" => IdeaFilter::Queued,
            "running" => IdeaFilter::Running,
            "rejected" | "withdrawn" => IdeaFilter::Rejected,
            _ => IdeaFilter::Done,
        }
    }
}

/// The ideas under one status filter (not Dead ends: those are tombstones), with an optional
/// source filter. Queued: by priority (1 first), then oldest first (the order pick_next
/// roughly uses); the others newest first.
pub fn list<'a>(ideas: &'a [p::Idea], filter: IdeaFilter, source: Option<&str>) -> Vec<&'a p::Idea> {
    if filter == IdeaFilter::DeadEnds {
        return vec![];
    }
    let mut v: Vec<&p::Idea> = ideas.iter().filter(|i| IdeaFilter::of_status(&i.status) == filter && source.is_none_or(|s| i.source == s)).collect();
    if filter == IdeaFilter::Queued {
        v.sort_by(|a, b| a.draft.priority.unwrap_or(3).cmp(&b.draft.priority.unwrap_or(3)).then(a.ts.cmp(&b.ts)));
    } else {
        v.sort_by(|a, b| b.ts.cmp(&a.ts));
    }
    v
}

/// The count on each filter chip (dead ends: the tombstones not retired).
pub fn counts(ideas: &[p::Idea], tombstones: &[p::Tombstone], source: Option<&str>) -> Vec<(IdeaFilter, usize)> {
    IdeaFilter::ALL
        .iter()
        .map(|f| match f {
            IdeaFilter::DeadEnds => (*f, tombstones.iter().filter(|t| !t.retired).count()),
            _ => (*f, list(ideas, *f, source).len()),
        })
        .collect()
}

/// The top queued idea (the one a manual step runs by default).
pub fn top_queued(ideas: &[p::Idea]) -> Option<&p::Idea> {
    list(ideas, IdeaFilter::Queued, None).into_iter().next()
}

/// A priority one step up (towards P1) or down (towards P5), if there is room.
pub fn nudge(priority: Option<u8>, up: bool) -> Option<u8> {
    let p = priority.unwrap_or(3).clamp(1, 5);
    match up {
        true if p > 1 => Some(p - 1),
        false if p < 5 => Some(p + 1),
        _ => None,
    }
}

/// Can the user edit (text, priority) or withdraw this idea? The service allows edits of your
/// own queued ideas, and withdrawing any queued one.
pub fn editable(i: &p::Idea) -> bool {
    i.status == "queued" && i.source == "user"
}

pub fn withdrawable(i: &p::Idea) -> bool {
    i.status == "queued"
}

/// A reference as a paper card line: (kind, id, url).
pub fn ref_link(r: &str) -> (String, String, Option<String>) {
    let (kind, id) = r.split_once(':').unwrap_or(("ref", r));
    let url = match kind {
        "arxiv" => Some(format!("https://arxiv.org/abs/{id}")),
        "s2" | "semanticscholar" => Some(format!("https://www.semanticscholar.org/paper/{id}")),
        "kaggle" if id.chars().all(|c| c.is_ascii_digit()) => Some(format!("https://www.kaggle.com/discussions/general/{id}")),
        "kaggle" => Some(format!("https://www.kaggle.com/{}", id.trim_start_matches("notebook ").trim())),
        "github" | "gh" => Some(format!("https://github.com/{id}")),
        "hf" => Some(format!("https://huggingface.co/papers/{id}")),
        _ if r.starts_with("http") => Some(r.to_string()),
        _ => None,
    };
    (kind.to_string(), id.to_string(), url)
}

/// Research ideas (the research lane's output, with refs): the paper cards the screen shows.
pub fn research_ideas(ideas: &[p::Idea]) -> Vec<&p::Idea> {
    let mut v: Vec<&p::Idea> = ideas.iter().filter(|i| i.source == "research").collect();
    v.sort_by(|a, b| b.ts.cmp(&a.ts));
    v
}

/// What a direction class becomes (docs/serve-kickoff.md, the class table).
pub fn class_meaning(class: &str) -> &'static str {
    match class {
        "constraint" => "compiled into enforced settings (sources, limits, autonomy, policy)",
        "avoid" => "a tombstone: matching ideas are refused at the idea gate",
        "idea" => "a user idea in the reserved share",
        "preference" => "advisory text in the strategist's and auditor's prompts",
        _ => "",
    }
}

fn strength(class: &str) -> u8 {
    match class {
        "constraint" => 3,
        "avoid" => 2,
        "idea" | "preference" => 1,
        _ => 0,
    }
}

/// Does this change loosen the direction (so it asks first)? Retiring or weakening an enforced
/// direction (constraint, avoid) loosens; editing an enforced direction's words may.
pub fn loosens(d: &p::Direction, new_text: Option<&str>, new_class: Option<&str>, retire: bool) -> Option<String> {
    let enforced = strength(&d.class) >= 2;
    if retire {
        return enforced.then(|| format!("Retiring {} lifts what it enforces: {}.", d.id, if d.enforcement.is_empty() { class_meaning(&d.class) } else { &d.enforcement }));
    }
    if let Some(c) = new_class.filter(|c| *c != d.class) {
        if strength(c) < strength(&d.class) {
            return Some(format!("{} goes from {} to {}: it will no longer be enforced the same way.", d.id, d.class, c));
        }
    }
    if enforced && new_text.is_some_and(|t| t.trim() != d.text.trim()) {
        return Some(format!("{} is enforced ({}); new words are compiled again and may allow more.", d.id, d.class));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idea(id: &str, status: &str, source: &str, pr: u8, ts: &str) -> p::Idea {
        p::Idea { id: id.into(), ts: ts.into(), source: source.into(), draft: p::IdeaDraft { text: "t".into(), priority: Some(pr), ..Default::default() }, status: status.into(), ..Default::default() }
    }

    #[test]
    fn list_filters() {
        let v = vec![idea("i1", "queued", "user", 3, "1"), idea("i2", "queued", "strategist", 1, "2"), idea("i3", "done", "research", 2, "3"), idea("i4", "withdrawn", "user", 2, "4"), idea("i5", "running", "auditor", 2, "5")];
        let ids = |f: IdeaFilter, src: Option<&str>| list(&v, f, src).iter().map(|x| x.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids(IdeaFilter::Queued, None), vec!["i2", "i1"], "priority 1 first");
        assert_eq!(ids(IdeaFilter::Running, None), vec!["i5"]);
        assert_eq!(ids(IdeaFilter::Done, None), vec!["i3"]);
        assert_eq!(ids(IdeaFilter::Rejected, None), vec!["i4"], "withdrawn sits with rejected");
        assert!(ids(IdeaFilter::DeadEnds, None).is_empty(), "dead ends are tombstones, not ideas");
        assert_eq!(ids(IdeaFilter::Queued, Some("user")), vec!["i1"]);
        let tomb = vec![p::Tombstone { id: "t1".into(), ..Default::default() }, p::Tombstone { id: "t2".into(), retired: true, ..Default::default() }];
        assert_eq!(counts(&v, &tomb, None), vec![(IdeaFilter::Queued, 2), (IdeaFilter::Running, 1), (IdeaFilter::Done, 1), (IdeaFilter::Rejected, 1), (IdeaFilter::DeadEnds, 1)]);
        assert_eq!(top_queued(&v).map(|i| i.id.as_str()), Some("i2"));
        assert!(editable(&v[0]) && !editable(&v[1]) && withdrawable(&v[1]) && !withdrawable(&v[2]));
        assert_eq!(research_ideas(&v).len(), 1);
        // The filter's stored name parses leniently; old board names still mean something.
        for f in IdeaFilter::ALL {
            assert_eq!(IdeaFilter::parse(f.key()), Some(f));
            assert_eq!(IdeaFilter::parse(f.label()), Some(f));
        }
        assert_eq!(IdeaFilter::parse("tombstones"), Some(IdeaFilter::DeadEnds));
        assert_eq!(IdeaFilter::parse("sideways"), None);
        assert_eq!((nudge(Some(2), true), nudge(Some(1), true), nudge(Some(5), false), nudge(None, false)), (Some(1), None, None, Some(4)));
    }

    #[test]
    fn refs() {
        assert_eq!(ref_link("arxiv:2106.11959").2.unwrap(), "https://arxiv.org/abs/2106.11959");
        assert_eq!(ref_link("kaggle:231460").2.unwrap(), "https://www.kaggle.com/discussions/general/231460");
        assert_eq!(ref_link("e0001 CV 0.834").2, None);
    }

    #[test]
    fn loosening() {
        let d = p::Direction { id: "D1".into(), text: "No external data.".into(), class: "constraint".into(), status: "active".into(), enforcement: "allowed_sources: competition only".into(), ..Default::default() };
        assert!(loosens(&d, None, None, true).unwrap().contains("allowed_sources"));
        assert!(loosens(&d, None, Some("preference"), false).is_some());
        assert!(loosens(&d, Some("No external data at all."), None, false).is_some());
        assert!(loosens(&d, Some("No external data."), Some("constraint"), false).is_none());
        let pref = p::Direction { class: "preference".into(), ..d.clone() };
        assert!(loosens(&pref, None, None, true).is_none(), "retiring advice is one click");
        assert!(loosens(&pref, None, Some("constraint"), false).is_none(), "tightening is one click");
        assert!(loosens(&pref, Some("other words"), None, false).is_none());
    }
}
