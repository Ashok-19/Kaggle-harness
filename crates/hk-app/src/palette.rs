//! The Ctrl+K palette: one ranked list over competitions, actions, settings rows, experiment
//! ids and ideas. Recent picks rank first; an experiment id typed in full jumps straight to it.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Competition,
    Action,
    Setting,
    Experiment,
    Idea,
    Screen,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Competition => "competition",
            Kind::Action => "action",
            Kind::Setting => "setting",
            Kind::Experiment => "experiment",
            Kind::Idea => "idea",
            Kind::Screen => "go to",
        }
    }
}

/// One palette entry. `id` is stable (`comp:titanic`, `action:pause.all`, `setting:appearance.zoom`,
/// `exp:titanic:e0004`, `idea:titanic:i0003`, `screen:inbox`) and is what recents remember.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    pub detail: String,
    /// Shortcut shown on the right.
    pub hint: Option<String>,
}

impl Item {
    pub fn new(id: impl Into<String>, kind: Kind, title: impl Into<String>, detail: impl Into<String>) -> Item {
        Item { id: id.into(), kind, title: title.into(), detail: detail.into(), hint: None }
    }

    pub fn hint(mut self, h: Option<String>) -> Item {
        self.hint = h;
        self
    }
}

/// Fuzzy score of `q` against `text` (higher is better; None: no match). Subsequence match,
/// with bonuses for a prefix, word starts and consecutive characters.
pub fn fuzzy(q: &str, text: &str) -> Option<i64> {
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let q: Vec<char> = q.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    if q.is_empty() {
        return Some(0);
    }
    let hay: String = t.iter().collect();
    let needle: String = q.iter().collect();
    if let Some(pos) = hay.find(&needle) {
        // Contiguous: best. Earlier and at a word start is better.
        let at_word = pos == 0 || !hay[..pos].chars().last().map(|c| c.is_alphanumeric()).unwrap_or(false);
        // Mid-word substrings rank below word-start acronyms ("tw" → "Transcript width").
        return Some(if at_word { 1150 - pos as i64 + if pos == 0 { 300 } else { 0 } } else { 50 - pos as i64 } - t.len() as i64 / 4);
    }
    let mut score = 0i64;
    let mut ti = 0;
    let mut prev: Option<usize> = None;
    for qc in &q {
        let found = (ti..t.len()).find(|&i| t[i] == *qc)?;
        let word_start = found == 0 || !t[found - 1].is_alphanumeric();
        score += 10;
        if word_start {
            score += 40;
        }
        if prev.map(|p| p + 1 == found).unwrap_or(false) {
            score += 15;
        }
        score -= (found - ti) as i64;
        prev = Some(found);
        ti = found + 1;
    }
    Some(score - t.len() as i64 / 4)
}

/// An experiment id in the query (`e42`, `E-142`, `e0042`, `exp-0042`) → `e0042`.
pub fn exp_id(q: &str) -> Option<String> {
    let q = q.trim().to_lowercase();
    let digits = q.strip_prefix("exp-").or_else(|| q.strip_prefix("e-")).or_else(|| q.strip_prefix('e'))?;
    if digits.is_empty() || digits.len() > 6 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: u64 = digits.parse().ok()?;
    Some(format!("e{n:04}"))
}

/// Rank `items` for `query`. Recents (`recent`, most recent first) get a boost that decays by
/// position; with an empty query they come first in recency order, then the rest by kind.
pub fn rank<'a>(items: &'a [Item], query: &str, recent: &[String], limit: usize) -> Vec<&'a Item> {
    let rec_boost = |id: &str| -> i64 {
        recent.iter().position(|r| r == id).map(|p| 400 - (p as i64 * 20).min(380)).unwrap_or(0)
    };
    let q = query.trim();
    let exact_exp = exp_id(q);
    let mut scored: Vec<(i64, usize, &Item)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            if q.is_empty() {
                let base = match it.kind {
                    Kind::Screen => 60,
                    Kind::Competition => 50,
                    Kind::Action => 40,
                    Kind::Setting => 10,
                    Kind::Idea => 5,
                    Kind::Experiment => 0,
                };
                return Some((base + rec_boost(&it.id) * 10, i, it));
            }
            let mut s = fuzzy(q, &it.title).map(|s| s + 50).or_else(|| fuzzy(q, &it.detail).map(|s| s / 2))?;
            if it.title.eq_ignore_ascii_case(q) {
                s += 300;
            }
            if let (Some(e), Kind::Experiment) = (&exact_exp, it.kind) {
                if it.id.ends_with(&format!(":{e}")) {
                    s += 5000;
                }
            }
            Some((s + rec_boost(&it.id), i, it))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().take(limit).map(|x| x.2).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<Item> {
        vec![
            Item::new("comp:titanic", Kind::Competition, "titanic", "Titanic - ML from Disaster"),
            Item::new("comp:house-prices", Kind::Competition, "house-prices", "regression"),
            Item::new("action:pause.all", Kind::Action, "Pause all", "every competition"),
            Item::new("setting:appearance.theme", Kind::Setting, "Theme", "Appearance"),
            Item::new("setting:appearance.transcript_width", Kind::Setting, "Transcript width", "Appearance"),
            Item::new("exp:titanic:e0004", Kind::Experiment, "e0004", "lgbm + target encoding"),
            Item::new("exp:titanic:e0042", Kind::Experiment, "e0042", "catboost"),
            Item::new("screen:inbox", Kind::Screen, "Inbox", "open gates"),
        ]
    }

    #[test]
    fn fuzzy_basics() {
        assert!(fuzzy("tit", "titanic").unwrap() > fuzzy("tnc", "titanic").unwrap());
        assert!(fuzzy("xyz", "titanic").is_none());
        assert!(fuzzy("tw", "Transcript width").unwrap() > fuzzy("tw", "between").unwrap_or(-999));
        assert_eq!(fuzzy("", "x"), Some(0));
    }

    #[test]
    fn exp_ids() {
        assert_eq!(exp_id("e42").as_deref(), Some("e0042"));
        assert_eq!(exp_id("E-142").as_deref(), Some("e0142"));
        assert_eq!(exp_id("exp-0042").as_deref(), Some("e0042"));
        assert_eq!(exp_id("e0004").as_deref(), Some("e0004"));
        assert_eq!(exp_id("eat"), None);
        assert_eq!(exp_id("titanic"), None);
    }

    #[test]
    fn ranking() {
        let it = items();
        let r = rank(&it, "tit", &[], 10);
        assert_eq!(r[0].id, "comp:titanic");
        let mut it2 = it.clone();
        it2.insert(0, Item::new("action:zoom.in", Kind::Action, "Zoom in", "action"));
        it2.push(Item::new("setting:appearance.zoom", Kind::Setting, "Zoom", "Appearance"));
        assert_eq!(rank(&it2, "zoom", &[], 10)[0].id, "setting:appearance.zoom", "an exact title wins");
        let r = rank(&it, "theme", &[], 10);
        assert_eq!(r[0].id, "setting:appearance.theme");
        // A typed experiment id jumps straight to it.
        let r = rank(&it, "e42", &[], 10);
        assert_eq!(r[0].id, "exp:titanic:e0042");
        // Recents first on an empty query, in recency order.
        let recent = vec!["setting:appearance.theme".to_string(), "comp:house-prices".to_string()];
        let r = rank(&it, "", &recent, 10);
        assert_eq!(r[0].id, "setting:appearance.theme");
        assert_eq!(r[1].id, "comp:house-prices");
        // A recent boost breaks near ties.
        let r = rank(&it, "t", &["setting:appearance.transcript_width".to_string()], 10);
        assert_eq!(r[0].id, "setting:appearance.transcript_width");
        assert!(rank(&it, "zzzz", &[], 10).is_empty());
    }
}
