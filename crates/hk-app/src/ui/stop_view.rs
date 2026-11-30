//! "Where did it stop?" (docs/app-visual.md (e)): an experiment's checks as a path of nodes
//! across three bands (Local, On Kaggle, Decision), the failing check outlined with its
//! numbers, and the champion's number under each check it has one for (the parallel path).
//! The same checks stay as text in the detail below; this is the glance.

use super::*;
use crate::fmt;
use hk_proto::Check;
use hk_ui::viz::strip::marks;
use hk_ui::viz::{Shape, Status};
use iced::widget::column;
use iced::{Alignment, Length};

/// The glyph of a check: pass is a plain square in secondary text, a failure takes its
/// outcome's glyph (refuted, blocked or failed), running and pending their own.
pub fn check_mark(c: &Check, vs: &hk_ui::viz::VizStyle) -> (Shape, [u8; 3]) {
    match c.state.as_str() {
        "pass" => (Shape::Square, vs.muted),
        "fail" => {
            let st = if c.detail.starts_with("refuted") {
                Status::Refuted
            } else if c.detail.starts_with("blocked") {
                Status::Blocked
            } else {
                Status::Failed
            };
            (st.shape(), vs.rgb(st))
        }
        "running" => (Status::Running.shape(), vs.rgb(Status::Running)),
        "pending" => (Status::Queued.shape(), vs.rgb(Status::Queued)),
        _ => (Shape::HollowSquare, vs.faint),
    }
}

fn number(v: f64) -> String {
    if v != 0.0 && (v.abs() < 1e-3 || v.abs() >= 1e5) {
        format!("{v:.3e}")
    } else if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.4}")
    }
}

/// "0.50 ≥ 0.80" style: the value against its bar.
pub fn value_line(c: &Check) -> String {
    let unit = c.unit.as_deref().map(|u| if u == "s" { String::new() } else { format!(" {u}") }).unwrap_or_default();
    let v = match (c.value, c.unit.as_deref()) {
        (Some(v), Some("s")) => fmt::span(v.round() as i64),
        (Some(v), _) => format!("{}{unit}", number(v)),
        (None, _) => String::new(),
    };
    match (c.threshold, c.cmp.as_deref()) {
        (Some(t), Some(op)) if !v.is_empty() => {
            let op = match op {
                "<=" => "≤",
                ">=" => "≥",
                o => o,
            };
            format!("{v} {op} {}", number(t))
        }
        _ => v,
    }
}

pub fn stopped(checks: &[Check]) -> String {
    match checks.iter().find(|c| c.state == "fail") {
        Some(c) if c.detail.is_empty() => format!("Stopped at {}", c.label),
        Some(c) => format!("Stopped at {}: {}", c.label, c.detail),
        None if checks.iter().any(|c| c.state == "running") => "Running".into(),
        None => "Passed every check it reached".into(),
    }
}

pub fn stop_diagram<'a>(app: &'a App, checks: &'a [Check]) -> El<'a> {
    let tk = &app.tk;
    let vs = theme::viz_style(tk);
    let failing = checks.iter().position(|c| c.state == "fail");
    let mut bands = row![].spacing(6).align_y(Alignment::Start);
    for (band, title) in [("local", "Local"), ("kaggle", "On Kaggle"), ("decision", "Decision")] {
        let in_band: Vec<(usize, &Check)> = checks.iter().enumerate().filter(|(_, c)| c.band == band).collect();
        if in_band.is_empty() {
            continue;
        }
        let mut nodes = row![].spacing(0).align_y(Alignment::Start);
        for (k, (i, c)) in in_band.iter().enumerate() {
            if k > 0 {
                // The path between two checks: a hairline at the glyphs' height.
                nodes = nodes.push(container(container(Space::new()).width(14).height(1).style(theme::rule(tk))).padding(pad(9.0, 0.0, 0.0, 0.0)));
            }
            let (shape, col) = check_mark(c, &vs);
            let mark: El<'a> = if c.items.is_empty() {
                marks(vec![(shape, col)], vs).into()
            } else {
                // Salts: one mark per salt, by index (pass/fail only).
                let m: Vec<(Shape, [u8; 3])> = c.items.iter().map(|x| if x.ok { (Shape::Square, vs.muted) } else { (Status::Failed.shape(), vs.rgb(Status::Failed)) }).collect();
                let mut mk = marks(m, vs);
                mk.gap = 0.0;
                mk.into()
            };
            let fg = if c.state == "skip" || c.state == "pending" { tk.faint } else { tk.text };
            let mut node = column![mark, small(tk, c.label.clone()).color(fg)].spacing(2);
            let vl = value_line(c);
            if !vl.is_empty() {
                node = node.push(num(tk, vl).size(tk.label).color(if Some(*i) == failing { tk.text } else { tk.muted }));
            }
            if let Some(cv) = c.champion_value {
                node = node.push(num(tk, format!("champion {}", number(cv))).size(tk.label).color(tk.muted));
            }
            let node: El<'a> = if Some(*i) == failing {
                container(node).padding([4, 6]).style(theme::outlined(tk, hk_ui::viz::c(vs.rgb(Status::Failed)))).into()
            } else {
                container(node).padding([4, 6]).into()
            };
            nodes = nodes.push(node);
        }
        let body = column![label(tk, title), nodes].spacing(4);
        bands = bands.push(container(body).padding([8, 10]).style(theme::band(tk)));
    }
    let head = row![label(tk, "Where it stopped"), small(tk, stopped(checks)).color(if failing.is_some() { tk.text } else { tk.muted })].spacing(12).align_y(Alignment::Center);
    // Bands wrap onto a new line in a narrow pane (no horizontal scrolling).
    column![head, bands.wrap()].spacing(8).width(Length::Fill).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ck(state: &str, value: Option<f64>, threshold: Option<f64>, cmp: Option<&str>) -> Check {
        Check { stage: "p_better".into(), label: "P(better)".into(), band: "decision".into(), state: state.into(), value, threshold, cmp: cmp.map(String::from), ..Default::default() }
    }

    #[test]
    fn lines_and_marks() {
        assert_eq!(value_line(&ck("fail", Some(0.5), Some(0.8), Some(">="))), "0.5000 ≥ 0.8000");
        assert_eq!(value_line(&ck("pass", Some(41.9), Some(42.33), Some("<="))), "41.9000 ≤ 42.3300");
        assert_eq!(value_line(&ck("pass", Some(2e-9), Some(1e-9), Some(">"))), "2.000e-9 > 1.000e-9");
        assert_eq!(value_line(&ck("pass", None, Some(1.0), Some(">"))), "");
        let vs = hk_ui::viz::VizStyle::new(true);
        let mut f = ck("fail", None, None, None);
        f.detail = "refuted: target encoding leaks".into();
        assert_eq!(check_mark(&f, &vs).0, Status::Refuted.shape());
        f.detail = "lint: .cuda()".into();
        assert_eq!(check_mark(&f, &vs), (Status::Failed.shape(), vs.rgb(Status::Failed)));
        assert_eq!(check_mark(&ck("skip", None, None, None), &vs).0, Shape::HollowSquare);
        let mut v = vec![ck("pass", None, None, None), ck("fail", None, None, None)];
        v[1].detail = "P(better) 0.50 below the 0.80 required".into();
        assert_eq!(stopped(&v), "Stopped at P(better): P(better) 0.50 below the 0.80 required");
        assert_eq!(stopped(&v[..1]), "Passed every check it reached");
    }
}
