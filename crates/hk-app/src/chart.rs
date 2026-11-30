//! The CV vs LB chart's model (docs/app-plan.md "Competition chart", app-polish "Data"):
//! scales, ticks, ranges, the log axis and hit-testing. Pure and tested; the widget in
//! `ui::chart_view` only draws it.
//!
//! What is drawn: a best-so-far CV step line, a scatter of every experiment by outcome (each
//! outcome has its own marker shape as well as a colour-blind-safe colour), LB dots, the
//! CV→LB gap band, shaded paused and suspended spans and plan/phase/champion markers.

use hk_proto::Series;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Range {
    H24,
    #[default]
    D7,
    All,
}

impl Range {
    pub const ALL: [Range; 3] = [Range::H24, Range::D7, Range::All];

    pub fn key(self) -> &'static str {
        match self {
            Range::H24 => "24h",
            Range::D7 => "7d",
            Range::All => "all",
        }
    }

    pub fn parse(s: &str) -> Range {
        match s {
            "24h" => Range::H24,
            "all" => Range::All,
            _ => Range::D7,
        }
    }

    pub fn secs(self) -> Option<f64> {
        match self {
            Range::H24 => Some(86400.0),
            Range::D7 => Some(7.0 * 86400.0),
            Range::All => None,
        }
    }
}

/// An experiment's outcome; each has a marker shape (status is never colour alone).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    /// A new best when it ran: filled square.
    Champion,
    /// Scored: filled circle.
    Scored,
    /// Not scored (lint, smoke, timeout, ...): hollow circle, drawn on the bottom edge.
    Failed,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Champion => "new best",
            Outcome::Scored => "scored",
            Outcome::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub t: f64,
    /// None: not scored (drawn on the bottom edge).
    pub y: Option<f64>,
    pub exp: String,
    pub outcome: Outcome,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lb {
    pub t: f64,
    pub lb: f64,
    pub cv: Option<f64>,
    pub exp: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub t: f64,
    pub kind: String,
    pub label: String,
}

/// A series in seconds since the epoch, ready to scale.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Data {
    pub direction: String,
    pub metric: String,
    pub points: Vec<Point>,
    /// (t, best so far, exp) in time order.
    pub best: Vec<(f64, f64, String)>,
    pub lb: Vec<Lb>,
    pub paused: Vec<(f64, Option<f64>)>,
    pub suspended: Vec<(f64, Option<f64>)>,
    pub marks: Vec<Mark>,
    pub top3: Option<f64>,
    /// The public top-3 LB over time (t, value), a step line.
    pub frontier: Vec<(f64, f64)>,
    /// Exact-objective: the best public claim over time.
    pub claims: Vec<(f64, f64)>,
    /// "What we wanted" (`Comp.target_score`).
    pub target: Option<f64>,
    /// Exact-objective: each task's champion over time (log ratio, up is better).
    pub tasks: std::collections::BTreeMap<String, Vec<(f64, f64)>>,
}

fn ts(s: &str) -> Option<f64> {
    crate::fmt::parse_ts(s).map(|t| t.timestamp_millis() as f64 / 1000.0)
}

impl Data {
    pub fn from_series(s: &Series) -> Data {
        let mut points: Vec<Point> = s
            .points
            .iter()
            .filter_map(|p| {
                let t = ts(&p.ts)?;
                let scored = p.status == "scored" && p.holdout.is_some();
                let outcome = if !scored {
                    Outcome::Failed
                } else if p.champion {
                    Outcome::Champion
                } else {
                    Outcome::Scored
                };
                Some(Point {
                    t,
                    y: if scored { p.holdout } else { None },
                    exp: p.exp.clone(),
                    outcome,
                    status: p.status.clone(),
                })
            })
            .collect();
        points.sort_by(|a, b| a.t.total_cmp(&b.t));
        let mut best: Vec<(f64, f64, String)> = s
            .best
            .iter()
            .filter_map(|b| Some((ts(&b.ts)?, b.value, b.exp.clone())))
            .collect();
        best.sort_by(|a, b| a.0.total_cmp(&b.0));
        let lb =
            s.lb.iter()
                .filter_map(|l| {
                    Some(Lb {
                        t: ts(&l.ts)?,
                        lb: l.lb,
                        cv: l.holdout,
                        exp: l.exp.clone(),
                    })
                })
                .collect();
        let span = |v: &[hk_proto::Span]| {
            v.iter()
                .filter_map(|x| Some((ts(&x.start)?, x.end.as_deref().and_then(ts))))
                .collect()
        };
        let steps = |v: &[hk_proto::StepPoint]| -> Vec<(f64, f64)> {
            let mut o: Vec<(f64, f64)> = v.iter().filter_map(|x| Some((ts(&x.ts)?, x.value))).collect();
            o.sort_by(|a, b| a.0.total_cmp(&b.0));
            o
        };
        let marks = s
            .markers
            .iter()
            .filter_map(|m| {
                Some(Mark {
                    t: ts(&m.ts)?,
                    kind: m.kind.clone(),
                    label: m.label.clone(),
                })
            })
            .collect();
        Data {
            direction: s.direction.clone(),
            metric: s.metric.clone(),
            points,
            best,
            lb,
            paused: span(&s.paused),
            suspended: span(&s.suspended),
            marks,
            top3: s.top3_lb,
            frontier: steps(&s.frontier),
            claims: steps(&s.public_claims),
            target: s.target,
            tasks: s.tasks.iter().map(|(k, v)| (k.clone(), steps(v))).collect(),
        }
    }

    /// The scored values in the time window (for the y domain).
    fn values(&self, t0: f64, t1: f64, lb: bool) -> Vec<f64> {
        let mut v: Vec<f64> = self
            .points
            .iter()
            .filter(|p| p.t >= t0 && p.t <= t1)
            .filter_map(|p| p.y)
            .collect();
        if lb {
            v.extend(
                self.lb
                    .iter()
                    .filter(|l| l.t >= t0 && l.t <= t1)
                    .map(|l| l.lb),
            );
        }
        // The best line entering the window from the left.
        if let Some(b) = self.best.iter().rev().find(|b| b.0 <= t0) {
            v.push(b.1);
        }
        // The frontier in the window (and the value it enters with).
        v.extend(self.frontier.iter().filter(|f| f.0 >= t0 && f.0 <= t1).map(|f| f.1));
        if let Some(f) = self.frontier.iter().rev().find(|f| f.0 <= t0) {
            v.push(f.1);
        }
        // The target only when it is near the data (a far-off target would flatten the plot;
        // the legend and the Overview still show it).
        if let (Some(tv), false) = (self.target, v.is_empty()) {
            let (lo, hi) = v.iter().fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(*x), b.max(*x)));
            let span = (hi - lo).max(hi.abs() * 0.02);
            if tv >= lo - span && tv <= hi + span {
                v.push(tv);
            }
        }
        v
    }

    /// Experiments started in the last 24 h before `now` (the overview's "experiments/24 h").
    pub fn count_since(&self, now: f64, secs: f64) -> usize {
        self.points
            .iter()
            .filter(|p| p.t > now - secs && p.t <= now)
            .count()
    }

    /// The last experiment's time.
    pub fn last_t(&self) -> Option<f64> {
        self.points.last().map(|p| p.t)
    }

    pub fn has_positive_values(&self) -> bool {
        let mut any = false;
        for v in self
            .points
            .iter()
            .filter_map(|p| p.y)
            .chain(self.lb.iter().map(|l| l.lb))
        {
            if v <= 0.0 {
                return false;
            }
            any = true;
        }
        any
    }
}

/// Options the user toggles (app-polish: range, log axis, LB dots, gap band).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opts {
    pub range: Range,
    pub log: bool,
    pub lb: bool,
    pub gap: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            range: Range::D7,
            log: false,
            lb: true,
            gap: true,
        }
    }
}

/// Maps time and score to pixels inside `plot` (x, y, w, h).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    pub t0: f64,
    pub t1: f64,
    pub y0: f64,
    pub y1: f64,
    pub log: bool,
    pub plot: (f32, f32, f32, f32),
}

impl Scale {
    /// Fit the data in the window ending at `now` (or covering everything for `all`).
    pub fn fit(d: &Data, o: &Opts, now: f64, plot: (f32, f32, f32, f32)) -> Scale {
        let first = d
            .points
            .first()
            .map(|p| p.t)
            .into_iter()
            .chain(d.lb.first().map(|l| l.t))
            .fold(f64::INFINITY, f64::min);
        let (t0, t1) = match o.range.secs() {
            Some(s) => (now - s, now),
            None if first.is_finite() => {
                let last = d
                    .points
                    .iter()
                    .map(|p| p.t)
                    .chain(d.lb.iter().map(|l| l.t))
                    .fold(f64::NEG_INFINITY, f64::max)
                    .max(now.min(first + 3600.0));
                let pad = ((now.max(last) - first) * 0.03).max(60.0);
                (first - pad, now.max(last) + pad)
            }
            None => (now - 86400.0, now),
        };
        let log = o.log && d.has_positive_values();
        let vals = d.values(t0, t1, o.lb);
        let (mut lo, mut hi) = vals
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
                (a.min(*v), b.max(*v))
            });
        if !lo.is_finite() {
            (lo, hi) = (0.0, 1.0);
        }
        if log {
            let (a, b) = (lo.ln(), hi.ln());
            let pad = ((b - a) * 0.08).max(0.002);
            (lo, hi) = ((a - pad).exp(), (b + pad).exp());
        } else {
            let span = hi - lo;
            let pad = if span <= 1e-12 {
                (hi.abs() * 0.01).max(0.005)
            } else {
                span * 0.08
            };
            (lo, hi) = (lo - pad, hi + pad);
        }
        Scale {
            t0,
            t1: t1.max(t0 + 1.0),
            y0: lo,
            y1: hi,
            log,
            plot,
        }
    }

    fn fy(&self, v: f64) -> f64 {
        if self.log {
            v.max(1e-300).ln()
        } else {
            v
        }
    }

    pub fn x(&self, t: f64) -> f32 {
        let (x, _, w, _) = self.plot;
        x + (((t - self.t0) / (self.t1 - self.t0)) as f32) * w
    }

    pub fn y(&self, v: f64) -> f32 {
        let (_, y, _, h) = self.plot;
        let (a, b) = (self.fy(self.y0), self.fy(self.y1));
        let f = ((self.fy(v) - a) / (b - a).max(1e-300)) as f32;
        y + h - f * h
    }

    /// Pixel → (time, value).
    pub fn inv(&self, px: f32, py: f32) -> (f64, f64) {
        let (x, y, w, h) = self.plot;
        let t = self.t0 + ((px - x) / w.max(1.0)) as f64 * (self.t1 - self.t0);
        let f = ((y + h - py) / h.max(1.0)) as f64;
        let (a, b) = (self.fy(self.y0), self.fy(self.y1));
        let v = a + f * (b - a);
        (t, if self.log { v.exp() } else { v })
    }

    pub fn contains_t(&self, t: f64) -> bool {
        t >= self.t0 && t <= self.t1
    }

    /// The bottom edge, where unscored experiments sit.
    pub fn floor_y(&self) -> f32 {
        self.plot.1 + self.plot.3 - 3.0
    }

    /// Value ticks: "nice" steps on a linear axis; a few round values on a log axis.
    pub fn y_ticks(&self, n: usize) -> Vec<f64> {
        if self.log {
            let (a, b) = (self.y0.ln(), self.y1.ln());
            return (0..=n.max(1))
                .map(|i| (a + (b - a) * i as f64 / n.max(1) as f64).exp())
                .map(|v| round_sig(v, 3))
                .collect();
        }
        nice_ticks(self.y0, self.y1, n)
    }

    /// Time ticks at round hours or days.
    pub fn t_ticks(&self, n: usize) -> Vec<f64> {
        let span = self.t1 - self.t0;
        let steps = [
            600.0,
            1800.0,
            3600.0,
            3.0 * 3600.0,
            6.0 * 3600.0,
            12.0 * 3600.0,
            86400.0,
            2.0 * 86400.0,
            7.0 * 86400.0,
            14.0 * 86400.0,
            30.0 * 86400.0,
        ];
        let step = steps
            .iter()
            .copied()
            .find(|s| span / s <= n as f64)
            .unwrap_or(span / n.max(1) as f64);
        // Align days to local midnight.
        let off = chrono::Local::now().offset().local_minus_utc() as f64;
        let mut t = ((self.t0 + off) / step).ceil() * step - off;
        let mut v = vec![];
        while t <= self.t1 && v.len() < 40 {
            v.push(t);
            t += step;
        }
        v
    }
}

fn round_sig(v: f64, d: i32) -> f64 {
    if v == 0.0 {
        return 0.0;
    }
    let m = 10f64.powi(d - 1 - v.abs().log10().floor() as i32);
    (v * m).round() / m
}

/// Round ticks covering [lo, hi], about `n` of them (1, 2, 2.5, 5 × 10^k steps).
pub fn nice_ticks(lo: f64, hi: f64, n: usize) -> Vec<f64> {
    if !(hi > lo) || n == 0 {
        return vec![lo];
    }
    let raw = (hi - lo) / n as f64;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap_or(10.0 * mag);
    let mut t = (lo / step).ceil() * step;
    let mut v = vec![];
    while t <= hi + step * 1e-9 && v.len() < 50 {
        v.push((t / step).round() * step);
        t += step;
    }
    v
}

/// A label for a tick at `step`: enough decimals to tell neighbours apart.
pub fn tick_label(v: f64, ticks: &[f64]) -> String {
    let step = ticks
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(f64::INFINITY, f64::min);
    // Enough decimals that the step itself is exact (0.025 → 3).
    let d = if step.is_finite() && step > 0.0 {
        (0..=6)
            .find(|d| ((step * 10f64.powi(*d)) - (step * 10f64.powi(*d)).round()).abs() < 1e-6)
            .unwrap_or(6) as usize
    } else {
        3
    };
    format!("{v:.d$}", d = d.min(6))
}

pub fn time_label(t: f64, step_hint: f64) -> String {
    let Some(dt) = chrono::DateTime::from_timestamp(t as i64, 0) else {
        return String::new();
    };
    let l = dt.with_timezone(&chrono::Local);
    if step_hint >= 86400.0 {
        l.format("%-d %b").to_string()
    } else if step_hint <= 0.0 {
        l.format("%a %-d %b %H:%M").to_string()
    } else {
        l.format("%H:%M").to_string()
    }
}

/// What the cursor is over.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Point(usize),
    Lb(usize),
}

/// The nearest point or LB dot within `r` px of (px, py).
pub fn hit(d: &Data, s: &Scale, o: &Opts, px: f32, py: f32, r: f32) -> Option<Hit> {
    let mut best: Option<(f32, Hit)> = None;
    let mut consider = |dist: f32, h: Hit| {
        if dist <= r && best.as_ref().map_or(true, |b| dist < b.0) {
            best = Some((dist, h));
        }
    };
    for (i, p) in d.points.iter().enumerate() {
        if !s.contains_t(p.t) {
            continue;
        }
        let (x, y) = (s.x(p.t), p.y.map(|v| s.y(v)).unwrap_or(s.floor_y()));
        consider(((x - px).powi(2) + (y - py).powi(2)).sqrt(), Hit::Point(i));
    }
    if o.lb {
        for (i, l) in d.lb.iter().enumerate() {
            if !s.contains_t(l.t) {
                continue;
            }
            let (x, y) = (s.x(l.t), s.y(l.lb));
            consider(((x - px).powi(2) + (y - py).powi(2)).sqrt(), Hit::Lb(i));
        }
    }
    best.map(|b| b.1)
}

/// The best-so-far value at time t (step line), if any experiment had scored by then.
pub fn best_at(d: &Data, t: f64) -> Option<f64> {
    d.best.iter().rev().find(|b| b.0 <= t).map(|b| b.1)
}

/// Points of the step line inside the window: horizontal then vertical segments, extended to
/// the window's right edge (or `now`).
pub fn step_path(d: &Data, s: &Scale, now: f64) -> Vec<(f64, f64)> {
    let mut v: Vec<(f64, f64)> = vec![];
    let start = best_at(d, s.t0);
    if let Some(b) = start {
        v.push((s.t0, b));
    }
    for (t, val, _) in d.best.iter().filter(|b| b.0 > s.t0 && b.0 <= s.t1) {
        if let Some(&(_, prev)) = v.last() {
            v.push((*t, prev));
        }
        v.push((*t, *val));
    }
    if let Some(&(_, last)) = v.last() {
        v.push((now.min(s.t1), last));
    }
    v
}

/// A compact sparkline of best-so-far (overview cards): values normalised to 0..1 at `n`
/// evenly spaced times across the series.
pub fn sparkline(d: &Data, now: f64, n: usize) -> Vec<Option<f32>> {
    let Some(first) = d
        .best
        .first()
        .map(|b| b.0)
        .or(d.points.first().map(|p| p.t))
    else {
        return vec![];
    };
    let t1 = now.max(first + 60.0);
    let vals: Vec<Option<f64>> = (0..n)
        .map(|i| best_at(d, first + (t1 - first) * i as f64 / (n.max(2) - 1) as f64))
        .collect();
    let (lo, hi) = vals
        .iter()
        .flatten()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
            (a.min(*v), b.max(*v))
        });
    let min = d.direction == "min";
    vals.into_iter()
        .map(|v| {
            v.map(|v| {
                let f = if hi > lo {
                    ((v - lo) / (hi - lo)) as f32
                } else {
                    1.0
                };
                // Up is better either way.
                if min {
                    1.0 - f
                } else {
                    f
                }
            })
        })
        .collect()
}

/// The colour-blind-safe palette (Okabe–Ito), one per role, for dark and light backgrounds.
pub struct Palette {
    pub best: [u8; 3],
    pub champion: [u8; 3],
    pub scored: [u8; 3],
    pub failed: [u8; 3],
    pub lb: [u8; 3],
    pub gap: [u8; 3],
    pub paused: [u8; 3],
    pub marker: [u8; 3],
}

pub fn palette(dark: bool) -> Palette {
    // The muted Okabe-Ito set with no orange-red (docs/app-restyle.md "Chart palette"): blue
    // #6F9EF5, teal #4FB39A, amber #D6A645, violet #A98EE0, pink #D77FA8, sky #63B8D9. Every
    // series also has its own marker shape. Light uses darker shades of the same hues.
    if dark {
        Palette {
            best: [0x6f, 0x9e, 0xf5],
            champion: [0xd6, 0xa6, 0x45],
            scored: [0x6f, 0x9e, 0xf5],
            failed: [0xd7, 0x7f, 0xa8],
            lb: [0x4f, 0xb3, 0x9a],
            gap: [0x4f, 0xb3, 0x9a],
            paused: [0x9c, 0x9c, 0x9c],
            marker: [0xa9, 0x8e, 0xe0],
        }
    } else {
        Palette {
            best: [0x25, 0x63, 0xc9],
            champion: [0x8a, 0x5d, 0x00],
            scored: [0x25, 0x63, 0xc9],
            failed: [0xb0, 0x4a, 0x7c],
            lb: [0x1f, 0x7a, 0x63],
            gap: [0x1f, 0x7a, 0x63],
            paused: [0x6b, 0x6b, 0x67],
            marker: [0x6e, 0x52, 0xb8],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hk_proto::{LbPoint, Marker, SeriesPoint, Span, StepPoint};

    fn series() -> Series {
        let p = |exp: &str, ts: &str, h: Option<f64>, st: &str, ch: bool| SeriesPoint {
            exp: exp.into(),
            ts: ts.into(),
            holdout: h,
            status: st.into(),
            champion: ch,
            family: None,
        };
        Series {
            slug: "t".into(),
            direction: "max".into(),
            metric: "accuracy".into(),
            points: vec![
                p("e1", "2026-11-28T00:00:00Z", Some(0.70), "scored", true),
                p("e2", "2026-11-28T01:00:00Z", None, "lint_failed", false),
                p("e3", "2026-11-28T02:00:00Z", Some(0.80), "scored", true),
                p("e4", "2026-11-28T03:00:00Z", Some(0.75), "scored", false),
            ],
            best: vec![
                StepPoint {
                    ts: "2026-11-28T00:00:00Z".into(),
                    value: 0.70,
                    exp: "e1".into(),
                },
                StepPoint {
                    ts: "2026-11-28T02:00:00Z".into(),
                    value: 0.80,
                    exp: "e3".into(),
                },
            ],
            lb: vec![LbPoint {
                exp: "e3".into(),
                ts: "2026-11-28T02:30:00Z".into(),
                lb: 0.78,
                holdout: Some(0.80),
            }],
            paused: vec![Span {
                start: "2026-11-28T01:10:00Z".into(),
                end: Some("2026-11-28T01:20:00Z".into()),
            }],
            suspended: vec![],
            markers: vec![Marker {
                ts: "2026-11-28T01:30:00Z".into(),
                kind: "plan".into(),
                label: "plan v2".into(),
            }],
            top3_lb: Some(0.82),
            ..Default::default()
        }
    }

    fn t(s: &str) -> f64 {
        super::ts(s).unwrap()
    }

    /// The frontier and per-task lines come through in time order; the target joins the y
    /// domain only when it is near the data.
    #[test]
    fn frontier_target_and_tasks() {
        let sp = |ts: &str, v: f64| StepPoint { ts: ts.into(), value: v, exp: String::new() };
        let mut s = series();
        s.frontier = vec![sp("2026-11-28T02:00:00Z", 0.86), sp("2026-11-28T00:00:00Z", 0.84)];
        s.tasks = [("a".to_string(), vec![sp("2026-11-28T01:00:00Z", 0.4)])].into();
        s.target = Some(0.85);
        let d = Data::from_series(&s);
        assert_eq!(d.frontier.iter().map(|x| x.1).collect::<Vec<_>>(), [0.84, 0.86]);
        assert_eq!(d.tasks["a"].len(), 1);
        let all = d.values(0.0, f64::MAX, false);
        assert!(all.contains(&0.85) && all.contains(&0.86));
        s.target = Some(5.0);
        assert!(!Data::from_series(&s).values(0.0, f64::MAX, false).contains(&5.0), "a far target doesn't flatten the plot");
    }

    #[test]
    fn converts_and_classifies() {
        let d = Data::from_series(&series());
        assert_eq!(d.points.len(), 4);
        assert_eq!(d.points[0].outcome, Outcome::Champion);
        assert_eq!(d.points[1].outcome, Outcome::Failed);
        assert_eq!(d.points[1].y, None);
        assert_eq!(d.points[3].outcome, Outcome::Scored);
        assert_eq!(d.paused.len(), 1);
        assert_eq!(d.marks[0].label, "plan v2");
        assert_eq!(best_at(&d, t("2026-11-28T01:00:00Z")), Some(0.70));
        assert_eq!(best_at(&d, t("2026-11-27T23:00:00Z")), None);
        assert_eq!(d.count_since(t("2026-11-28T03:30:00Z"), 2.0 * 3600.0), 2);
    }

    #[test]
    fn scales_map_both_ways() {
        let d = Data::from_series(&series());
        let now = t("2026-11-28T04:00:00Z");
        let o = Opts {
            range: Range::All,
            ..Default::default()
        };
        let s = Scale::fit(&d, &o, now, (50.0, 10.0, 500.0, 200.0));
        // Every scored value and the LB dot are inside the y domain, with padding.
        assert!(s.y0 < 0.70 && s.y1 > 0.80);
        assert!(s.t0 < t("2026-11-28T00:00:00Z") && s.t1 >= now);
        // Higher scores are higher on screen; inv undoes the mapping.
        assert!(s.y(0.8) < s.y(0.7));
        let (tt, v) = s.inv(s.x(t("2026-11-28T02:00:00Z")), s.y(0.8));
        assert!((tt - t("2026-11-28T02:00:00Z")).abs() < 1.0 && (v - 0.8).abs() < 1e-6);
        // A 24 h window ends at now.
        let s24 = Scale::fit(
            &d,
            &Opts {
                range: Range::H24,
                ..o
            },
            now,
            (0.0, 0.0, 100.0, 100.0),
        );
        assert_eq!(s24.t1, now);
        assert_eq!(s24.t0, now - 86400.0);
        assert_eq!(s24.x(now), 100.0);
    }

    #[test]
    fn log_axis_only_for_positive_values() {
        let d = Data::from_series(&series());
        let o = Opts {
            range: Range::All,
            log: true,
            ..Default::default()
        };
        let s = Scale::fit(&d, &o, t("2026-11-28T04:00:00Z"), (0.0, 0.0, 100.0, 100.0));
        assert!(s.log);
        let (_, v) = s.inv(50.0, s.y(0.75));
        assert!((v - 0.75).abs() < 1e-9);
        // The geometric midpoint sits in the middle of a log axis.
        let mid = (s.y0 * s.y1).sqrt();
        assert!((s.y(mid) - 50.0).abs() < 0.01);
        let mut neg = series();
        neg.points[0].holdout = Some(-0.5);
        let dn = Data::from_series(&neg);
        assert!(!Scale::fit(&dn, &o, t("2026-11-28T04:00:00Z"), (0.0, 0.0, 100.0, 100.0)).log);
        assert!(!s.y_ticks(4).is_empty());
    }

    #[test]
    fn hit_testing_finds_nearest_and_respects_toggles() {
        let d = Data::from_series(&series());
        let o = Opts {
            range: Range::All,
            ..Default::default()
        };
        let s = Scale::fit(&d, &o, t("2026-11-28T04:00:00Z"), (0.0, 0.0, 600.0, 300.0));
        let p3 = (s.x(d.points[2].t), s.y(0.80));
        assert_eq!(
            hit(&d, &s, &o, p3.0 + 2.0, p3.1 - 2.0, 8.0),
            Some(Hit::Point(2))
        );
        // The failed experiment sits on the bottom edge.
        assert_eq!(
            hit(&d, &s, &o, s.x(d.points[1].t), s.floor_y(), 6.0),
            Some(Hit::Point(1))
        );
        let l = (s.x(d.lb[0].t), s.y(0.78));
        assert_eq!(hit(&d, &s, &o, l.0, l.1, 6.0), Some(Hit::Lb(0)));
        assert_eq!(hit(&d, &s, &Opts { lb: false, ..o }, l.0, l.1, 6.0), None);
        assert_eq!(hit(&d, &s, &o, 1.0, 1.0, 6.0), None);
    }

    #[test]
    fn step_line_and_sparkline() {
        let d = Data::from_series(&series());
        let now = t("2026-11-28T04:00:00Z");
        let s = Scale::fit(
            &d,
            &Opts {
                range: Range::All,
                ..Default::default()
            },
            now,
            (0.0, 0.0, 100.0, 100.0),
        );
        let path = step_path(&d, &s, now);
        // start, (t3, 0.70) → (t3, 0.80), then flat to now
        assert_eq!(path.first().unwrap().1, 0.70);
        assert_eq!(path.last().unwrap(), &(now, 0.80));
        assert!(
            path.windows(2)
                .all(|w| w[0].0 == w[1].0 || w[0].1 == w[1].1),
            "only horizontal and vertical segments"
        );
        let sp = sparkline(&d, now, 10);
        assert_eq!(sp.len(), 10);
        assert_eq!(sp[0], Some(0.0));
        assert_eq!(*sp.last().unwrap(), Some(1.0));
    }

    #[test]
    fn nice_ticks_are_round() {
        let z = nice_ticks(0.0, 1.0, 5);
        assert_eq!(z.len(), 6);
        assert!(
            z.iter()
                .zip([0.0, 0.2, 0.4, 0.6, 0.8, 1.0])
                .all(|(a, b)| (a - b).abs() < 1e-9),
            "{z:?}"
        );
        let t = nice_ticks(0.7812, 0.8461, 4);
        assert!(t.len() >= 3 && t.iter().all(|v| *v >= 0.7812 && *v <= 0.8461));
        assert_eq!(tick_label(0.8, &[0.775, 0.8, 0.825]), "0.800");
        assert_eq!(tick_label(0.8, &[0.7, 0.8, 0.9]), "0.8");
        assert_eq!(Range::parse("24h"), Range::H24);
        assert_eq!(Range::parse("x"), Range::D7);
    }
}
