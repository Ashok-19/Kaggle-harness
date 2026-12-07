//! Compact result-card renderer and kernel-log cleaner (docs/token-efficiency.md P0 §4).
//!
//! A card is rendered header first, in a fixed field order, with per-field truncation: the
//! acceptance result, scores and flags are always present; long free text (idea, notes, log tail)
//! is cut field by field, never by cutting the whole serialized card (the old front truncation
//! lost the acceptance block). Known kernel noise is stripped with deterministic regexes.

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// Default budget for a card inside a brief.
pub const BRIEF_CARD_CHARS: usize = 8000;

struct Noise {
    ansi: Regex,
    warn: Regex,
    nbconvert: Regex,
    pip: Regex,
    tqdm: Regex,
    hk_lines: Regex,
}

fn noise() -> &'static Noise {
    static N: OnceLock<Noise> = OnceLock::new();
    N.get_or_init(|| Noise {
        ansi: Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").unwrap(),
        // `<path>/(dist|site)-packages/<file>.py:<line>: SomeWarning: ...` (followed by the source line).
        warn: Regex::new(r"^\S*(?:dist|site)-packages/\S+\.py:\d+: (?:Syntax|Deprecation|Future|User|Runtime|Pending)?Warning: ").unwrap(),
        nbconvert: Regex::new(r"^\[(?:NbConvertApp|IPKernelApp|TerminalIPythonApp)\]").unwrap(),
        pip: Regex::new(
            r"^(?:\[notice\]|WARNING: Running pip as|Requirement already satisfied|Collecting |Downloading |\s+Downloading |\s+Using cached|Using cached|Installing collected packages|Successfully installed|Successfully built|Building wheels? for|\s+Building wheel|Created wheel for|Stored in directory|Attempting uninstall|\s+Found existing installation|\s+Uninstalling |\s+Successfully uninstalled|Looking in indexes|ERROR: pip's dependency resolver)",
        )
        .unwrap(),
        // tqdm-style bars: " 45%|████▌     | 45/100 [00:01<00:02, 30.1it/s]"
        tqdm: Regex::new(r"\d+%\|[^|]*\|\s*\d+(?:\.\d+)?[kMG]?/\d+(?:\.\d+)?[kMG]?\s*\[").unwrap(),
        hk_lines: Regex::new(r"^\s*HK_(?:REPORT|RESULT) ").unwrap(),
    })
}

/// Strip known kernel noise: ANSI codes, carriage-return progress overwrites, library
/// SyntaxWarnings (with their echoed source line), nbconvert chatter, pip notices and tqdm bars.
/// Blank-line runs collapse to one. Deterministic; unknown lines are kept.
pub fn clean_log(s: &str) -> String {
    let n = noise();
    let s = n.ansi.replace_all(s, "");
    let mut out: Vec<&str> = Vec::new();
    let mut skip_source_line = false;
    for raw in s.lines() {
        // A progress bar redrawn with \r: keep only the final state of the line.
        let line = raw.rsplit('\r').next().unwrap_or(raw);
        if skip_source_line {
            skip_source_line = false;
            if line.starts_with(' ') || line.starts_with('\t') {
                continue;
            }
        }
        if n.warn.is_match(line) {
            skip_source_line = true;
            continue;
        }
        if n.nbconvert.is_match(line) || n.pip.is_match(line) || n.tqdm.is_match(line) {
            continue;
        }
        if line.trim().is_empty() && out.last().map_or(true, |l| l.trim().is_empty()) {
            continue;
        }
        out.push(line);
    }
    while out.last().map_or(false, |l| l.trim().is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// `clean_log` plus removal of `HK_REPORT`/`HK_RESULT` lines (the card already shows them as fields).
pub fn clean_card_log(s: &str) -> String {
    let n = noise();
    clean_log(s).lines().filter(|l| !n.hk_lines.is_match(l)).collect::<Vec<_>>().join("\n")
}

/// Cut `s` to at most `max` chars, keeping the head, with an explicit marker.
pub fn cut_head(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(12);
    let mut t: String = s.chars().take(keep).collect();
    t.push_str(&format!(" …[+{} ch]", n - keep));
    t
}

/// Keep the last `max` chars of `s` (cut at a line boundary when possible), with a marker.
pub fn cut_tail(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(14);
    let skip = n - keep;
    let t: String = s.chars().skip(skip).collect();
    let t = match t.find('\n') {
        Some(i) if i < t.len() / 2 => t[i + 1..].to_string(),
        _ => t,
    };
    format!("[…{} ch cut]\n{t}", n - t.chars().count())
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Compact number: integers as integers, others with up to 5 decimals (trailing zeros dropped).
pub fn num(v: &Value) -> String {
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            let s = format!("{f:.5}");
            let s = s.trim_end_matches('0').trim_end_matches('.');
            if s == "-0" { "0".into() } else { s.to_string() }
        }
        Value::Null => "-".into(),
        Value::String(s) => one_line(s),
        other => other.to_string(),
    }
}

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64())
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str()).filter(|x| !x.trim().is_empty())
}

/// The one-line header: exp, status, holdout/score, gain, acceptance, champion/banked, family, flags.
pub fn header(card: &Value) -> String {
    let mut h = format!("{} {}", s(card, "exp").unwrap_or("?"), s(card, "status").unwrap_or("?"));
    if let Some(x) = f(card, "holdout") {
        h.push_str(&format!(" | holdout {x:.5}"));
        if let Some(sm) = f(card, "smoke_holdout") {
            if (sm - x).abs() > 1e-12 {
                h.push_str(&format!(" (smoke {sm:.5})"));
            }
        }
    }
    if let Some(g) = f(card, "gain_vs_champion") {
        h.push_str(&format!(" | gain {g:+.5}"));
        if let Some(p) = s(card, "previous_champion") {
            h.push_str(&format!(" vs {p}"));
        }
    }
    if let Some(a) = card.get("acceptance").filter(|a| a.is_object()) {
        let acc = a.get("accept").and_then(|x| x.as_bool()).map(|b| if b { "accept" } else { "reject" }).unwrap_or("?");
        h.push_str(&format!(" | acceptance {acc}"));
        if let Some(p) = f(a, "p_better") {
            h.push_str(&format!(" P {p:.3}"));
        }
        if let Some(ci) = a.get("ci").and_then(|c| c.as_array()) {
            if let (Some(lo), Some(hi)) = (ci.first().and_then(|x| x.as_f64()), ci.get(1).and_then(|x| x.as_f64())) {
                h.push_str(&format!(" CI [{lo:+.4},{hi:+.4}]"));
            }
        }
        if let Some(rp) = f(card, "required_p_better") {
            h.push_str(&format!(" (need P≥{rp:.2})"));
        }
    }
    let mut flags = vec![];
    if card.get("champion").and_then(|x| x.as_bool()) == Some(true) {
        flags.push("CHAMPION".to_string());
    }
    if card.get("banked").and_then(|x| x.as_bool()) == Some(true) {
        flags.push("banked".to_string());
    }
    if let Some(fam) = s(card, "family") {
        flags.push(format!("family {}", cut_head(&one_line(fam), 40)));
    }
    if let Some(t) = card.get("public_twin").filter(|t| t.is_object()) {
        if let Some(c) = s(t, "class").filter(|c| *c != "clear") {
            flags.push(format!("public-{c} {}", s(t, "ref").unwrap_or("?")));
        }
    }
    if s(card, "provenance_note").is_some() {
        flags.push("provenance-note".into());
    }
    if let Some(b) = card.get("blend_value").filter(|b| b.is_object()) {
        if let Some(p) = f(b, "p_better") {
            flags.push(format!("blend P {p:.3}"));
        }
    }
    if !flags.is_empty() {
        h.push_str(" | ");
        h.push_str(&flags.join(", "));
    }
    h
}

fn reports_line(card: &Value) -> Option<String> {
    let arr = card.get("reports")?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut parts = vec![];
    for r in arr {
        if let Some(o) = r.as_object() {
            parts.push(o.iter().map(|(k, v)| format!("{k}={}", num(v))).collect::<Vec<_>>().join(" "));
        }
    }
    Some(parts.join(" ; "))
}

/// Render a result card in at most `budget` chars (the header is always kept whole).
pub fn render(card: &Value, budget: usize) -> String {
    let head = header(card);
    // (label, text, cap, shrink priority: lower shrinks first)
    let mut fields: Vec<(&str, String, usize, u8)> = vec![];
    if let Some(i) = s(card, "idea") {
        fields.push(("idea", one_line(i), 420, 2));
    }
    if let Some(p) = s(card, "parent") {
        fields.push(("parent", p.to_string(), 20, 9));
    }
    if let Some(a) = card.get("acceptance").and_then(|a| s(a, "detail")) {
        fields.push(("acceptance", one_line(a), 260, 8));
    }
    if let Some(r) = reports_line(card) {
        fields.push(("HK_REPORT", r, 600, 7));
    }
    if let Some(sc) = s(card, "spot_check") {
        fields.push(("spot check", one_line(sc), 120, 6));
    }
    if let Some(t) = card.get("public_twin").filter(|t| t.is_object()).and_then(|t| s(t, "rule")) {
        fields.push(("public twin", one_line(t), 160, 6));
    }
    if let Some(p) = s(card, "provenance_note") {
        fields.push(("provenance", one_line(p), 200, 6));
    }
    if let Some(fl) = s(card, "failure") {
        fields.push(("failure", one_line(fl), 500, 8));
    }
    if let Some(n) = s(card, "worker_notes") {
        fields.push(("worker notes", one_line(n), 700, 3));
    }
    let mut misc = vec![];
    if let Some(d) = card.get("debug_rounds").and_then(|x| x.as_u64()) {
        if d > 0 {
            misc.push(format!("debug rounds {d}"));
        }
    }
    if let Some(r) = f(card, "runtime_s") {
        misc.push(format!("runtime {r:.1}s"));
    }
    if let (Some(a), Some(b)) = (card.get("n_holdout").and_then(|x| x.as_u64()), card.get("n_test").and_then(|x| x.as_u64())) {
        misc.push(format!("n_holdout {a}, n_test {b}"));
    }
    if !misc.is_empty() {
        fields.push(("run", misc.join(", "), 120, 5));
    }
    let log = s(card, "log_tail").map(clean_card_log).filter(|l| !l.trim().is_empty());

    let fmt_fields = |fields: &[(&str, String, usize, u8)], caps: &[usize]| -> String {
        fields
            .iter()
            .zip(caps)
            .filter(|(_, c)| **c > 0)
            .map(|((l, t, _, _), c)| format!("- {l}: {}", cut_head(t, *c)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    // Field caps are sized for the old 2,400-character brief budget; a larger budget scales them
    // up so the extra room actually shows more of the idea, notes and log.
    let scale = (budget as f64 / 2400.0).max(1.0);
    let mut caps: Vec<usize> = fields.iter().map(|x| (x.2 as f64 * scale) as usize).collect();
    let mut log_cap = (900.0 * scale) as usize;
    let total = |caps: &[usize], log_cap: usize| -> usize {
        let body = fmt_fields(&fields, caps);
        head.len() + 1 + body.len() + log.as_ref().map(|l| 12 + l.chars().count().min(log_cap)).unwrap_or(0)
    };
    // Shrink: the log tail first, then fields by priority, halving each time.
    let mut guard = 0;
    while total(&caps, log_cap) > budget && guard < 64 {
        guard += 1;
        if log.is_some() && log_cap > 120 {
            log_cap /= 2;
            continue;
        }
        if log.is_some() && log_cap > 0 {
            log_cap = 0;
            continue;
        }
        let mut idx: Vec<usize> = (0..fields.len()).filter(|i| caps[*i] > 40).collect();
        idx.sort_by_key(|i| (fields[*i].3, std::cmp::Reverse(caps[*i])));
        match idx.first() {
            Some(&i) => caps[i] = (caps[i] / 2).max(40),
            None => break,
        }
    }
    let mut out = head;
    let body = fmt_fields(&fields, &caps);
    if !body.is_empty() {
        out.push('\n');
        out.push_str(&body);
    }
    if let Some(l) = log {
        if log_cap > 0 {
            out.push_str("\n- log tail:\n");
            out.push_str(&cut_tail(&l, log_cap));
        }
    }
    out
}

/// Render the card file of `exp` (or a short note when there is none).
pub fn render_file(path: &std::path::Path, budget: usize) -> String {
    match std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        Some(v) => render(&v, budget),
        None => "(no result card)".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn real_cards() -> Vec<(String, Value)> {
        let dir = crate::paths::home_dir().join(".local/share/kaggle-harness/comps/titanic/cards");
        let mut out = vec![];
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if let Ok(t) = std::fs::read_to_string(e.path()) {
                if let Ok(v) = serde_json::from_str(&t) {
                    out.push((e.file_name().to_string_lossy().to_string(), v));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    const NOISY: &str = "HK_REPORT {\"cv_mean\": 0.81}\n\n\
HK_RESULT {\"exp\": \"e0005\", \"ok\": true}\n\
/usr/local/lib/python3.13/dist-packages/mistune.py:435: SyntaxWarning: invalid escape sequence '\\|'\n  cells[i][c] = re.sub('\\\\\\\\\\|', '|', cell)\n\
/usr/local/lib/python3.13/dist-packages/nbconvert/filters/filter_links.py:36: SyntaxWarning: invalid escape sequence '\\_'\n  text = re.sub(r'_', '\\_', text) # Escape underscores in display text\n\
[NbConvertApp] Converting notebook __script__.ipynb to html\n[NbConvertApp] Writing 340553 bytes to __results__.html\n\
\x1b[31mTraceback (most recent call last):\x1b[0m\n  File \"x.py\", line 3\nValueError: bad shape\n\
Requirement already satisfied: numpy in /usr/lib\n[notice] A new release of pip is available\n\
 10%|█         | 10/100 [00:01<00:09, 9.5it/s]\r100%|██████████| 100/100 [00:10<00:00, 9.9it/s]\n\
epoch 3 loss 0.41\n";

    #[test]
    fn noise_is_stripped_and_signal_kept() {
        let c = clean_log(NOISY);
        for gone in ["SyntaxWarning", "re.sub(", "NbConvertApp", "\x1b[", "Requirement already", "[notice]", "it/s]"] {
            assert!(!c.contains(gone), "{gone} survived:\n{c}");
        }
        for kept in ["HK_REPORT", "HK_RESULT", "Traceback (most recent call last):", "ValueError: bad shape", "  File \"x.py\", line 3", "epoch 3 loss 0.41"] {
            assert!(c.contains(kept), "{kept} lost:\n{c}");
        }
        let cc = clean_card_log(NOISY);
        assert!(!cc.contains("HK_REPORT") && !cc.contains("HK_RESULT") && cc.contains("ValueError"), "{cc}");
        assert!(!c.contains("\n\n\n"));
    }

    #[test]
    fn real_cards_render_header_first_and_strip_noise() {
        let cards = real_cards();
        if cards.is_empty() {
            eprintln!("skip: no real titanic cards");
            return;
        }
        for (name, v) in &cards {
            let raw_tail = v["log_tail"].as_str().unwrap_or("");
            let r = render(v, BRIEF_CARD_CHARS);
            assert!(r.len() <= BRIEF_CARD_CHARS + 40, "{name}: {} chars", r.len());
            let first = r.lines().next().unwrap();
            assert!(first.starts_with(v["exp"].as_str().unwrap()) && first.contains("holdout 0."), "{name}: {first}");
            assert!(!r.contains("SyntaxWarning") && !r.contains("NbConvertApp"), "{name}:\n{r}");
            if raw_tail.contains("SyntaxWarning") {
                // The noise was most of the raw tail.
                let cleaned = clean_card_log(raw_tail);
                assert!(cleaned.len() * 2 < raw_tail.len(), "{name}: {} vs {}", cleaned.len(), raw_tail.len());
            }
        }
        let e5 = cards.iter().find(|c| c.0 == "e0005.json");
        if let Some((_, v)) = e5 {
            // Even a tiny budget keeps the acceptance result (the old front-truncation bug).
            let r = render(v, 400);
            let h = r.lines().next().unwrap();
            assert!(h.contains("acceptance reject P 0.500") && h.contains("CI [+0.0000,+0.0000]") && h.contains("banked"), "{r}");
            let full = render(v, BRIEF_CARD_CHARS);
            assert!(full.contains("cv_diff=0.02809") && full.contains("p_better=0.998"), "{full}");
            assert!(full.contains("- worker notes: e0005 = e0004 WCG"), "{full}");
        }
    }

    #[test]
    fn brief_budget_shows_long_notes_and_logs() {
        let log: String = (0..2000).map(|i| format!("step {i}\n")).collect();
        let v = json!({"exp": "e0010", "status": "scored", "holdout": 0.5, "worker_notes": "n".repeat(5000), "log_tail": log});
        let r = render(&v, BRIEF_CARD_CHARS);
        assert!(r.len() <= BRIEF_CARD_CHARS + 40, "{}", r.len());
        assert!(r.matches('n').count() > 1500, "the larger brief budget shows more of the notes:\n{r}");
        assert!(r.matches("step").count() > 200, "and more of the log");
    }

    #[test]
    fn field_truncation_never_cuts_header() {
        let v = json!({"exp": "e0009", "status": "scored", "holdout": 0.5, "idea": "x".repeat(5000), "worker_notes": "n".repeat(5000),
            "log_tail": "line\n".repeat(2000), "acceptance": {"accept": true, "p_better": 0.91, "ci": [0.001, 0.02], "detail": "d"}, "champion": true});
        let r = render(&v, 1200);
        assert!(r.len() <= 1300, "{}", r.len());
        assert!(r.starts_with("e0009 scored | holdout 0.50000 | acceptance accept P 0.910 CI [+0.0010,+0.0200] | CHAMPION"), "{r}");
        assert!(r.contains("…[+"), "{r}");
        assert_eq!(num(&json!(0.028089887640449437)), "0.02809");
        assert_eq!(num(&json!(1.0)), "1");
        assert_eq!(num(&json!(179)), "179");
    }
}
