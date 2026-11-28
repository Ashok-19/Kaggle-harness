//! Rune (anomalyco/rune @ 911058d) spike prototype: app-design.md layout + the shared bench
//! instrumentation. Transcript markdown is rune-kit's `Markdown` (selectable, one selection group
//! across the timeline, as session-view does); both lists are `El::virtual_rows`.
#[path = "../../shared/bench.rs"]
mod bench;
#[path = "../../shared/fixture.rs"]
mod fixture;

use std::rc::Rc;
use std::time::Duration;

use fixture::{Item, Kind, Status};
use rune::tok::TextStyle;
use rune::{AppSpec, Color, Cx, El, Family, FrameOutcome, GrowthSpec, ScrollSpec, TextEdit, Tx, col, el, row, text, text_input};
use rune_kit::{Markdown, MarkdownStyle};

const COL_W: f32 = 890.0;

thread_local! {
    static PHASES: std::cell::RefCell<(f64, f64, f64)> = const { std::cell::RefCell::new((0.0, 0.0, 0.0)) };
}

fn c(hex: &str) -> Color {
    rune::color::hex(hex).expect("hex colour")
}

struct Tok {
    bg: Color,
    sidebar: Color,
    sel: Color,
    bubble: Color,
    composer: Color,
    hair: Color,
    card_border: Color,
    text: Color,
    muted: Color,
    link: Color,
    accent: Color,
    add: Color,
}

fn tok() -> Tok {
    Tok {
        bg: c("#191919"),
        sidebar: c("#1f1f1f"),
        sel: c("#404040"),
        bubble: c("#252525"),
        composer: c("#303030"),
        hair: c("#302f30"),
        card_border: c("#222222"),
        text: c("#efefef"),
        muted: c("#9c9c9c"),
        link: c("#6f9ef5"),
        accent: c("#e17051"),
        add: c("#00ec3f"),
    }
}

const BODY: TextStyle = TextStyle::new(17.0, 400.0).lh(28.0);
const SMALL: TextStyle = TextStyle::new(13.0, 400.0);
const LABEL: TextStyle = TextStyle::new(15.0, 400.0);
const MONO13: TextStyle = TextStyle::new(13.0, 400.0).mono();
const MONO15: TextStyle = TextStyle::new(15.0, 400.0).mono();

struct State {
    mode: bench::Mode,
    items: Vec<Item>,
    md_style: Rc<MarkdownStyle>,
    comps: Vec<fixture::Competition>,
    selected: usize,
    ledger: Rc<Vec<fixture::LedgerRow>>,
    composer: TextEdit,
    streamed: usize,
    next_tick: f64,
    started: bool,
}

fn init() -> State {
    let t = tok();
    let style = MarkdownStyle::neutral(true)
        .text(t.text)
        .muted(t.muted)
        .link(t.link)
        .inline_code_bg(c("#2a2a2a"))
        .inline_code_text(c("#e6c07b"))
        .code_block(c("#222222"), c("#222222"))
        .code_block_radius(12.0)
        .body_font(BODY)
        .heading_font(2, TextStyle::new(22.0, 600.0))
        .code_block_font(TextStyle::new(14.0, 400.0).mono().lh(21.0))
        .selection(c("#3a5a8c"))
        // the iced and GPUI prototypes draw code unhighlighted; HK_DIAG_NO_SYNTAX matches them
        .syntax_highlight(std::env::var_os("HK_DIAG_NO_SYNTAX").is_none());
    State {
        mode: bench::mode(),
        items: fixture::transcript(),
        md_style: Rc::new(style),
        comps: fixture::competitions(),
        selected: 0,
        ledger: Rc::new(fixture::ledger()),
        composer: TextEdit::default(),
        streamed: 0,
        next_tick: 0.0,
        started: false,
    }
}

/// Timers: the streaming append (30/s) and, for the startup bench, one extra frame.
fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if !s.started {
        s.started = true;
        if s.mode == bench::Mode::Type {
            tx.focus("composer", false);
        }
        if s.mode == bench::Mode::Startup {
            tx.wake_after(Duration::from_millis(1));
        }
        s.next_tick = now + 0.033;
    }
    if s.mode == bench::Mode::Stream {
        if now >= s.next_tick {
            let t = bench::mono_ns();
            let line = fixture::stream_line(s.streamed);
            s.streamed += 1;
            let last = s.items.len() - 1;
            s.items[last].text.push_str(&line);
            bench::on_append(bench::mono_ns() - t);
            s.next_tick += 0.033;
            changed = true;
        }
        tx.wake_after(Duration::from_secs_f64((s.next_tick - now).max(0.001)));
    }
    changed
}

fn item_view(s: &State, i: usize) -> El {
    let t = tok();
    let it = &s.items[i];
    let inner = match it.kind {
        Kind::Assistant => Markdown::new(it.text.as_str())
            .selectable(true)
            .streaming(i == s.items.len() - 1 && s.mode == bench::Mode::Stream)
            .render(&s.md_style)
            // join the timeline's one selection (session-view does the same), so a drag runs
            // from one message into the next
            .selection_group(false),
        Kind::User => row()
            .w_full()
            .justify_end()
            .child(
                col()
                    .max_w(620.0)
                    .px(18.0)
                    .py(12.0)
                    .radius(12.0)
                    .fill(t.bubble)
                    .child(text(it.text.clone()).font(BODY).color(t.text).wrap().selectable(true)),
            ),
        Kind::Tool => text(format!("{} ›", it.text)).font(LABEL).color(t.muted),
        Kind::Result => {
            let r = it.result.as_ref().unwrap();
            let gc = if r.gain >= 0.0 { t.add } else { t.accent };
            let kv = |k: &str, v: String, col_: Color| {
                col().gap(2.0).child(text(k.to_string()).font(TextStyle::new(12.0, 400.0)).color(t.muted)).child(text(v).font(MONO15).color(col_))
            };
            col()
                .w_full()
                .px(18.0)
                .py(14.0)
                .radius(12.0)
                .border(1.0, t.card_border)
                .gap(10.0)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .child(text(format!("exp-{:04} result", r.exp)).font(LABEL).color(t.text))
                        .child(text(r.verdict.to_string()).font(TextStyle::new(14.0, 400.0)).color(if r.verdict == "pass" { t.add } else { t.accent })),
                )
                .child(
                    row()
                        .gap(36.0)
                        .child(kv("holdout", format!("{:.5}", r.holdout), t.text))
                        .child(kv("gain", format!("{:+.5}", r.gain), gc))
                        .child(kv("95% CI", format!("[{:+.4}, {:+.4}]", r.ci_lo, r.ci_hi), t.text))
                        .child(kv("P(better)", format!("{:.2}", r.p_better), t.text)),
                )
        }
    };
    // Rows take internal padding, not margins (virtual_rows' rule).
    col().w_full().pb(20.0).child(inner)
}

fn title_bar(t: &Tok) -> El {
    let icon = |s: &str| text(s.to_string()).font(TextStyle::new(18.0, 400.0)).color(t.muted);
    let seg = row()
        .gap(2.0)
        .padding(2.0)
        .radius(10.0)
        .fill(c("#262626"))
        .child(col().px(10.0).py(4.0).child(text("Overview").font(TextStyle::new(14.0, 400.0)).color(t.muted)))
        .child(col().px(10.0).py(4.0).radius(8.0).fill(t.sel).child(text("Competition").font(TextStyle::new(14.0, 400.0)).color(t.text)));
    let panes = ["Ledger", "Ideas", "Plan", "Jobs", "Diff", "Compute", "Gates"];
    row()
        .key("titlebar")
        .w_full()
        .h(60.0)
        .center_y()
        .fill(t.bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hair)
        .child(row().w(380.0).px(18.0).gap(16.0).center_y().child(icon("≡")).child(icon("▢")).child(icon("‹")).child(icon("›")).child(seg))
        .child(
            row()
                .grow(1.0)
                .px(24.0)
                .gap(6.0)
                .child(text("titanic").font(TextStyle::new(16.0, 400.0)).color(t.text))
                .child(text("· experimenting ▾").font(TextStyle::new(16.0, 400.0)).color(t.muted)),
        )
        .child(
            row()
                .gap(18.0)
                .pr(18.0)
                .center_y()
                .child(row().gap(14.0).children(panes.iter().map(|p| text(p.to_string()).font(SMALL).color(t.muted))))
                .child(col().px(12.0).py(5.0).radius(8.0).fill(t.composer).child(text("Share").font(SMALL).color(t.text)))
                .child(row().gap(8.0).children((0..3).map(|_| el().size(12.0, 12.0).radius(6.0).fill(c("#555555"))))),
        )
}

fn sidebar(s: &State, t: &Tok) -> El {
    let nav = ["⌂  Overview", "✉  Inbox", "✦  Ideas", "▤  Compute", "⚙  Settings"];
    let mut list = col().key("sidebar-list").w_full().px(12.0).py(8.0);
    for n in nav {
        list = list.child(row().h(45.0).px(12.0).center_y().child(text(n.to_string()).font(TextStyle::new(17.0, 400.0)).color(t.text)));
    }
    let mut group = "";
    for (i, cp) in s.comps.iter().enumerate() {
        if cp.group != group {
            group = cp.group;
            list = list.child(col().pt(18.0).pb(6.0).pl(12.0).child(text(format!("{group} ▾")).font(TextStyle::new(14.0, 400.0)).color(t.muted)));
        }
        let dc = match cp.status {
            Status::Running => t.add,
            Status::Gate => t.accent,
            Status::Paused => t.muted,
            Status::LimitPaused => c("#d6b656"),
        };
        let sel = i == s.selected;
        let mut r = row()
            .key(format!("comp-{i}"))
            .role("button")
            .h(45.0)
            .px(12.0)
            .gap(10.0)
            .center_y()
            .radius(12.0)
            .fill(if sel { t.sel } else { Color::TRANSPARENT })
            .hover(if sel { t.sel } else { c("#2a2a2a") })
            .on_press(move |s: &mut State| s.selected = i)
            .child(el().size(8.0, 8.0).radius(4.0).fill(dc))
            .child(row().grow(1.0).child(text(cp.name.clone()).font(TextStyle::new(17.0, 400.0)).color(t.text)))
            .child(text(format!("{:.4}", cp.score)).font(MONO13).color(t.muted))
            .child(text(format!("−{:.3}", cp.gap)).font(MONO13).color(t.muted));
        if cp.gates > 0 {
            r = r.child(col().px(7.0).radius(9.0).fill(t.accent).child(text(cp.gates.to_string()).font(TextStyle::new(12.0, 400.0)).color(t.text)));
        }
        if sel {
            r = r.child(text("⋯").font(TextStyle::new(16.0, 400.0)).color(t.muted));
        }
        list = list.child(r);
    }
    let account = row()
        .w_full()
        .px(22.0)
        .py(12.0)
        .gap(12.0)
        .center_y()
        .child(text("A").font(LABEL).color(t.text))
        .child(col().grow(1.0).child(text("5h 42% · 7d 18%").font(SMALL).color(t.muted)).child(text("Kaggle GPU 11.5 / 30 h").font(SMALL).color(t.muted)))
        .child(col().px(10.0).py(3.0).radius(10.0).fill(t.composer).child(text("● Running").font(SMALL).color(t.add)));
    col()
        .key("sidebar")
        .w(380.0)
        .h_full()
        .fill(t.sidebar)
        .child(col().key("sidebar-scroll").w_full().grow(1.0).scroll(ScrollSpec::default()).child(list))
        .child(account)
}

fn transcript(s: &State) -> El {
    let n = s.items.len();
    let rows = col()
        .key("rows")
        .w(COL_W)
        .growth(GrowthSpec::default())
        // One selection across the timeline (session-view does the same).
        .selection_group(true)
        .virtual_rows(n, 80.0, |_: &State, i| format!("it-{i}").into(), |s: &State, i| {
            // memo: a row builds once per version (its text length changes only while streaming)
            if memo_on() { rune::memo(format!("m-{i}"), (i, s.items[i].text.len(), s.mode == bench::Mode::Stream), || item_view(s, i)) } else { item_view(s, i) }
        });
    // diagnostic: HK_DIAG_OVERSCAN=0.5 mounts fewer off-screen rows than the default 2 viewports
    let rows = match std::env::var("HK_DIAG_OVERSCAN").ok().and_then(|v| v.parse::<f32>().ok()) {
        Some(o) => rows.virtual_overscan(o, o * 0.5),
        None => rows,
    };
    let spec = if s.mode == bench::Mode::Stream { ScrollSpec::stick_bottom() } else { ScrollSpec::default() };
    col()
        .key("transcript")
        .w_full()
        .grow(1.0)
        .scroll(spec)
        .child(row().w_full().justify_center_compat().pt(24.0).child(rows))
}

trait Compat {
    fn justify_center_compat(self) -> Self;
}
impl Compat for El {
    fn justify_center_compat(self) -> Self {
        self.center()
    }
}

fn main_column(s: &State, t: &Tok) -> El {
    let activity = row()
        .w(COL_W)
        .gap(8.0)
        .center_y()
        .child(text("⁘").font(TextStyle::new(18.0, 400.0)).color(t.accent))
        .child(text("smoke kernel on Kaggle").font(LABEL).color(t.muted))
        .child(text("· 2m 14s ›").font(LABEL).color(t.muted));
    let composer = row()
        .w(COL_W)
        .px(18.0)
        .py(14.0)
        .radius(16.0)
        .fill(t.composer)
        .gap(14.0)
        .center_y()
        .child(text("+").font(TextStyle::new(22.0, 400.0)).color(t.muted))
        .child(
            row().grow(1.0).child(
                text_input(&s.composer, BODY)
                    .key("composer")
                    .label("Message")
                    .w_full()
                    .color(t.text)
                    .on_edit(|s: &mut State| &mut s.composer)
                    .on_input_change(|_: &mut State, tx: &mut Tx| {
                        if let Some(at) = tx.input_time() {
                            let ago = at.elapsed().as_nanos() as u64;
                            bench::on_key_at(bench::mono_ns().saturating_sub(ago));
                        }
                    }),
            ),
        )
        .child(text("↵").font(TextStyle::new(18.0, 400.0)).color(t.muted));
    let pickers = row()
        .w(COL_W)
        .px(12.0)
        .gap(18.0)
        .child(text("Opus · high").font(SMALL).color(t.muted))
        .child(text("Limits: default").font(SMALL).color(t.muted))
        .child(text("● run").font(SMALL).color(t.add));
    col()
        .key("main")
        .grow(1.0)
        .h_full()
        .fill(t.bg)
        .child(transcript(s))
        .child(col().w_full().py(10.0).gap(10.0).center().child(activity).child(composer).child(pickers))
}

fn ledger_pane(s: &State, t: &Tok) -> El {
    let cols: [(&str, f32); 7] = [("exp", 52.0), ("parent", 56.0), ("idea", 150.0), ("CV", 64.0), ("LB", 64.0), ("gain", 70.0), ("status", 70.0)];
    let header = row().gap(4.0).px(12.0).py(6.0).children(cols.iter().map(|(n, w)| row().w(*w).child(text(n.to_string()).font(SMALL).color(t.muted))));
    let n = s.ledger.len();
    let rows = col()
        .key("ledger-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(n, 28.0, |_: &State, i| format!("lr-{i}").into(), |s: &State, i| {
            let t = tok();
            let r = &s.ledger[i];
            let gc = if r.gain >= 0.0 { t.add } else { t.accent };
            let cell = |v: String, w: f32, col_: Color| row().w(w).child(text(v).font(MONO13).color(col_).truncate());
            row()
                .w_full()
                .h(28.0)
                .px(12.0)
                .gap(4.0)
                .center_y()
                .child(cell(r.exp.to_string(), 52.0, t.text))
                .child(cell(r.parent.to_string(), 56.0, t.muted))
                .child(row().w(150.0).child(text(r.idea.clone()).font(SMALL).color(t.text).truncate()))
                .child(cell(format!("{:.4}", r.cv), 64.0, t.text))
                .child(cell(r.lb.map(|v| format!("{v:.4}")).unwrap_or("—".into()), 64.0, t.muted))
                .child(cell(format!("{:+.4}", r.gain), 70.0, gc))
                .child(cell(r.status.to_string(), 70.0, t.muted))
        });
    let head = row()
        .w_full()
        .gap(10.0)
        .px(14.0)
        .py(12.0)
        .child(text("‹").font(LABEL).color(t.muted))
        .child(row().grow(1.0).child(text("Ledger").font(LABEL).color(t.text)))
        .child(text("■  ⤢  ✕").font(TextStyle::new(14.0, 400.0)).color(t.muted));
    col()
        .key("ledger")
        .w(500.0)
        .h_full()
        .fill(t.bg)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hair)
        .child(head)
        .child(header)
        .child(col().key("ledger-scroll").w_full().grow(1.0).scroll(ScrollSpec::default()).child(rows))
}

/// Static chrome and settled rows are memoized (Rune's idiom); HK_DIAG_NO_MEMO turns it off.
fn memo_on() -> bool {
    std::env::var_os("HK_DIAG_NO_MEMO").is_none()
}

fn view(s: &State, _cx: &mut Cx<State>) -> El {
    let t = tok();
    col()
        .w_full()
        .h_full()
        .fill(t.bg)
        // hears every wheel event before any scroll view (does not consume it)
        .on_wheel(|_: &mut State, _e, _tx: &mut Tx| {
            bench::on_wheel();
            false
        })
        .child(if memo_on() { rune::memo("title", 0u8, || title_bar(&t)) } else { title_bar(&t) })
        .child(
            row()
                .w_full()
                .grow(1.0)
                .child(if memo_on() { rune::memo("sidebar", s.selected, || sidebar(s, &t)) } else { sidebar(s, &t) })
                .child(main_column(s, &t))
                .child(if memo_on() { rune::memo("ledger", 0u8, || ledger_pane(s, &t)) } else { ledger_pane(s, &t) }),
        )
}

/// Keep the app on the AMD iGPU (same pinning as the iced and GPUI prototypes).
fn pin_igpu() {
    if std::env::var_os("HK_ANY_GPU").is_some() {
        return;
    }
    let set = |k: &str, v: &str| {
        if std::env::var_os(k).is_none() {
            unsafe { std::env::set_var(k, v) }
        }
    };
    set("VK_DRIVER_FILES", "/usr/share/vulkan/icd.d/radeon_icd.json");
    set("__EGL_VENDOR_LIBRARY_FILENAMES", "/usr/share/glvnd/egl_vendor.d/50_mesa.json");
    // render 1:1 like the other two prototypes instead of Xft.dpi=106 (1.104x)
    set("WINIT_X11_SCALE_FACTOR", "1");
}

fn main() {
    bench::init();
    pin_igpu();
    let mode = bench::mode();
    // Rune's own tooling flags (--snap/--tree/--script) also work; our --bench is ours.
    let args: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with("--bench") && !matches!(a.as_str(), "startup" | "scroll" | "idle" | "stream" | "type")).collect();
    bench::start("rune", mode);
    // HK_BUNDLE_FONTS=1: register the app's faces and load no system font (what a shipped app
    // would do with embedded font bytes); without it, the faces come from fontconfig.
    let fonts: &'static [&'static [u8]] = if std::env::var_os("HK_BUNDLE_FONTS").is_some() {
        rune::text::set_system_fonts(false);
        let faces: Vec<&'static [u8]> = [
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-SemiBold.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        ]
        .iter()
        .map(|p| &*Box::leak(std::fs::read(p).expect("font file").into_boxed_slice()))
        .collect();
        Box::leak(faces.into_boxed_slice())
    } else {
        &[]
    };
    let spec = AppSpec {
        fonts,
        families: ("Noto Sans", "DejaVu Sans Mono"),
        poll: Some(poll),
        ..AppSpec::new("hk spike (rune)", (1887.0, 1068.0), init, view)
    };
    let _ = Family::Sans;
    rune::App::new(spec)
        .args(args)
        .on_frame_encoded(|f: &rune::FrameEncoded| {
            if f.outcome() == FrameOutcome::Drawn {
                let wall = f.started().map(|s| f.at().saturating_duration_since(s).as_nanos() as u64);
                bench::frame_report(wall);
                // Rune's own split of each drawn frame: update (view/commit/layout) vs encode
                PHASES.with(|p| {
                    let mut p = p.borrow_mut();
                    p.0 += 1.0;
                    p.1 += f.update_ms().unwrap_or(0.0);
                    p.2 += f.encode_ms().unwrap_or(0.0);
                    if p.0 as u64 % 50 == 0 {
                        bench::set_note(&format!("rune avg update {:.2} ms, encode {:.2} ms over {} frames", p.1 / p.0, p.2 / p.0, p.0));
                    }
                });
            }
        })
        .run();
}
