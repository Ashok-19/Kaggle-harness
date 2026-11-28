//! Metric registry (docs/serve-kickoff.md B): maps a quote from the competition's Evaluation
//! page to a metric the kit implements and its direction. Code decides the direction; the model
//! only quotes the page.

use crate::model::{Direction, Task};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MetricSpec {
    /// The kit's metric name (hk_kit.score / score_cell), or a descriptive name if unsupported.
    pub name: &'static str,
    pub direction: Direction,
    /// Tasks the metric makes sense for.
    pub tasks: &'static [Task],
    /// Implemented by the kit (hk_kit.py and score_cell.py).
    pub supported: bool,
    /// Lowercase phrases that name this metric on an Evaluation page. Longest match wins.
    pub aliases: &'static [&'static str],
}

use Direction::{Max, Min};
use Task::{Binary, Multiclass, Regression};

const CLS: &[Task] = &[Binary, Multiclass];
const BIN: &[Task] = &[Binary];
const REG: &[Task] = &[Regression];
const ALL: &[Task] = &[Binary, Multiclass, Regression];

pub const REGISTRY: &[MetricSpec] = &[
    MetricSpec { name: "accuracy", direction: Max, tasks: CLS, supported: true, aliases: &["accuracy", "classification accuracy", "percentage of passengers you correctly predict", "categorization accuracy"] },
    MetricSpec { name: "auc", direction: Max, tasks: BIN, supported: true, aliases: &["area under the roc curve", "area under the receiver operating characteristic", "roc auc", "roc-auc", "auc-roc", "auroc", "auc"] },
    MetricSpec { name: "logloss", direction: Min, tasks: CLS, supported: true, aliases: &["log loss", "logloss", "log-loss", "logarithmic loss", "cross-entropy", "cross entropy", "multi-class logarithmic loss"] },
    MetricSpec { name: "f1", direction: Max, tasks: BIN, supported: true, aliases: &["f1 score", "f1-score", "f-1 score", "f1", "f-score"] },
    MetricSpec { name: "rmse", direction: Min, tasks: REG, supported: true, aliases: &["root mean squared error", "root mean square error", "root-mean-squared-error", "rmse"] },
    MetricSpec { name: "rmsle", direction: Min, tasks: REG, supported: true, aliases: &["root mean squared logarithmic error", "root mean squared log error", "root mean square logarithmic error", "rmsle"] },
    MetricSpec { name: "mae", direction: Min, tasks: REG, supported: true, aliases: &["mean absolute error", "mae"] },
    MetricSpec { name: "mcrmse", direction: Min, tasks: REG, supported: true, aliases: &["mean columnwise root mean squared error", "mcrmse"] },
    // Known but not implemented by the kit: onboarding says "unsupported in M1".
    MetricSpec { name: "mse", direction: Min, tasks: REG, supported: false, aliases: &["mean squared error", "mse"] },
    MetricSpec { name: "r2", direction: Max, tasks: REG, supported: false, aliases: &["coefficient of determination", "r2 score", "r-squared", "r^2"] },
    MetricSpec { name: "mape", direction: Min, tasks: REG, supported: false, aliases: &["mean absolute percentage error", "mape"] },
    MetricSpec { name: "smape", direction: Min, tasks: REG, supported: false, aliases: &["symmetric mean absolute percentage error", "smape"] },
    MetricSpec { name: "qwk", direction: Max, tasks: CLS, supported: false, aliases: &["quadratic weighted kappa", "cohen's kappa", "qwk"] },
    MetricSpec { name: "mcc", direction: Max, tasks: BIN, supported: false, aliases: &["matthews correlation coefficient", "mcc"] },
    MetricSpec { name: "map@k", direction: Max, tasks: ALL, supported: false, aliases: &["mean average precision", "map@"] },
    MetricSpec { name: "pearson", direction: Max, tasks: REG, supported: false, aliases: &["pearson correlation", "pearson's r"] },
    MetricSpec { name: "spearman", direction: Max, tasks: REG, supported: false, aliases: &["spearman", "rank correlation"] },
];

pub fn by_name(name: &str) -> Option<&'static MetricSpec> {
    let n = name.trim().to_lowercase();
    REGISTRY.iter().find(|m| m.name == n)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric()
}

/// Does `hay` contain `needle` at word boundaries? (both lowercase)
fn contains_word(hay: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(i) = hay[from..].find(needle) {
        let s = from + i;
        let e = s + needle.len();
        let before = hay[..s].chars().next_back().map_or(true, |c| !is_word(c));
        let after = hay[e..].chars().next().map_or(true, |c| !is_word(c) || needle.ends_with('@'));
        if before && after {
            return true;
        }
        from = s + needle.len().max(1);
        while !hay.is_char_boundary(from) {
            from += 1;
        }
        if from >= hay.len() {
            break;
        }
    }
    false
}

/// The metric a quote names: the longest alias found (word-bounded) in the quote. If two
/// different metrics tie on the longest alias, the quote is ambiguous (None).
pub fn match_quote(quote: &str) -> Option<&'static MetricSpec> {
    let q = quote.to_lowercase();
    let mut best: Option<(&'static MetricSpec, usize)> = None;
    let mut tie = false;
    for m in REGISTRY {
        for a in m.aliases {
            if contains_word(&q, a) {
                match best {
                    Some((b, l)) if a.len() == l && b.name != m.name => tie = true,
                    Some((_, l)) if a.len() <= l => {}
                    _ => {
                        best = Some((m, a.len()));
                        tie = false;
                    }
                }
            }
        }
    }
    if tie {
        None
    } else {
        best.map(|(m, _)| m)
    }
}

/// Deterministic fallback: scan a page for the sentence that names a metric. Returns the metric
/// and the sentence (a verbatim substring of `page`). Ambiguous pages (two metrics) give None.
pub fn scan_page(page: &str) -> Option<(&'static MetricSpec, String)> {
    let mut found: Vec<(&'static MetricSpec, String)> = vec![];
    for sent in sentences(page) {
        if let Some(m) = match_quote(sent) {
            if !found.iter().any(|(f, _)| f.name == m.name) {
                found.push((m, sent.trim().to_string()));
            }
        }
    }
    if found.len() == 1 {
        found.pop()
    } else {
        None
    }
}

/// Sentence-ish slices of a text (verbatim substrings).
pub fn sentences(t: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let b = t.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        let end = c == b'\n' || ((c == b'.' || c == b'?' || c == b'!') && b.get(i + 1).map_or(true, |n| n.is_ascii_whitespace()));
        if end {
            let s = &t[start..=i];
            if !s.trim().is_empty() {
                out.push(s.trim());
            }
            start = i + 1;
        }
    }
    if start < t.len() && !t[start..].trim().is_empty() {
        out.push(t[start..].trim());
    }
    out
}

/// Task type from the target's dtype and cardinality (probe kernel), cross-checked with the metric.
pub fn task_from_target(dtype: &str, nunique: u64, metric: Option<&MetricSpec>) -> Task {
    let d = dtype.to_lowercase();
    let t = if nunique == 2 {
        Task::Binary
    } else if d.starts_with("float") && nunique > 30 {
        Task::Regression
    } else if (d.starts_with("int") || d == "object" || d == "bool" || d == "category" || d == "string") && nunique <= 50 {
        Task::Multiclass
    } else {
        Task::Regression
    };
    match metric {
        // A regression metric on a 2-valued target is still regression (rare, but the metric wins).
        Some(m) if !m.tasks.contains(&t) && m.tasks.len() == 1 => m.tasks[0],
        _ => t,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_map_to_metric_and_direction() {
        let m = match_quote("Your score is the percentage of passengers you correctly predict. This is known as accuracy.").unwrap();
        assert_eq!((m.name, m.direction), ("accuracy", Max));
        let m = match_quote("Submissions are evaluated on area under the ROC curve between the predicted probability and the observed target.").unwrap();
        assert_eq!((m.name, m.direction), ("auc", Max));
        let m = match_quote("evaluated on the Root Mean Squared Logarithmic Error (RMSLE)").unwrap();
        assert_eq!((m.name, m.direction), ("rmsle", Min), "longest alias wins over rmse");
        assert_eq!(match_quote("Submissions are scored on the root mean squared error.").unwrap().name, "rmse");
        assert_eq!(match_quote("multi-class logarithmic loss").unwrap().direction, Min);
        let q = match_quote("quadratic weighted kappa").unwrap();
        assert!(!q.supported && q.direction == Max);
        // Word boundaries: "maestro" is not MAE, "faucet" is not AUC.
        assert!(match_quote("the maestro of the faucet").is_none());
        assert!(match_quote("nothing about scoring here").is_none());
        assert_eq!(by_name("LogLoss").unwrap().name, "logloss");
    }

    #[test]
    fn page_scan_is_verbatim_and_refuses_ambiguity() {
        let page = "Goal\nPredict survival.\nMetric\nYour score is the percentage of passengers you correctly predict. This is known as accuracy.\nSubmission File";
        let (m, s) = scan_page(page).unwrap();
        assert_eq!(m.name, "accuracy");
        assert!(page.contains(&s));
        assert!(scan_page("Public: AUC.\nPrivate: log loss.").is_none());
    }

    #[test]
    fn task_type_from_dtype() {
        assert_eq!(task_from_target("int64", 2, by_name("accuracy")), Task::Binary);
        assert_eq!(task_from_target("int64", 7, by_name("accuracy")), Task::Multiclass);
        assert_eq!(task_from_target("float64", 5000, by_name("rmse")), Task::Regression);
        assert_eq!(task_from_target("int64", 2, by_name("rmse")), Task::Regression);
    }
}
