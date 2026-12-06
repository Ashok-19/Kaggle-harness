//! Compute and usage (docs/app-plan.md "Compute and usage"): the limits profile editor, the
//! week-grid window editor, the temporary override, the battery profile, live per-worker
//! meters (`limits.status`, polled every 2 s while on screen), the limits test, usage pacing
//! with the 5 h and 7 d meters and the pacing curve, and the tokens report per role.
//!
//! Raising spend asks for confirmation (the service answers NEEDS_CONFIRMATION with before and
//! after, and the shell shows it); lowering it is one click.

use super::*;
use crate::compute::{self, DAY_LABELS, LIMIT_FIELDS};
use crate::data::{Got, Key, RMsg, Status};
use crate::fmt;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::{Tree, Widget};
use iced::widget::{column, mouse_area, text_input};
use iced::{Alignment, Border, Color, Length, Point, Rectangle, Size};
use std::collections::BTreeMap;

fn r(m: RMsg) -> Msg {
    Msg::R(m)
}

/// Colours for windows in the grid: the muted chart palette (no orange-red), then repeating.
const WIN_COLORS: [[u8; 3]; 6] = [
    [0x6f, 0x9e, 0xf5],
    [0x4f, 0xb3, 0x9a],
    [0xd6, 0xa6, 0x45],
    [0xa9, 0x8e, 0xe0],
    [0xd7, 0x7f, 0xa8],
    [0x63, 0xb8, 0xd9],
];

pub fn win_color(i: usize) -> Color {
    let c = WIN_COLORS[i % WIN_COLORS.len()];
    Color::from_rgb8(c[0], c[1], c[2])
}

/// A hairline section: a rule above, the title and a muted line, then the body (no card).
fn section<'a>(tk: &Tokens, title: &'a str, sub: Option<String>, body: El<'a>) -> El<'a> {
    let mut head = column![super::section(tk, title)].spacing(2);
    if let Some(s) = sub {
        head = head.push(small(tk, s));
    }
    column![hairline(tk), container(column![head, body].spacing(14)).padding(pad(20.0, 0.0, 28.0, 0.0)).width(Length::Fill)].into()
}

/// A neutral bar: warning from `warn`, error from 95 %.
fn bar<'a>(tk: &Tokens, frac: f64, warn: f64, w: f32, mark: Option<f64>) -> El<'a> {
    let f = frac.clamp(0.0, 1.0) as f32;
    let c = if frac >= 0.95 { tk.red } else if frac >= warn { tk.warn } else { tk.muted };
    let fill = container(container(Space::new()).width(w * f).height(4).style(theme::panel(c, c, 2.0))).width(w).height(4).style(theme::panel(tk.hover, tk.hover, 2.0));
    match mark {
        Some(m) => {
            let x = (w * m.clamp(0.0, 1.0) as f32 - 1.0).max(0.0);
            iced::widget::stack![fill, container(container(Space::new()).width(2).height(12).style(theme::bg(tk.text))).padding(pad(0.0, 0.0, 0.0, x)).height(12).center_y(12)].into()
        }
        None => container(fill).height(12).center_y(12).into(),
    }
}

fn field<'a>(
    tk: &Tokens,
    ph: String,
    value: Option<&String>,
    on: impl Fn(String) -> Msg + 'a,
    w: f32,
) -> El<'a> {
    text_input(&ph, value.map(|s| s.as_str()).unwrap_or(""))
        .on_input(on)
        .font(tk.num_font)
        .size(tk.size)
        .padding([4, 8])
        .width(Length::Fixed(w))
        .style(theme::input(tk))
        .into()
}

/// The limit fields as inputs: placeholder = current value, typed text = the edit.
fn limit_inputs<'a>(
    tk: &Tokens,
    cur: &hk_proto::Limits,
    edits: &BTreeMap<&'static str, String>,
    on: fn(&'static str, String) -> RMsg,
) -> El<'a> {
    let mut grid = row![].spacing(14).align_y(Alignment::End);
    for (k, label_s, unit) in LIMIT_FIELDS {
        let k: &'static str = k;
        let input: El<'a> = if k == "gpu" {
            let on_now = edits.get(k).map(|v| v == "true").unwrap_or(cur.gpu);
            button(
                text(if on_now { "GPU on" } else { "GPU off" })
                    .font(tk.ui)
                    .size(tk.small)
                    .color(tk.text),
            )
            .padding([5, 10])
            .style(theme::ghost(tk, edits.contains_key(k)))
            .on_press(r(on(k, (!on_now).to_string())))
            .into()
        } else {
            let ph = compute::field_text(cur, k);
            field(
                tk,
                if ph.is_empty() { "none".into() } else { ph },
                edits.get(k),
                move |v| r(on(k, v)),
                84.0,
            )
        };
        let mut lab = row![label(tk, *label_s)].spacing(4);
        if !unit.is_empty() {
            lab = lab.push(small(tk, *unit).color(tk.faint));
        }
        grid = grid.push(column![lab, input].spacing(4));
    }
    grid.wrap().vertical_spacing(10.0).into()
}

/// The adaptive controller's state: this screen's live `limits.status` read while it is on
/// screen, else the last `limits.adaptive` event / `limits.get` (the app never polls for it).
pub fn adaptive(app: &App) -> Option<&hk_proto::AdaptiveStatus> {
    let on = app.activity_open();
    if on {
        if let Some(Got::LimitsStatus(st)) = app.r.got.get(&Key::LimitsStatus) {
            if let Some(a) = &st.adaptive {
                return Some(a);
            }
        }
    }
    app.vm.adaptive.as_ref()
}

/// The banner ("Throttled: you're busy. …") and the effective caps against the ceiling.
fn adaptive_rows<'a>(app: &'a App, compact: bool) -> Option<El<'a>> {
    let tk = &app.tk;
    let a = adaptive(app)?;
    let ceil = app.vm.limits.as_ref().map(|l| l.active.clone())?;
    let mut col = column![].spacing(6);
    if !a.line.is_empty() {
        col = col.push(callout(tk, tk.warn, small(tk, a.line.clone()).color(tk.text)));
    }
    if a.active || !a.line.is_empty() {
        let w = if compact { 110.0 } else { 180.0 };
        let frac = |e: f64, c: f64| if c > 0.0 { e / c } else { 1.0 };
        col = col.push(
            row![
                small(tk, format!("Effective now ('{}' is the ceiling)", a.ceiling_name)).color(tk.text).width(if compact { 120 } else { 220 }),
                bar(tk, frac(a.effective.cpus, ceil.cpus), 2.0, w, Some(frac(a.effective.cpus, ceil.cpus))),
                bar(tk, frac(a.effective.memory_gb, ceil.memory_gb), 2.0, w, Some(frac(a.effective.memory_gb, ceil.memory_gb))),
                num(tk, compute::effective_text(&a.effective, &ceil)).size(tk.label).color(tk.muted),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        if !compact {
            col = col.push(small(tk, format!("{} · {} · you use {:.1} cores, {:.1} GB RAM free · {} in the last hour", a.cpu_level, a.mem_level, a.user_cores, a.mem_avail_gb, plural(a.evictions_1h as usize, "eviction", "evictions"))));
        }
    }
    Some(col.into())
}

fn meters<'a>(app: &'a App, compact: bool) -> El<'a> {
    let tk = &app.tk;
    let active = app.vm.limits.as_ref().map(|l| l.active.clone());
    let eff_mark = adaptive(app).filter(|a| a.active).and_then(|a| active.as_ref().map(|c| (a.effective.cpus / c.cpus.max(0.1), a.effective.memory_gb / c.memory_gb.max(0.1))));
    let cur = app.r.status_cur.as_ref();
    let list = match cur {
        Some((now, t)) => compute::meters(
            app.r
                .status_prev
                .as_ref()
                .map(|(p, t0)| (p.as_slice(), *t0)),
            now,
            *t,
        ),
        None => vec![],
    };
    let mut col = column![].spacing(8);
    if let Some(a) = adaptive_rows(app, compact) {
        col = col.push(a);
    }
    if let Some(Got::LimitsStatus(st)) = app.r.got.get(&Key::LimitsStatus) {
        if st.home_bytes > 0 || st.disk_free_bytes > 0 {
            col = col.push(small(tk, format!("Harness home {} · {} free on its disk", compute::bytes_text(st.home_bytes), compute::bytes_text(st.disk_free_bytes))));
        }
    }
    match app.r.status(&Key::LimitsStatus) {
        st @ Status::Failed(..) => {
            if let Some(l) = super::ledger_view::status_line(tk, st, "the worker scopes") {
                col = col.push(l);
            }
        }
        _ if cur.is_none() => col = col.push(small(tk, "Reading the worker scopes…")),
        _ if list.is_empty() => {
            col = col.push(small(
                tk,
                "No workers running: nothing is using the compute limits right now.",
            ))
        }
        _ => {}
    }
    for m in list {
        let (cpus, mem) = active
            .as_ref()
            .map(|a| (a.cpus, a.memory_gb))
            .unwrap_or((1.0, 1.0));
        let cores = m
            .cores
            .map(|c| format!("{c:.1} / {} cores", compute::trim_num(cpus)))
            .unwrap_or_else(|| format!("— / {} cores", compute::trim_num(cpus)));
        let w = if compact { 110.0 } else { 180.0 };
        col = col.push(
            row![
                small(tk, compute::unit_label(&m.unit))
                    .color(tk.text)
                    .width(if compact { 120 } else { 220 }),
                bar(tk, m.cores.unwrap_or(0.0) / cpus.max(0.1), 0.9, w, eff_mark.map(|e| e.0)),
                num(tk, cores)
                    .size(tk.label)
                    .color(tk.muted)
                    .width(118),
                bar(tk, m.memory_gb / mem.max(0.1), 0.85, w, eff_mark.map(|e| e.1)),
                num(
                    tk,
                    format!("{:.2} / {} GB", m.memory_gb, compute::trim_num(mem))
                )
                .size(tk.label)
                .color(tk.muted)
                .width(118),
                num(tk, format!("{} procs", m.procs))
                    .size(tk.label)
                    .color(tk.muted),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
    }
    col.into()
}

fn test_row(app: &App) -> El<'_> {
    let tk = &app.tk;
    let op = app
        .vm
        .ops
        .values()
        .filter(|o| o.method == hk_proto::methods::LIMITS_TEST)
        .last();
    let state = match op {
        Some(o) if o.state == hk_proto::OpState::Running => format!(
            "running… {}",
            o.progress.last().cloned().unwrap_or_default()
        ),
        Some(o) => format!(
            "{}: {}",
            crate::ui::overlays::op_state_word(o.state),
            o.error
                .clone()
                .or(o.progress.last().cloned())
                .unwrap_or_default()
        ),
        None => app.wizard.limits.clone().unwrap_or_else(|| {
            "Checks that the cgroup limits really hold (a short canary worker).".into()
        }),
    };
    let can = app.vm.can_dispatch();
    let b = secondary_btn(tk, "Run limits test", can.then(|| r(RMsg::LimitsTest)));
    let b = if can {
        b
    } else {
        tip(
            tk,
            b,
            format!("Runs a canary under systemd: {}", app.ro_reason()),
            iced::widget::tooltip::Position::Bottom,
        )
    };
    row![b, small(tk, state)]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
}

// ---------- week grid ----------

fn grid<'a>(app: &'a App) -> El<'a> {
    let tk = &app.tk;
    let windows = app
        .vm
        .limits
        .as_ref()
        .map(|l| l.windows.as_slice())
        .unwrap_or_default();
    let g = compute::grid(windows);
    let now = compute::now_cell(app.now);
    let brush = app.r.brush;
    let sel = app
        .r
        .window_sel
        .as_ref()
        .and_then(|n| windows.iter().position(|w| &w.name == n));
    let cw = 26.0;
    let mut hours = row![container(Space::new()).width(44)].spacing(2);
    for h in 0..24u32 {
        hours = hours.push(
            container(
                text(if h % 3 == 0 {
                    format!("{h:02}")
                } else {
                    String::new()
                })
                .font(tk.num_font)
                .size(tk.label)
                .color(tk.faint),
            )
            .width(cw),
        );
    }
    let mut col = column![hours].spacing(2);
    for (d, day) in DAY_LABELS.iter().enumerate() {
        let mut line = row![container(small(tk, *day)).width(44)]
            .spacing(2)
            .align_y(Alignment::Center);
        for h in 0..24u32 {
            let w = g[d][h as usize];
            let brushed = brush.is_some_and(|b| b.contains(d, h));
            let is_now = now == (d, h);
            let base = match w {
                Some(i) => {
                    let c = win_color(i);
                    if sel.is_some() && sel != Some(i) {
                        Color { a: 0.18, ..c }
                    } else {
                        Color { a: 0.45, ..c }
                    }
                }
                None => tk.hover,
            };
            let fill = if brushed { Color { a: 0.55, ..tk.link } } else { base };
            let border = if is_now {
                tk.text
            } else if sel.is_some() && sel == w {
                tk.text
            } else {
                Color::TRANSPARENT
            };
            let cell =
                container(Space::new())
                    .width(cw)
                    .height(20)
                    .style(move |_t: &iced::Theme| iced::widget::container::Style {
                        background: Some(fill.into()),
                        border: Border {
                            color: border,
                            width: if border == Color::TRANSPARENT {
                                0.0
                            } else {
                                1.0
                            },
                            radius: 3.0.into(),
                        },
                        ..Default::default()
                    });
            line = line.push(
                mouse_area(cell)
                    .on_press(r(RMsg::GridPress(d, h)))
                    .on_enter(r(RMsg::GridEnter(d, h)))
                    .on_release(r(RMsg::GridRelease))
                    .interaction(iced::mouse::Interaction::Crosshair),
            );
        }
        col = col.push(line);
    }
    let mut legend = row![row![
        container(Space::new())
            .width(12)
            .height(12)
            .style(theme::panel(tk.hover, tk.hover, 3.0)),
        small(tk, "Default profile")
    ]
    .spacing(6)
    .align_y(Alignment::Center)]
    .spacing(14)
    .align_y(Alignment::Center);
    for (i, w) in windows.iter().enumerate() {
        let c = win_color(i);
        let on = app.r.window_sel.as_deref() == Some(w.name.as_str());
        legend = legend.push(
            button(
                row![
                    container(Space::new())
                        .width(12)
                        .height(12)
                        .style(theme::panel(Color { a: 0.45, ..c }, Color::TRANSPARENT, 3.0)),
                    text(w.name.clone())
                        .font(tk.ui)
                        .size(tk.small)
                        .color(tk.text),
                    small(
                        tk,
                        format!(
                            "{} {}–{}",
                            if w.days.is_empty() {
                                "Daily".to_string()
                            } else {
                                w.days.join(",")
                            },
                            w.start,
                            w.end
                        )
                    )
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([3, 8])
            .style(theme::ghost(tk, on))
            .on_press(r(RMsg::WindowSel(if on {
                None
            } else {
                Some(w.name.clone())
            }))),
        );
    }
    legend = legend.push(
        row![
            container(Space::new())
                .width(12)
                .height(12)
                .style(theme::panel(Color::TRANSPARENT, tk.text, 3.0)),
            small(tk, "Now")
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    );
    column![col, legend.wrap().vertical_spacing(6.0)]
        .spacing(12)
        .into()
}

fn window_editor<'a>(app: &'a App) -> El<'a> {
    let tk = &app.tk;
    let can = app.vm.can_write();
    let Some(l) = &app.vm.limits else {
        return small(tk, "").into();
    };
    if let Some(b) = app.r.brush.filter(|_| !app.r.brushing) {
        let (days, s, e) = b.to_window();
        let desc = format!(
            "{} {s}–{e}",
            if days.is_empty() {
                "every day".to_string()
            } else {
                days.join(",")
            }
        );
        return column![
            row![
                label(tk, "New window"),
                small(tk, desc).color(tk.text),
                spacer(),
                secondary_btn(tk, "Cancel", Some(r(RMsg::BrushClear)))
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            row![
                label(tk, "Name"),
                field(
                    tk,
                    "name".into(),
                    Some(&app.r.window_name),
                    |v| r(RMsg::WindowName(v)),
                    220.0
                )
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            small(
                tk,
                "Its limits start from the default profile; change any of them:"
            ),
            limit_inputs(tk, &l.default, &app.r.window_edit, RMsg::WindowEdit),
            row![
                primary_btn(tk, "Add window", can.then(|| r(RMsg::WindowAdd))),
                small(
                    tk,
                    if can {
                        String::new()
                    } else {
                        app.ro_reason().to_string()
                    }
                )
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        ]
        .spacing(10)
        .into();
    }
    if let Some(w) = app
        .r
        .window_sel
        .as_ref()
        .and_then(|n| l.windows.iter().find(|w| &w.name == n))
    {
        let e = &app.r.window_edit;
        return column![
            row![
                label(tk, "Window"),
                txt(tk, w.name.clone()).size(tk.size),
                spacer(),
                button(text("Remove").font(tk.ui).size(tk.small).color(tk.red))
                    .padding([4, 10])
                    .style(theme::ghost(tk, false))
                    .on_press_maybe(can.then(|| r(RMsg::WindowRm(w.name.clone()))))
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            row![
                column![
                    label(tk, "Days"),
                    field(
                        tk,
                        if w.days.is_empty() {
                            "all".into()
                        } else {
                            w.days.join(",")
                        },
                        e.get("days"),
                        |v| r(RMsg::WindowEdit("days", v)),
                        140.0
                    )
                ]
                .spacing(4),
                column![
                    label(tk, "Start"),
                    field(
                        tk,
                        w.start.clone(),
                        e.get("start"),
                        |v| r(RMsg::WindowEdit("start", v)),
                        80.0
                    )
                ]
                .spacing(4),
                column![
                    label(tk, "End"),
                    field(
                        tk,
                        w.end.clone(),
                        e.get("end"),
                        |v| r(RMsg::WindowEdit("end", v)),
                        80.0
                    )
                ]
                .spacing(4),
            ]
            .spacing(14),
            limit_inputs(tk, &w.limits, e, RMsg::WindowEdit),
            row![
                primary_btn(
                    tk,
                    "Save window",
                    (can && !e.is_empty()).then(|| r(RMsg::WindowSave))
                ),
                secondary_btn(
                    tk,
                    "Use for 2 h now",
                    can.then(|| r(RMsg::OverrideProfile(w.name.clone())))
                )
            ]
            .spacing(8),
        ]
        .spacing(10)
        .into();
    }
    small(tk, "Drag across the grid to add a window (days × hours); click a coloured cell to edit its window.").into()
}

// ---------- pacing curve ----------

/// The seven-day pacing curve: allowed share over the week (dotted line up to `share` at the
/// reset), where we are now, and the reading.
struct Curve {
    tk: Tokens,
    share: f64,
    floor: f64,
    elapsed: Option<f64>,
    used: Option<f64>,
}

impl Widget<Msg, iced::Theme, iced::Renderer> for Curve {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(320.0), Length::Fixed(120.0))
    }

    fn layout(
        &mut self,
        _t: &mut Tree,
        _r: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fixed(320.0), Length::Fixed(120.0), Size::ZERO))
    }

    fn draw(
        &self,
        _t: &Tree,
        r: &mut iced::Renderer,
        _th: &iced::Theme,
        _s: &renderer::Style,
        layout: Layout<'_>,
        _c: iced::mouse::Cursor,
        _v: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let b = layout.bounds();
        let tk = &self.tk;
        let q = |r: &mut iced::Renderer, x: f32, y: f32, w: f32, h: f32, c: Color, rad: f32| {
            r.fill_quad(
                Quad {
                    bounds: Rectangle::new(Point::new(x, y), Size::new(w, h)),
                    border: Border {
                        radius: rad.into(),
                        ..Border::default()
                    },
                    ..Quad::default()
                },
                c,
            )
        };
        let (x0, y0, w, h) = (b.x + 4.0, b.y + 6.0, b.width - 8.0, b.height - 12.0);
        let px = |f: f64| x0 + w * f as f32;
        let py = |u: f64| y0 + h - h * u.clamp(0.0, 1.0) as f32;
        q(r, x0, y0 + h, w, 1.0, tk.border, 0.0);
        q(r, x0, py(1.0), w, 1.0, tk.hairline, 0.0);
        q(
            r,
            x0,
            py(self.share),
            w,
            1.0,
            Color {
                a: 0.5,
                ..tk.hairline
            },
            0.0,
        );
        // The allowed curve: a straight line from the floor to `share`, dotted (the service's).
        let fl = self.floor.min(self.share);
        let blue = Color::from_rgb8(0x56, 0xb4, 0xe9);
        let mut f = 0.0;
        while f <= 1.0 {
            q(
                r,
                px(f) - 1.0,
                py(fl + (self.share - fl) * f) - 1.0,
                2.5,
                2.5,
                blue,
                1.0,
            );
            f += 0.012;
        }
        if let Some(e) = self.elapsed {
            q(r, px(e), y0, 1.0, h, tk.muted, 0.0);
            if let Some(u) = self.used {
                let over = u > fl + (self.share - fl) * e + 0.005;
                let c = if over {
                    Color::from_rgb8(0xe6, 0x9f, 0x00)
                } else {
                    Color::from_rgb8(0x00, 0x9e, 0x73)
                };
                // From the curve to the reading.
                let (a, z) = (py(self.share * e), py(u));
                q(
                    r,
                    px(e) - 3.0,
                    a.min(z),
                    6.0,
                    (a - z).abs().max(1.0),
                    Color { a: 0.3, ..c },
                    2.0,
                );
                q(r, px(e) - 5.0, py(u) - 5.0, 10.0, 10.0, c, 2.0);
            }
        }
    }
}

fn usage<'a>(app: &'a App) -> El<'a> {
    let tk = &app.tk;
    let Some(u) = &app.vm.usage else {
        return small(tk, "Usage: not read yet.").into();
    };
    let rd = u.reading.as_ref();
    let five = rd.and_then(|x| x.five_hour);
    let seven = rd.and_then(|x| x.seven_day);
    // The numbers in force now (a schedule window may override the defaults), with the floor,
    // as the service paces.
    let (_, share_now, cap_now) = compute::usage_effective(&u.cfg, app.now);
    let allowed = compute::pace_allowed(
        share_now,
        u.cfg.floor,
        rd.and_then(|x| x.seven_day_resets_at),
        app.now,
    );
    let elapsed = compute::week_elapsed(rd.and_then(|x| x.seven_day_resets_at), app.now);
    // A reset in the past means the reading is out of date: say so, never "resets in 0s".
    let reset = |at: Option<i64>| {
        at.and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map(|t| {
                let s = (t - app.now).num_seconds();
                if s > 0 { format!("resets in {}", fmt::span(s)) } else { "reset since this reading".into() }
            })
            .unwrap_or_default()
    };
    let can = app.vm.can_write();
    let e = &app.r.usage_edit;
    let asof = compute::usage_asof(u, app.now);
    let busy = app.r.usage_busy;
    let reload_tip = if busy {
        "Checking Claude usage now (a live check through claude; up to a minute)".to_string()
    } else if !can {
        if app.vm.service.mock { "Read-only: the mock server does not check usage".to_string() } else { "Not connected to the service".to_string() }
    } else {
        "Read Claude usage now (a live check through claude; at most one a minute)".to_string()
    };
    let head = row![
        small(tk, asof).color(if u.stale { tk.warn } else { tk.muted }),
        tip(
            tk,
            secondary_btn(tk, if busy { "Reloading…" } else { "Reload" }, (can && !busy).then(|| r(RMsg::UsageReload))),
            reload_tip,
            iced::widget::tooltip::Position::Bottom
        ),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    let mut notes = column![].spacing(4);
    if let Some(e) = app.vm.fetch_err.get(&crate::model::Fetch::Usage) {
        notes = notes.push(small(tk, format!("Could not refresh the usage readings: {}. The numbers below are older.", fmt::first_line(e))).color(tk.red));
    }
    if u.stale {
        notes = notes.push(small(tk, compute::USAGE_STALE_NOTE).color(tk.warn));
    }
    if let Some(e) = &u.refresh_error {
        notes = notes.push(small(tk, format!("Last live check failed: {}", crate::screens::clip(e, 160))).color(tk.red));
    }
    let meters_col = column![
        head,
        notes,
        row![
            small(tk, "5 hours").width(70),
            bar(
                tk,
                five.unwrap_or(0.0),
                cap_now,
                260.0,
                Some(cap_now)
            ),
            num(
                tk,
                five.map(|v| format!("{:.0}%", v * 100.0))
                    .unwrap_or_else(|| "—".into())
            )
            .size(tk.small),
            small(
                tk,
                format!(
                    "cap {:.0}% · {}",
                    cap_now * 100.0,
                    reset(rd.and_then(|x| x.resets_at))
                )
            )
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        row![
            small(tk, "7 days").width(70),
            bar(
                tk,
                seven.unwrap_or(0.0),
                allowed.unwrap_or(1.0) + 0.005,
                260.0,
                allowed
            ),
            num(
                tk,
                seven
                    .map(|v| format!("{:.0}%", v * 100.0))
                    .unwrap_or_else(|| "—".into())
            )
            .size(tk.small),
            small(
                tk,
                format!(
                    "share {:.0}% · {}",
                    share_now * 100.0,
                    reset(rd.and_then(|x| x.seven_day_resets_at))
                )
            )
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        small(tk, compute::pace_text(seven, allowed)).color(tk.text),
        small(tk, compute::pace_line(u, app.now)).color(tk.text2),
        row![
            column![
                label(tk, "7-day share"),
                field(
                    tk,
                    format!("{:.0}%", u.cfg.seven_day_share * 100.0),
                    e.get("seven_day_share"),
                    |v| r(RMsg::UsageEdit("seven_day_share", v)),
                    90.0
                )
            ]
            .spacing(4),
            column![
                label(tk, "5-hour cap"),
                field(
                    tk,
                    format!("{:.0}%", u.cfg.five_hour_cap * 100.0),
                    e.get("five_hour_cap"),
                    |v| r(RMsg::UsageEdit("five_hour_cap", v)),
                    90.0
                )
            ]
            .spacing(4),
            tip(
                tk,
                primary_btn(
                    tk,
                    "Save pacing",
                    (can && !e.is_empty()).then(|| r(RMsg::UsageSave))
                ),
                if !can {
                    if app.vm.service.mock { "Read-only: the mock server does not save".to_string() } else { "Not connected to the service".to_string() }
                } else if e.is_empty() {
                    "Change the 7-day share or the 5-hour cap first (percent, like 80)".to_string()
                } else {
                    "Save the new pacing numbers".to_string()
                },
                iced::widget::tooltip::Position::Bottom
            ),
        ]
        .spacing(14)
        .align_y(Alignment::End),
    ]
    .spacing(10);
    let curve = column![
        iced::Element::new(Curve {
            tk: *tk,
            share: share_now,
            floor: u.cfg.floor,
            elapsed,
            used: seven
        }),
        small(
            tk,
            "the week → · dotted: what the curve allows · square: use now"
        )
        .color(tk.faint)
    ]
    .spacing(4);
    row![meters_col, spacer(), curve].spacing(24).into()
}

fn tokens<'a>(app: &'a App) -> El<'a> {
    let tk = &app.tk;
    let comps = app.vm.sorted(false);
    let Some(slug) = crate::data::tokens_slug(app)
    else {
        return small(tk, "No competitions.").into();
    };
    let mut pick = row![].spacing(2);
    for c in &comps {
        pick = pick.push(super::ledger_view::seg(
            tk,
            c.name.clone(),
            c.slug == slug,
            r(RMsg::TokensSlug(c.slug.clone())),
        ));
    }
    let k = Key::Tokens(slug.clone());
    let body: El<'a> = match app.r.got.get(&k) {
        Some(Got::Tokens(t)) => {
            let rep = &t.report;
            let f = |k: &str| rep.get(k).and_then(|x| x.as_f64());
            let head = row![
                column![
                    label(tk, "Total"),
                    num(
                        tk,
                        f("total_cost_usd")
                            .map(|c| format!("${c:.2}"))
                            .unwrap_or_default()
                    )
                ]
                .spacing(2),
                column![
                    label(tk, "Per scored exp"),
                    num(
                        tk,
                        f("cost_per_scored")
                            .map(|c| format!("${c:.3}"))
                            .unwrap_or_default()
                    )
                ]
                .spacing(2),
                column![
                    label(tk, "Per promotion"),
                    num(
                        tk,
                        f("cost_per_promotion")
                            .map(|c| format!("${c:.3}"))
                            .unwrap_or_default()
                    )
                ]
                .spacing(2),
                column![
                    label(tk, "Cache-read share"),
                    num(
                        tk,
                        f("cache_share")
                            .map(|c| format!("{:.0}%", c * 100.0))
                            .unwrap_or_default()
                    )
                ]
                .spacing(2),
            ]
            .spacing(30);
            let mut tbl = column![
                row![
                    label(tk, "role").width(120),
                    label(tk, "runs").width(50),
                    label(tk, "cost").width(80),
                    label(tk, "cache").width(64),
                    label(tk, "peak ctx").width(80),
                    label(tk, "tool calls").width(80),
                    label(tk, "wasted").width(80)
                ]
                .spacing(8),
                hairline(tk)
            ]
            .spacing(5);
            if let Some(roles) = rep.get("by_role").and_then(|x| x.as_object()) {
                for (role, v) in roles {
                    let g = |k: &str| v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let wasted = g("wasted_share");
                    tbl = tbl.push(
                        row![
                            small(tk, role.clone()).color(tk.text).width(120),
                            num(tk, format!("{}", g("runs") as u64))
                                .size(tk.small)
                                .width(50),
                            num(tk, format!("${:.3}", g("cost_usd")))
                                .size(tk.small)
                                .width(80),
                            num(tk, format!("{:.0}%", g("cache_share") * 100.0))
                                .size(tk.small)
                                .width(64),
                            num(tk, format!("{}", g("peak_context") as u64))
                                .size(tk.small)
                                .width(80),
                            num(tk, format!("{}", g("tool_calls") as u64))
                                .size(tk.small)
                                .width(80),
                            num(tk, format!("{:.0}%", wasted * 100.0))
                                .size(tk.small)
                                .color(if wasted > 0.3 { tk.amber } else { tk.text })
                                .width(80),
                        ]
                        .spacing(8),
                    );
                }
            }
            let regress: El<'a> = match &t.regressions {
                Some(v) if !v.is_empty() => small(
                    tk,
                    format!("Regressions against the baseline: {}", v.join("; ")),
                )
                .color(tk.amber)
                .into(),
                _ => small(tk, "").into(),
            };
            column![
                head,
                tbl,
                regress,
                row![
                    secondary_btn(tk, "Copy report", Some(Msg::Copy(t.text.clone()))),
                    icon_btn(
                        tk,
                        crate::icons::Icon::Refresh,
                        "Reload".into(),
                        Some(r(RMsg::Refresh(k.clone()))),
                        false
                    )
                ]
                .spacing(6)
                .align_y(Alignment::Center)
            ]
            .spacing(12)
            .into()
        }
        _ => super::ledger_view::status_line(tk, app.r.status(&k), "the tokens report")
            .unwrap_or_else(|| small(tk, "").into()),
    };
    column![pick.wrap(), body].spacing(12).into()
}

/// Settings › Compute: the limits profile, time windows, the temporary override, battery,
/// concurrency, Colab and the Claude usage pacing (docs/ui-ia-plan.md §R.2 #6). The live side
/// (workers, occupancy, tokens) is the Activity sheet ([`activity`]).
pub fn config(app: &App) -> El<'_> {
    let tk = &app.tk;
    if app.vm.conn != crate::model::Conn::Connected {
        return super::screens::service_empty(app);
    }
    let can = app.vm.can_write();
    let mut col = column![].spacing(16);
    let sub = match &app.vm.limits {
        Some(l) => {
            let mut s = format!(
                "In force now: {} · {}",
                l.active_name,
                compute::limits_line(&l.active)
            );
            if l.on_battery {
                s.push_str(" · on battery");
            }
            s
        }
        None => "Limits: not read yet".into(),
    };
    col = col.push(small(tk, sub));
    if !can {
        col = col.push(
            callout(tk, tk.info, small(tk, format!("Changes are off: {}.", app.ro_reason())).color(tk.text)),
        );
    }
    col = col.push(section(tk, "Limits test", Some("Start a throwaway worker under the limits in force and read its cgroup back. The live meters are in the Activity sheet (the usage meters at the foot of the sidebar).".into()), test_row(app)));
    if let Some(l) = &app.vm.limits {
        let e = &app.r.limits_edit;
        col = col.push(section(
            tk,
            "Default profile",
            Some(
                "What workers get outside any time window. Raising a limit asks to confirm.".into(),
            ),
            column![
                limit_inputs(tk, &l.default, e, RMsg::LimitEdit),
                row![
                    primary_btn(
                        tk,
                        "Save",
                        (can && !e.is_empty()).then(|| r(RMsg::LimitsSave))
                    ),
                    secondary_btn(tk, "Discard", (!e.is_empty()).then(|| r(RMsg::LimitsReset)))
                ]
                .spacing(8)
            ]
            .spacing(12)
            .into(),
        ));
        col = col.push(section(tk, "Time windows", Some("A window replaces the default profile at those hours (local time; the first matching window wins).".into()), column![grid(app), hairline(tk), window_editor(app)].spacing(14).into()));
        // Override.
        let ov: El<'_> = match &l.override_ {
            Some(o) => {
                let live = compute::override_live(o, app.now);
                column![
                    row![
                        word(tk, if live { "Override active" } else { "Override expired" }, if live { tk.warn } else { tk.muted }),
                        small(
                            tk,
                            compute::override_text(o, app.now, app.settings.general.clock == "12h")
                        )
                        .color(tk.text)
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                    small(
                        tk,
                        format!(
                            "{}{}",
                            o.profile
                                .as_ref()
                                .map(|p| format!("profile {p}: "))
                                .unwrap_or_default(),
                            compute::limits_line(&o.limits)
                        )
                    ),
                    row![secondary_btn(
                        tk,
                        "End override now",
                        can.then(|| r(RMsg::OverrideClear))
                    )]
                    .spacing(8),
                ]
                .spacing(8)
                .into()
            }
            None => small(
                tk,
                "No override: the default profile and the windows apply.",
            )
            .into(),
        };
        let until = text_input("18:00", &app.r.until)
            .on_input(|v| r(RMsg::UntilEdit(v)))
            .on_submit(r(RMsg::OverrideUntil))
            .font(tk.num_font)
            .size(tk.size)
            .padding([4, 8])
            .width(Length::Fixed(72.0))
            .style(theme::input(tk));
        col = col.push(section(
            tk,
            "Temporary override",
            Some("Use the default profile now, whatever the window says, until it expires.".into()),
            column![
                ov,
                row![
                    secondary_btn(tk, "For 2 h", can.then(|| r(RMsg::OverrideFor(7200)))),
                    secondary_btn(tk, "For 30 min", can.then(|| r(RMsg::OverrideFor(1800)))),
                    gap(10.0),
                    small(tk, "until"),
                    until,
                    secondary_btn(tk, "Set", can.then(|| r(RMsg::OverrideUntil)))
                ]
                .spacing(8)
                .align_y(Alignment::Center)
            ]
            .spacing(12)
            .into(),
        ));
        // Battery.
        let state = if l.battery_off {
            "off: the same limits on battery"
        } else if l.battery_derived {
            "derived: half the cores, no GPU"
        } else {
            "custom"
        };
        let mut bat = column![row![
            small(tk, format!("Battery profile: {state}")).color(tk.text),
            spacer(),
            small(
                tk,
                if l.on_battery {
                    "on battery now"
                } else {
                    "on AC power"
                }
            )
        ]
        .align_y(Alignment::Center)]
        .spacing(10);
        if let Some(b) = &l.battery {
            bat = bat.push(small(tk, compute::limits_line(b)));
            bat = bat.push(limit_inputs(tk, b, &app.r.battery_edit, RMsg::BatteryEdit));
        }
        bat = bat.push(
            row![
                secondary_btn(
                    tk,
                    "Off",
                    (can && !l.battery_off).then(|| r(RMsg::BatteryOff))
                ),
                secondary_btn(
                    tk,
                    "Derive from default",
                    (can && !l.battery_derived).then(|| r(RMsg::BatteryDerived))
                ),
                primary_btn(
                    tk,
                    "Save custom",
                    (can && !app.r.battery_edit.is_empty()).then(|| r(RMsg::BatterySave))
                )
            ]
            .spacing(8),
        );
        col = col.push(section(
            tk,
            "Battery",
            Some("Applies while /sys/class/power_supply/AC*/online reads 0.".into()),
            bat.into(),
        ));
    }
    col = col.push(section(tk, "Concurrency", Some("How many Claude workers and Kaggle sessions run at once, across every competition. Floors: 2 Claude slots and 2 Kaggle CPU sessions; raising asks to confirm. Applies at the next service start.".into()), concurrency(app)));
    col = col.push(section(tk, "Colab", Some("Extra GPUs and high-RAM machines on Google Colab, under a monthly compute-unit cap. Read from the service's files; the balance is not checked here.".into()), colab(app)));
    col = col.push(section(tk, "Claude usage pacing", Some("New Claude work waits while use is above the curve (the 7-day share spread over the week) or the 5-hour cap.".into()), usage(app)));
    // "Research payoff" lived here too; it is in Ideas & Plan › Research › Payoff only now.
    col.into()
}

/// The Activity sheet (from the sidebar's usage meters): what runs now and what it costs.
/// Read every 2 s while open (`App::r_subscription`), nothing while closed.
pub fn activity(app: &App) -> El<'_> {
    let tk = &app.tk;
    if app.vm.conn != crate::model::Conn::Connected {
        return super::screens::service_empty(app);
    }
    let mut col = column![].spacing(16);
    if let Some(l) = &app.vm.limits {
        let mut s = format!("In force: {} · {}", l.active_name, compute::limits_line(&l.active));
        if l.on_battery {
            s.push_str(" · on battery");
        }
        let mut c = column![small(tk, s).color(tk.text)].spacing(6);
        if let Some(o) = &l.override_ {
            if compute::override_live(o, app.now) {
                c = c.push(row![word(tk, "Override", tk.warn), small(tk, compute::override_text(o, app.now, app.settings.general.clock == "12h")), spacer(), secondary_btn(tk, "End now", app.vm.can_write().then(|| r(RMsg::OverrideClear)))].spacing(8).align_y(Alignment::Center));
            }
        }
        col = col.push(c);
    }
    if let Some(a) = adaptive_rows(app, true) {
        col = col.push(a);
    }
    if let Some(u) = app.vm.usage.as_ref() {
        // The same reading, dating and out-of-date note as the Usage panel; no reading is "—",
        // never 0 %.
        let rd = u.reading.clone().unwrap_or_default();
        let (_, share_now, cap_now) = compute::usage_effective(&u.cfg, app.now);
        let allowed = compute::pace_allowed(share_now, u.cfg.floor, rd.seven_day_resets_at, app.now);
        let five = rd.five_hour.map(|v| format!("{:.0}%", v * 100.0)).unwrap_or_else(|| "—".into());
        let mut c = column![label(tk, "Claude usage"), small(tk, format!("5 h {five} (cap {:.0}%) · {}", cap_now * 100.0, compute::pace_text(rd.seven_day, allowed))).color(tk.text), small(tk, compute::usage_asof(u, app.now)).color(if u.stale { tk.warn } else { tk.muted })].spacing(4);
        if u.stale {
            c = c.push(small(tk, compute::USAGE_STALE_NOTE).color(tk.warn));
        }
        col = col.push(c);
    }
    if let Some(q) = &app.vm.quota {
        if let (used, Some(total)) = super::ledger_view::quota_hours(&q.quota) {
            col = col.push(column![label(tk, "Kaggle GPU"), small(tk, format!("{} / {total:.0} h this week", used.map(|u| format!("{u:.1}")).unwrap_or_else(|| "?".into()))).color(tk.text)].spacing(4));
        }
    }
    col = col.push(section(tk, "Live workers", Some("Every running worker's cgroup.".into()), meters(app, true)));
    col = col.push(section(tk, "Occupancy", Some("Who holds each Claude slot, Kaggle session and Colab VM, over the last two hours.".into()), super::occupancy_view::section_body(app)));
    col = col.push(section(tk, "Tokens by role", Some("Where the tokens went (hk tokens).".into()), tokens(app)));
    col = col.push(row![spacer(), link(tk, "Limits and schedules: Settings › Compute ›", Some(Msg::Act("settings.compute".into())))]);
    col.into()
}

pub fn conc_label(k: &str) -> &'static str {
    match k {
        "claude_slots" => "Claude slots",
        "kaggle_cpu_sessions" => "Kaggle CPU sessions",
        _ => "Kaggle GPU sessions",
    }
}

/// Claude slots and Kaggle sessions (`concurrency.get|set`): three numbers with their ranges,
/// what the running service uses now, and Save.
fn concurrency(app: &App) -> El<'_> {
    let tk = &app.tk;
    let Some(Got::Concurrency(c)) = app.r.got.get(&Key::Concurrency) else {
        return small(tk, "Concurrency: not read yet.").into();
    };
    let can = app.vm.can_write();
    let vals = [c.claude_slots, c.kaggle_cpu_sessions, c.kaggle_gpu_sessions];
    let mut row_ = iced::widget::row![].spacing(16).align_y(Alignment::End);
    let mut dirty = false;
    for (i, k) in ["claude_slots", "kaggle_cpu_sessions", "kaggle_gpu_sessions"].into_iter().enumerate() {
        let (lo, hi) = c.ranges[i];
        let v = app.r.conc_edit.get(k).cloned().unwrap_or_else(|| vals[i].to_string());
        dirty |= app.r.conc_edit.get(k).is_some_and(|e| e.trim() != vals[i].to_string());
        let input = text_input("", &v).on_input_maybe(can.then(|| move |x: String| r(RMsg::ConcEdit(k, x)))).on_submit(r(RMsg::ConcSave)).font(tk.num_font).size(tk.size).padding([5, 8]).width(72).style(theme::input(tk));
        let now = if c.in_force[i] != vals[i] { format!("{lo}–{hi} · now {}", c.in_force[i]) } else { format!("{lo}–{hi}") };
        row_ = row_.push(column![label(tk, conc_label(k)), input, small(tk, now)].spacing(4));
    }
    row_ = row_.push(primary_btn(tk, "Save", (can && dirty).then(|| r(RMsg::ConcSave))));
    let mut col = column![row_].spacing(6);
    if c.in_force != vals {
        col = col.push(small(tk, "Saved values differ from what the running service uses: they apply at its next start."));
    }
    col.into()
}

/// The Colab lane: on/off, this month's compute units, the harness VMs, and a block if any.
fn colab(app: &App) -> El<'_> {
    let tk = &app.tk;
    let k = Key::Colab;
    let Some(Got::Colab(s)) = app.r.got.get(&k) else {
        return super::ledger_view::status_line(tk, app.r.status(&k), "the Colab lane").unwrap_or_else(|| small(tk, "").into());
    };
    let can = app.vm.can_write();
    let on = s.enabled;
    let toggle = super::shell::segmented(tk, vec![("On".into(), on, (can && !on).then(|| r(RMsg::ColabEnable(true)))), ("Off".into(), !on, (can && on).then(|| r(RMsg::ColabEnable(false))))]);
    let head = row![toggle, spacer(), icon_btn(tk, crate::icons::Icon::Refresh, "Reload".into(), Some(r(RMsg::Refresh(k.clone()))), false)].spacing(8).align_y(Alignment::Center);
    let frac = compute::colab_month_frac(s);
    let month = row![bar(tk, frac, 0.8, 260.0, None), small(tk, compute::colab_month_text(s)).color(tk.text)].spacing(12).align_y(Alignment::Center);
    let mut col = column![head, month].spacing(10);
    if let Some(why) = &s.blocked {
        col = col.push(callout(tk, tk.red, small(tk, format!("Blocked: {why}")).color(tk.text)));
    }
    let vms = format!("Harness VMs (at most {}, {} with a GPU or TPU)", s.max_vms, s.max_accel_vms);
    let mut list = column![label(tk, vms)].spacing(3);
    if s.jobs.is_empty() {
        list = list.push(small(tk, "None running."));
    }
    for j in &s.jobs {
        list = list.push(small(tk, compute::colab_job_text(j)).color(tk.text));
    }
    col.push(list).into()
}

