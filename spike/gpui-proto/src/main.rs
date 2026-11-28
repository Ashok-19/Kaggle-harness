//! GPUI (gpui-pre 0.3.14) + gpui-component 0.11.0 spike prototype:
//! app-design.md layout + the shared bench instrumentation.
#[path = "../../shared/bench.rs"]
mod bench;
#[path = "../../shared/fixture.rs"]
mod fixture;

use std::time::Duration;

use fixture::{Item, Kind, Status};
use gpui::prelude::*;
use gpui::{
    canvas, div, list, px, rgb, size, uniform_list, App, Bounds, Context, DispatchPhase, Entity,
    FollowMode, FontWeight, Hsla, KeyDownEvent, ListAlignment, ListState, ScrollEvent,
    SharedString, Window, WindowBounds, WindowOptions,
};
use gpui_component::input::{Input, InputState};
use gpui_component::text::{TextView, TextViewState};
use gpui_component::{Root, Theme, ThemeMode};

// ---- tokens (docs/app-design.md) ----
const BG: u32 = 0x191919;
const SIDEBAR: u32 = 0x1f1f1f;
const SEL: u32 = 0x404040;
const BUBBLE: u32 = 0x252525;
const COMPOSER: u32 = 0x303030;
const HAIR: u32 = 0x302f30;
const CARD_BORDER: u32 = 0x222222;
const TEXT: u32 = 0xefefef;
const MUTED: u32 = 0x9c9c9c;
const LINK: u32 = 0x6f9ef5;
const ACCENT: u32 = 0xe17051;
const ADD: u32 = 0x00ec3f;
const SANS: &str = "Noto Sans";
const MONO: &str = "DejaVu Sans Mono";
const COL_W: f32 = 890.0;

/// Keep the app on the AMD iGPU (see iced-proto for the same pinning).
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
    // only the Mesa EGL vendor, so wgpu's GL probe does not load libEGL_nvidia
    set("__EGL_VENDOR_LIBRARY_FILENAMES", "/usr/share/glvnd/egl_vendor.d/50_mesa.json");
    set("ZED_DEVICE_ID", "0x1636");
}

fn main() {
    bench::init();
    pin_igpu();
    if std::env::var_os("HK_LOG").is_some() {
        env_logger::Builder::new().parse_filters("gpui_wgpu=info,gpui_linux=info").init();
    }
    let mode = bench::mode();
    bench::start("gpui", mode);
    let trace = |what: &str| {
        if std::env::var_os("HK_TRACE").is_some() {
            let t0 = bench::REC.lock().unwrap().t_main;
            eprintln!("TRACE {:8.1} ms  {what}", (bench::mono_ns() - t0) as f64 / 1e6);
        }
    };
    trace("before application()");
    gpui_platform::application().run(move |cx: &mut App| {
        trace("run callback (platform up)");
        gpui_component::init(cx);
        trace("gpui_component::init done");
        Theme::change(ThemeMode::Dark, None, cx);
        Theme::update(cx, |t| {
            t.font_family = SANS.into();
            t.mono_font_family = MONO.into();
            t.font_size = px(17.);
            t.mono_font_size = px(14.);
            t.colors.background = rgb(BG).into();
            t.colors.foreground = rgb(TEXT).into();
            t.colors.muted = rgb(0x262626).into();
            t.colors.muted_foreground = rgb(MUTED).into();
            t.colors.link = rgb(LINK).into();
            t.colors.border = rgb(HAIR).into();
            t.colors.selection = Hsla::from(rgb(0x3a5a8c));
        });
        let bounds = Bounds::centered(None, size(px(1887.), px(1068.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                window_decorations: Some(gpui::WindowDecorations::Client),
                ..Default::default()
            },
            |window, cx| {
                trace("window created (GPU context + surface)");
                let view = cx.new(|cx| HkApp::new(mode, window, cx));
                trace("HkApp::new done (fixture built)");
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .expect("open window");
        cx.activate(true);
    });
}

struct HkApp {
    mode: bench::Mode,
    items: Vec<Item>,
    md: Vec<SharedString>,
    /// The streaming (last) message uses a TextViewState entity so appends are incremental.
    tail: Entity<TextViewState>,
    list: ListState,
    title: Entity<TitleView>,
    sidebar: Entity<SidebarView>,
    ledger: Entity<LedgerView>,
    composer: Entity<InputState>,
    streamed: usize,
    _tasks: Vec<gpui::Task<()>>,
}

impl HkApp {
    fn new(mode: bench::Mode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let items = fixture::transcript();
        let last_text = items.last().unwrap().text.clone();
        let md = items.iter().map(|i| SharedString::from(i.text.clone())).collect();
        let list = ListState::new(items.len(), ListAlignment::Top, px(600.));
        let composer = cx.new(|cx| InputState::new(window, cx).placeholder("Message the strategist or add an idea…"));
        let mut tasks = Vec::new();
        if mode == bench::Mode::Stream {
            list.set_follow_mode(FollowMode::Tail);
            list.scroll_to_end();
            tasks.push(cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(33)).await;
                let ok = this.update(cx, |this, cx| this.append(cx)).is_ok();
                if !ok {
                    break;
                }
            }));
        }
        if mode == bench::Mode::Type {
            composer.update(cx, |s, cx| s.focus(window, cx));
        }
        HkApp {
            mode,
            items,
            tail: cx.new(|cx| TextViewState::markdown(&last_text, cx)),
            md,
            list,
            title: cx.new(|_| TitleView),
            sidebar: cx.new(|_| SidebarView { comps: fixture::competitions(), selected: 0 }),
            ledger: cx.new(|_| LedgerView { ledger: std::rc::Rc::new(fixture::ledger()) }),
            composer,
            streamed: 0,
            _tasks: tasks,
        }
    }

    fn append(&mut self, cx: &mut Context<Self>) {
        let t = bench::mono_ns();
        let line = fixture::stream_line(self.streamed);
        self.streamed += 1;
        let last = self.items.len() - 1;
        self.items[last].text.push_str(&line);
        if std::env::var_os("HK_DIAG_FULL_REPARSE").is_some() {
            self.md[last] = SharedString::from(self.items[last].text.clone());
            let t = self.md[last].clone();
            self.tail.update(cx, |s, cx| s.set_text(&t, cx));
        } else {
            self.tail.update(cx, |s, cx| s.push_str(&line, cx));
        }
        self.list.remeasure_items(last..last + 1);
        cx.notify();
        bench::on_append(bench::mono_ns() - t);
    }

    fn render_item(&self, i: usize) -> gpui::AnyElement {
        let it = &self.items[i];
        let inner: gpui::AnyElement = match it.kind {
            Kind::Assistant if std::env::var_os("HK_DIAG_NO_TEXTVIEW").is_some() => div().text_size(px(17.)).child(self.md[i].clone()).into_any_element(),
            Kind::Assistant if i == self.items.len() - 1 => TextView::new(&self.tail)
                .selectable(true)
                .text_size(px(17.))
                .line_height(px(28.))
                .text_color(rgb(TEXT))
                .into_any_element(),
            Kind::Assistant => TextView::markdown(("md", i), self.md[i].clone())
                .selectable(true)
                .text_size(px(17.))
                .line_height(px(28.))
                .text_color(rgb(TEXT))
                .into_any_element(),
            Kind::User => div()
                .flex()
                .child(div().flex_1())
                .child(
                    div().max_w(px(620.)).px(px(18.)).py(px(12.)).rounded(px(12.)).bg(rgb(BUBBLE))
                        .text_size(px(17.)).line_height(px(28.)).text_color(rgb(TEXT))
                        .child(self.md[i].clone()),
                )
                .into_any_element(),
            Kind::Tool => div().text_size(px(15.)).text_color(rgb(MUTED)).child(format!("{} ›", it.text)).into_any_element(),
            Kind::Result => {
                let r = it.result.as_ref().unwrap();
                let gc = if r.gain >= 0.0 { ADD } else { ACCENT };
                let kv = |k: &'static str, v: String, c: u32| {
                    div().flex().flex_col().gap(px(2.))
                        .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(k))
                        .child(div().font_family(MONO).text_size(px(15.)).text_color(rgb(c)).child(v))
                };
                div()
                    .px(px(18.))
                    .py(px(14.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(rgb(CARD_BORDER))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div().flex()
                            .child(div().flex_1().text_size(px(15.)).text_color(rgb(TEXT)).child(format!("exp-{:04} result", r.exp)))
                            .child(div().text_size(px(14.)).text_color(rgb(if r.verdict == "pass" { ADD } else { ACCENT })).child(r.verdict)),
                    )
                    .child(
                        div().flex().gap(px(36.))
                            .child(kv("holdout", format!("{:.5}", r.holdout), TEXT))
                            .child(kv("gain", format!("{:+.5}", r.gain), gc))
                            .child(kv("95% CI", format!("[{:+.4}, {:+.4}]", r.ci_lo, r.ci_hi), TEXT))
                            .child(kv("P(better)", format!("{:.2}", r.p_better), TEXT)),
                    )
                    .into_any_element()
            }
        };
        div().w_full().flex().justify_center().child(div().w(px(COL_W)).pb(px(20.)).child(inner)).into_any_element()
    }

    fn main_column(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let transcript = list(self.list.clone(), move |i, _window, cx| {
            this.upgrade()
                .map(|e| e.read(cx).render_item(i))
                .unwrap_or_else(|| div().into_any_element())
        })
        .pt(px(24.))
        .flex_1()
        .w_full();
        let activity = div()
            .w(px(COL_W))
            .flex()
            .gap(px(8.))
            .items_center()
            .child(div().text_size(px(18.)).text_color(rgb(ACCENT)).child("⁘"))
            .child(div().text_size(px(15.)).text_color(rgb(MUTED)).child("smoke kernel on Kaggle"))
            .child(div().text_size(px(15.)).text_color(rgb(MUTED)).child("· 2m 14s ›"));
        let composer = div()
            .w(px(COL_W))
            .px(px(18.))
            .py(px(14.))
            .rounded(px(16.))
            .bg(rgb(COMPOSER))
            .flex()
            .items_center()
            .gap(px(14.))
            .child(div().text_size(px(22.)).text_color(rgb(MUTED)).child("+"))
            .child(div().flex_1().when(std::env::var_os("HK_DIAG_NO_INPUT").is_none(), |d| d.child(Input::new(&self.composer).appearance(false))))
            .child(div().text_size(px(18.)).text_color(rgb(MUTED)).child("↵"));
        let pickers = div()
            .w(px(COL_W))
            .px(px(12.))
            .flex()
            .gap(px(18.))
            .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child("Opus · high"))
            .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child("Limits: default"))
            .child(div().text_size(px(13.)).text_color(rgb(ADD)).child("● run"));
        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .child(transcript)
            .child(div().py(px(10.)).flex().flex_col().items_center().gap(px(10.)).child(activity).child(composer).child(pickers))
    }

}

impl Render for HkApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        bench::frame_begin();
        if std::env::var_os("HK_TRACE").is_some() && bench::FRAMES.load(std::sync::atomic::Ordering::Relaxed) == 1 {
            eprintln!("TRACE {:8.1} ms  first render()", (bench::mono_ns() - bench::REC.lock().unwrap().t_main) as f64 / 1e6);
        }
        if self.mode == bench::Mode::Startup && !bench::FIRST_FRAME_DONE.load(std::sync::atomic::Ordering::Relaxed) {
            window.request_animation_frame(); // a second frame bounds first present from above
        }
        // last child: marks the end of painting and installs window-level input probes
        let probe = canvas(
            |_, _, _| (),
            |_, _, window, _| {
                window.on_mouse_event(|_: &ScrollEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture {
                        bench::on_wheel()
                    }
                });
                bench::draw_end();
            },
        )
        .absolute()
        .size_0();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family(SANS)
            // root of the focus path: sees every key before the focused input
            .capture_key_down(|_: &KeyDownEvent, _, _| bench::on_key())
            .child(cache_or_not(&self.title, gpui::StyleRefinement::default().w_full().h(px(60.))))
            .child(
                div().flex_1().min_h_0().flex()
                    .child(cache_or_not(&self.sidebar, gpui::StyleRefinement::default().w(px(380.)).h_full()))
                    .child(self.main_column(cx))
                    .child(cache_or_not(&self.ledger, gpui::StyleRefinement::default().w(px(500.)).h_full())),
            )
            .child(probe)
    }
}

/// Static chrome as separate entities so GPUI can reuse their rendered subtree
/// (`Entity::cached`) instead of re-laying them out every frame.
fn cache_or_not<V: Render>(e: &Entity<V>, style: gpui::StyleRefinement) -> gpui::AnyElement {
    if std::env::var_os("HK_DIAG_NO_CACHE").is_some() {
        div().flex_none().child(e.clone()).into_any_element()
    } else {
        e.clone().cached(style).into_any_element()
    }
}

struct TitleView;
impl TitleView {
    fn title_bar(&self) -> impl IntoElement {
        let icon = |s: &'static str| div().text_size(px(18.)).text_color(rgb(MUTED)).child(s);
        let seg = div()
            .flex()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(10.))
            .bg(rgb(0x262626))
            .child(div().px(px(10.)).py(px(4.)).text_size(px(14.)).text_color(rgb(MUTED)).child("Overview"))
            .child(div().px(px(10.)).py(px(4.)).rounded(px(8.)).bg(rgb(SEL)).text_size(px(14.)).text_color(rgb(TEXT)).child("Competition"));
        let panes = ["Ledger", "Ideas", "Plan", "Jobs", "Diff", "Compute", "Gates"];
        div()
            .id("titlebar")
            .h(px(60.))
            .w_full()
            .flex()
            .items_center()
            .bg(rgb(BG))
            .border_b_1()
            .border_color(rgb(HAIR))
            .child(
                div().w(px(380.)).px(px(18.)).flex().gap(px(16.)).items_center()
                    .child(icon("≡")).child(icon("▢")).child(icon("‹")).child(icon("›")).child(seg),
            )
            .child(
                div().flex_1().px(px(24.)).flex().gap(px(6.))
                    .child(div().text_size(px(16.)).text_color(rgb(TEXT)).child("titanic"))
                    .child(div().text_size(px(16.)).text_color(rgb(MUTED)).child("· experimenting ▾")),
            )
            .child(
                div().flex().gap(px(18.)).items_center().pr(px(18.))
                    .child(div().flex().gap(px(14.)).children(panes.iter().map(|p| div().text_size(px(13.)).text_color(rgb(MUTED)).child(*p))))
                    .child(div().px(px(12.)).py(px(5.)).rounded(px(8.)).bg(rgb(COMPOSER)).text_size(px(13.)).text_color(rgb(TEXT)).child("Share"))
                    .child(div().flex().gap(px(8.)).children((0..3).map(|_| div().size(px(12.)).rounded_full().bg(rgb(0x555555))))),
            )
    }

}
impl Render for TitleView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.title_bar()
    }
}

struct SidebarView {
    comps: Vec<fixture::Competition>,
    selected: usize,
}
impl SidebarView {
    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let nav = ["⌂  Overview", "✉  Inbox", "✦  Ideas", "▤  Compute", "⚙  Settings"];
        let mut col = div().id("sidebar-scroll").flex().flex_col().px(px(12.)).py(px(8.)).flex_1().overflow_y_scroll();
        for n in nav {
            col = col.child(div().h(px(45.)).px(px(12.)).flex().items_center().text_size(px(17.)).text_color(rgb(TEXT)).child(n));
        }
        let mut group = "";
        for (i, c) in self.comps.iter().enumerate() {
            if c.group != group {
                group = c.group;
                col = col.child(div().pt(px(18.)).pb(px(6.)).pl(px(12.)).text_size(px(14.)).text_color(rgb(MUTED)).child(format!("{group} ▾")));
            }
            let dc = match c.status {
                Status::Running => ADD,
                Status::Gate => ACCENT,
                Status::Paused => MUTED,
                Status::LimitPaused => 0xd6b656,
            };
            let sel = i == self.selected;
            let mut r = div()
                .id(("comp", i))
                .h(px(45.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(12.))
                .when(sel, |d| d.bg(rgb(SEL)))
                .when(!sel, |d| d.hover(|s| s.bg(rgb(0x2a2a2a))))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = i;
                    cx.notify();
                }))
                .child(div().size(px(8.)).rounded_full().bg(rgb(dc)))
                .child(div().flex_1().text_size(px(17.)).text_color(rgb(TEXT)).child(c.name.clone()))
                .child(div().font_family(MONO).text_size(px(13.)).text_color(rgb(MUTED)).child(format!("{:.4}", c.score)))
                .child(div().font_family(MONO).text_size(px(13.)).text_color(rgb(MUTED)).child(format!("−{:.3}", c.gap)));
            if c.gates > 0 {
                r = r.child(div().px(px(7.)).rounded(px(9.)).bg(rgb(ACCENT)).text_size(px(12.)).text_color(rgb(TEXT)).child(c.gates.to_string()));
            }
            if sel {
                r = r.child(div().text_size(px(16.)).text_color(rgb(MUTED)).child("⋯"));
            }
            col = col.child(r);
        }
        let account = div()
            .px(px(22.))
            .py(px(12.))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(div().text_size(px(15.)).text_color(rgb(TEXT)).child("A"))
            .child(
                div().flex().flex_col()
                    .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child("5h 42% · 7d 18%"))
                    .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child("Kaggle GPU 11.5 / 30 h")),
            )
            .child(div().flex_1())
            .child(div().px(px(10.)).py(px(3.)).rounded(px(10.)).bg(rgb(COMPOSER)).text_size(px(13.)).text_color(rgb(ADD)).child("● Running"));
        div().w(px(380.)).h_full().flex().flex_col().bg(rgb(SIDEBAR)).child(col).child(account)
    }
}
impl Render for SidebarView {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sidebar(cx)
    }
}

struct LedgerView {
    ledger: std::rc::Rc<Vec<fixture::LedgerRow>>,
}
impl LedgerView {
    fn ledger_pane(&self) -> impl IntoElement {
        let cols: [(&str, f32); 7] = [("exp", 52.), ("parent", 56.), ("idea", 150.), ("CV", 64.), ("LB", 64.), ("gain", 70.), ("status", 70.)];
        let header = div().flex().gap(px(4.)).px(px(12.)).py(px(6.)).children(
            cols.iter().map(|(n, w)| div().w(px(*w)).text_size(px(13.)).text_color(rgb(MUTED)).child(*n)),
        );
        let rows = self.ledger.clone();
        let table = uniform_list("ledger", rows.len(), move |range, _w, _cx| {
            range
                .map(|i| {
                    let r = &rows[i];
                    let gc = if r.gain >= 0.0 { ADD } else { ACCENT };
                    let cell = |s: String, w: f32, c: u32| div().w(px(w)).flex_none().overflow_hidden().whitespace_nowrap().font_family(MONO).text_size(px(13.)).text_color(rgb(c)).child(s);
                    div()
                        .h(px(28.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(cell(r.exp.to_string(), 52., TEXT))
                        .child(cell(r.parent.to_string(), 56., MUTED))
                        .child(div().w(px(150.)).flex_none().overflow_hidden().whitespace_nowrap().text_size(px(13.)).text_color(rgb(TEXT)).child(r.idea.clone()))
                        .child(cell(format!("{:.4}", r.cv), 64., TEXT))
                        .child(cell(r.lb.map(|v| format!("{v:.4}")).unwrap_or("—".into()), 64., MUTED))
                        .child(cell(format!("{:+.4}", r.gain), 70., gc))
                        .child(cell(r.status.to_string(), 70., MUTED))
                })
                .collect()
        })
        .flex_1();
        let head = div()
            .flex()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .child(div().text_color(rgb(MUTED)).child("‹"))
            .child(div().flex_1().text_size(px(15.)).text_color(rgb(TEXT)).font_weight(FontWeight::NORMAL).child("Ledger"))
            .child(div().text_size(px(14.)).text_color(rgb(MUTED)).child("■  ⤢  ✕"));
        div().w(px(500.)).h_full().flex().flex_col().bg(rgb(BG)).border_l_1().border_color(rgb(HAIR)).child(head).child(header).child(table)
    }
}
impl Render for LedgerView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.ledger_pane()
    }
}
