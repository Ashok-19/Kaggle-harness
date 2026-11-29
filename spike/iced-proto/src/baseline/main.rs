//! The original iced 0.14 spike prototype (stock markdown widgets, hand-rolled virtualisation),
//! kept as a baseline for same-load comparisons with the hk-ui build in ../main.rs.
#[path = "../../../shared/bench.rs"]
mod bench;
#[path = "../../../shared/fixture.rs"]
mod fixture;
#[path = "../probe.rs"]
mod probe;

use fixture::{Item, Kind, Status};
use iced::widget::{
    button, column, container, keyed_column, markdown, operation, rich_text, row, scrollable,
    sensor, text, text_input, Space,
};
use iced::{border, color, Background, Border, Color, Element, Font, Length, Padding, Size, Subscription, Task, Theme};

// ---- tokens (docs/app-design.md) ----
const BG: Color = color!(0x191919);
const SIDEBAR: Color = color!(0x1f1f1f);
const SEL: Color = color!(0x404040);
const BUBBLE: Color = color!(0x252525);
const COMPOSER: Color = color!(0x303030);
const HAIR: Color = color!(0x302f30);
const CARD_BORDER: Color = color!(0x222222);
const TEXT: Color = color!(0xefefef);
const MUTED: Color = color!(0x9c9c9c);
const LINK: Color = color!(0x6f9ef5);
const ACCENT: Color = color!(0xe17051);
const ADD: Color = color!(0x00ec3f);
const SANS: Font = Font::with_name("Noto Sans");
const MONO: Font = Font::with_name("DejaVu Sans Mono");
const BODY: f32 = 17.0;
const LINE: f32 = 28.0;
const COL_W: f32 = 890.0;
const ROW_H: f32 = 28.0;
const OVERSCAN: f32 = 600.0;

/// Keep the app on the AMD iGPU: wgpu's default (and iced's) is HighPerformance,
/// which picks the RTX 3050 and wakes it. HK_ANY_GPU=1 disables the pinning.
fn pin_igpu() {
    if std::env::var_os("HK_ANY_GPU").is_some() {
        return;
    }
    let set = |k: &str, v: &str| {
        if std::env::var_os(k).is_none() {
            std::env::set_var(k, v)
        }
    };
    set("WGPU_POWER_PREF", "low");
    // GPUI renders 1:1 here; make iced match instead of applying Xft.dpi=106 (1.104x)
    set("WINIT_X11_SCALE_FACTOR", "1");
    set("WGPU_BACKEND", "vulkan");
    // only load the radeon Vulkan ICD, so libnvidia-* is never mapped
    set("VK_DRIVER_FILES", "/usr/share/vulkan/icd.d/radeon_icd.json");
    // only the Mesa EGL vendor, so wgpu's GL probe does not load libEGL_nvidia
    set("__EGL_VENDOR_LIBRARY_FILENAMES", "/usr/share/glvnd/egl_vendor.d/50_mesa.json");
}

fn main() -> iced::Result {
    bench::init();
    pin_igpu();
    if std::env::var_os("HK_LOG").is_some() {
        env_logger::Builder::new().parse_filters("iced_wgpu=info").init();
    }
    let mode = bench::mode();
    bench::start("iced", mode);
    iced::application(move || App::new(mode), App::update, App::view)
        .title("hk spike (iced)")
        .subscription(App::subscription)
        .theme(App::theme)
        .default_font(SANS)
        .window(iced::window::Settings {
            size: Size::new(1887.0, 1068.0),
            decorations: false,
            ..Default::default()
        })
        .run()
}

#[derive(Debug, Clone)]
enum Msg {
    Scrolled(f32, f32),
    LedgerScrolled(f32, f32),
    Measured(usize, f32),
    Composer(String),
    Send,
    Select(usize),
    Link(markdown::Uri),
    Tick,
    Frame,
    Noop,
}

struct App {
    mode: bench::Mode,
    items: Vec<Item>,
    md: Vec<Option<markdown::Content>>,
    heights: Vec<f32>,
    prefix: Vec<f32>,
    offset: f32,
    viewport: f32,
    ledger: Vec<fixture::LedgerRow>,
    ledger_offset: f32,
    ledger_viewport: f32,
    comps: Vec<fixture::Competition>,
    selected: usize,
    composer: String,
    streamed: usize,
}

fn estimate(item: &Item) -> f32 {
    let chars_per_line = 95.0;
    match item.kind {
        Kind::Tool => 40.0,
        Kind::Result => 130.0,
        Kind::User => 28.0 * (item.text.len() as f32 / 70.0).ceil() + 52.0,
        Kind::Assistant => {
            let mut h = 24.0;
            let mut in_code = false;
            for l in item.text.lines() {
                if l.starts_with("```") {
                    in_code = !in_code;
                    h += 16.0;
                } else if in_code {
                    h += 20.0;
                } else if l.starts_with("## ") {
                    h += 48.0;
                } else if l.is_empty() {
                    h += 14.0;
                } else {
                    h += LINE * (l.len() as f32 / chars_per_line).ceil();
                }
            }
            h
        }
    }
}

impl App {
    fn new(mode: bench::Mode) -> (Self, Task<Msg>) {
        let items = fixture::transcript();
        let heights: Vec<f32> = items.iter().map(estimate).collect();
        let mut app = App {
            mode,
            md: (0..items.len()).map(|_| None).collect(),
            items,
            prefix: Vec::new(),
            heights,
            offset: 0.0,
            viewport: 1000.0,
            ledger: fixture::ledger(),
            ledger_offset: 0.0,
            ledger_viewport: 900.0,
            comps: fixture::competitions(),
            selected: 0,
            composer: String::new(),
            streamed: 0,
        };
        app.rebuild_prefix();
        let mut task = Task::none();
        if mode == bench::Mode::Stream {
            // start at the bottom, where streaming happens
            app.offset = (app.total() - app.viewport).max(0.0);
            task = operation::snap_to_end("transcript");
        }
        if mode == bench::Mode::Type {
            task = operation::focus("composer");
        }
        app.ensure_parsed();
        (app, task)
    }

    fn total(&self) -> f32 {
        *self.prefix.last().unwrap()
    }

    fn rebuild_prefix(&mut self) {
        self.prefix.clear();
        self.prefix.reserve(self.heights.len() + 1);
        let mut acc = 0.0;
        self.prefix.push(0.0);
        for h in &self.heights {
            acc += h;
            self.prefix.push(acc);
        }
    }

    fn visible(&self) -> (usize, usize) {
        let top = (self.offset - OVERSCAN).max(0.0);
        let bot = self.offset + self.viewport + OVERSCAN;
        let first = self.prefix.partition_point(|p| *p <= top).saturating_sub(1);
        let last = self.prefix.partition_point(|p| *p < bot).min(self.items.len());
        (first, last.max(first + 1))
    }

    fn ensure_parsed(&mut self) {
        let (a, b) = self.visible();
        for i in a..b {
            if self.md[i].is_none() && self.items[i].kind == Kind::Assistant {
                self.md[i] = Some(markdown::Content::parse(&self.items[i].text));
            }
        }
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Scrolled(off, vh) => {
                self.offset = off;
                self.viewport = vh;
                self.ensure_parsed();
            }
            Msg::LedgerScrolled(off, vh) => {
                self.ledger_offset = off;
                self.ledger_viewport = vh;
            }
            Msg::Measured(i, h) => {
                if (self.heights[i] - h).abs() > 0.5 {
                    self.heights[i] = h;
                    self.rebuild_prefix();
                }
            }
            Msg::Composer(s) => self.composer = s,
            Msg::Send => self.composer.clear(),
            Msg::Select(i) => self.selected = i,
            Msg::Link(_) | Msg::Noop | Msg::Frame => {}
            Msg::Tick => {
                let t = bench::mono_ns();
                let line = fixture::stream_line(self.streamed);
                self.streamed += 1;
                let last = self.items.len() - 1;
                self.items[last].text.push_str(&line);
                match &mut self.md[last] {
                    Some(c) => c.push_str(&line),
                    None => self.md[last] = Some(markdown::Content::parse(&self.items[last].text)),
                }
                bench::on_append(bench::mono_ns() - t);
                return operation::snap_to_end("transcript");
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Msg> {
        match self.mode {
            bench::Mode::Stream => iced::time::every(std::time::Duration::from_millis(33)).map(|_| Msg::Tick),
            // startup: a second frame bounds "first present" from above
            bench::Mode::Startup => iced::window::frames().map(|_| Msg::Frame),
            _ => Subscription::none(),
        }
    }

    fn theme(&self) -> Theme {
        Theme::custom(
            "hk-dark".to_string(),
            iced::theme::Palette { background: BG, text: TEXT, primary: LINK, success: ADD, warning: ACCENT, danger: ACCENT },
        )
    }

    fn view(&self) -> Element<'_, Msg> {
        let body = row![self.sidebar(), self.main(), self.ledger_pane()].height(Length::Fill);
        let root = column![self.title_bar(), body];
        probe::Probe::new(container(root).style(|_| bg(BG)).width(Length::Fill).height(Length::Fill)).into()
    }

    fn title_bar(&self) -> Element<'_, Msg> {
        let icon = |s: &'static str| text(s).size(18).color(MUTED);
        let seg = container(
            row![
                container(text("Overview").size(14).color(MUTED)).padding([4, 10]),
                container(text("Competition").size(14).color(TEXT)).padding([4, 10]).style(|_| rounded(SEL, 8.0)),
            ]
            .spacing(2),
        )
        .padding(2)
        .style(|_| rounded(color!(0x262626), 10.0));
        let left = row![icon("≡"), icon("▢"), icon("‹"), icon("›"), seg].spacing(16).align_y(iced::Center);
        let title = row![text("titanic").size(16).color(TEXT), text("· experimenting ▾").size(16).color(MUTED)].spacing(6);
        let pane_labels = ["Ledger", "Ideas", "Plan", "Jobs", "Diff", "Compute", "Gates"];
        let panes2 = row(pane_labels.iter().map(|l| text(*l).size(13).color(MUTED).into())).spacing(14);
        let dots = row![dot(color!(0x555555), 12.0), dot(color!(0x555555), 12.0), dot(color!(0x555555), 12.0)].spacing(8);
        let share = container(text("Share").size(13).color(TEXT)).padding([5, 12]).style(|_| rounded(COMPOSER, 8.0));
        let bar = row![
            container(left).width(380).padding([0, 18]),
            container(title).width(Length::Fill).padding([0, 24]),
            row![panes2, share, dots].spacing(18).align_y(iced::Center),
        ]
        .align_y(iced::Center)
        .padding(Padding { right: 18.0, ..Padding::ZERO });
        container(bar)
            .height(60)
            .center_y(60)
            .width(Length::Fill)
            .style(|_| container::Style { background: Some(BG.into()), border: Border { color: HAIR, width: 0.0, radius: 0.0.into() }, ..Default::default() })
            .into()
    }

    fn sidebar(&self) -> Element<'_, Msg> {
        let nav = ["⌂  Overview", "✉  Inbox", "✦  Ideas", "▤  Compute", "⚙  Settings"];
        let mut col = column![].spacing(0).padding([8, 12]);
        for n in nav {
            col = col.push(container(text(n).size(BODY).color(TEXT)).height(45).center_y(45).padding([0, 12]));
        }
        let mut group = "";
        for (i, c) in self.comps.iter().enumerate() {
            if c.group != group {
                group = c.group;
                col = col.push(container(text(format!("{group} ▾")).size(14).color(MUTED)).padding(Padding { top: 18.0, bottom: 6.0, left: 12.0, right: 0.0 }));
            }
            let dc = match c.status {
                Status::Running => ADD,
                Status::Gate => ACCENT,
                Status::Paused => MUTED,
                Status::LimitPaused => color!(0xd6b656),
            };
            let mut r = row![
                dot(dc, 8.0),
                text(&c.name).size(BODY).color(TEXT).width(Length::Fill),
                text(format!("{:.4}", c.score)).size(13).color(MUTED).font(MONO),
                text(format!("−{:.3}", c.gap)).size(13).color(MUTED).font(MONO),
            ]
            .spacing(10)
            .align_y(iced::Center);
            if c.gates > 0 {
                r = r.push(container(text(c.gates.to_string()).size(12).color(TEXT)).padding([1, 7]).style(|_| rounded(ACCENT, 9.0)));
            }
            if i == self.selected {
                r = r.push(text("⋯").size(16).color(MUTED));
            }
            let sel = i == self.selected;
            col = col.push(
                button(container(r).height(45).center_y(45).padding([0, 12]))
                    .padding(0)
                    .width(Length::Fill)
                    .on_press(Msg::Select(i))
                    .style(move |_, st| button::Style {
                        background: Some(Background::Color(if sel { SEL } else if st == button::Status::Hovered { color!(0x2a2a2a) } else { Color::TRANSPARENT })),
                        text_color: TEXT,
                        border: border::rounded(12),
                        ..Default::default()
                    }),
            );
        }
        let account = container(
            row![
                text("A").size(15).color(TEXT),
                column![text("5h 42% · 7d 18%").size(13).color(MUTED), text("Kaggle GPU 11.5 / 30 h").size(13).color(MUTED)],
                Space::new().width(Length::Fill),
                container(text("● Running").size(13).color(ADD)).padding([3, 10]).style(|_| rounded(COMPOSER, 10.0)),
            ]
            .spacing(12)
            .align_y(iced::Center),
        )
        .padding([12, 22]);
        container(column![scrollable(col).height(Length::Fill).style(thin_scroll), account])
            .width(380)
            .height(Length::Fill)
            .style(|_| bg(SIDEBAR))
            .into()
    }

    fn item_view<'a>(&'a self, i: usize) -> Element<'a, Msg> {
        let it = &self.items[i];
        let el: Element<'a, Msg> = match it.kind {
            Kind::Assistant => match &self.md[i] {
                Some(c) => markdown::view_with(c.items(), md_settings(), &Viewer),
                None => text(&it.text).size(BODY).into(),
            },
            Kind::User => row![
                Space::new().width(Length::Fill),
                container(text(&it.text).size(BODY).line_height(iced::widget::text::LineHeight::Absolute(LINE.into())).color(TEXT))
                    .max_width(620)
                    .padding([12, 18])
                    .style(|_| rounded(BUBBLE, 12.0))
            ]
            .into(),
            Kind::Tool => text(format!("{} ›", it.text)).size(15).color(MUTED).into(),
            Kind::Result => {
                let r = it.result.as_ref().unwrap();
                let gc = if r.gain >= 0.0 { ADD } else { ACCENT };
                container(column![
                    row![text(format!("exp-{:04} result", r.exp)).size(15).color(TEXT), Space::new().width(Length::Fill), text(r.verdict).size(14).color(if r.verdict == "pass" { ADD } else { ACCENT })],
                    row![
                        kv("holdout", format!("{:.5}", r.holdout), TEXT),
                        kv("gain", format!("{:+.5}", r.gain), gc),
                        kv("95% CI", format!("[{:+.4}, {:+.4}]", r.ci_lo, r.ci_hi), TEXT),
                        kv("P(better)", format!("{:.2}", r.p_better), TEXT),
                    ]
                    .spacing(36)
                ]
                .spacing(10))
                .padding([14, 18])
                .width(Length::Fill)
                .style(|_| container::Style { background: None, border: Border { color: CARD_BORDER, width: 1.0, radius: 12.0.into() }, ..Default::default() })
                .into()
            }
        };
        let padded = container(el).padding(Padding { bottom: 20.0, ..Padding::ZERO }).width(Length::Fill);
        sensor(padded).key(i).on_show(move |s| Msg::Measured(i, s.height)).on_resize(move |s| Msg::Measured(i, s.height)).into()
    }

    fn main(&self) -> Element<'_, Msg> {
        let (a, b) = self.visible();
        let top = self.prefix[a];
        let bottom = self.total() - self.prefix[b];
        // Spacers stay outside the keyed column: mixing them in under their own keys
        // panicked in iced 0.14's keyed diff ("Downcast on stateless state").
        let items = keyed_column((a..b).map(|i| (i, self.item_view(i))));
        let list = column![Space::new().height(top), items, Space::new().height(bottom)].width(COL_W);
        let transcript = scrollable(container(list).center_x(Length::Fill).padding([24, 0]))
            .id("transcript")
            .height(Length::Fill)
            .on_scroll(|v| Msg::Scrolled(v.absolute_offset().y, v.bounds().height))
            .style(thin_scroll);
        let activity = row![
            text("⁘").size(18).color(ACCENT),
            text("smoke kernel on Kaggle").size(15).color(MUTED),
            text("· 2m 14s ›").size(15).color(MUTED),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let composer = container(
            row![
                text("+").size(22).color(MUTED),
                text_input("Message the strategist or add an idea…", &self.composer)
                    .id("composer")
                    .on_input(Msg::Composer)
                    .on_submit(Msg::Send)
                    .size(BODY)
                    .padding(0)
                    .style(|_, _| text_input::Style { background: Background::Color(Color::TRANSPARENT), border: Border::default(), icon: MUTED, placeholder: MUTED, value: TEXT, selection: color!(0x3a5a8c) }),
                text("↵").size(18).color(MUTED),
            ]
            .spacing(14)
            .align_y(iced::Center),
        )
        .padding([18, 18])
        .width(COL_W)
        .style(|_| rounded(COMPOSER, 16.0));
        let pickers = row![
            text("Opus · high").size(13).color(MUTED),
            text("Limits: default").size(13).color(MUTED),
            text("● run").size(13).color(ADD)
        ]
        .spacing(18);
        let bottom_area = column![
            container(activity).width(COL_W),
            composer,
            container(pickers).width(COL_W).padding([0, 12])
        ]
        .spacing(10)
        .align_x(iced::Center);
        container(column![transcript, container(bottom_area).center_x(Length::Fill).padding([10, 0])])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| bg(BG))
            .into()
    }

    fn ledger_pane(&self) -> Element<'_, Msg> {
        let cols: [(&str, f32); 7] = [("exp", 52.0), ("parent", 56.0), ("idea", 150.0), ("CV", 64.0), ("LB", 64.0), ("gain", 70.0), ("status", 70.0)];
        let header = row(cols.iter().map(|(n, w)| text(*n).size(13).color(MUTED).width(*w).into())).spacing(4).padding([6, 12]);
        let first = ((self.ledger_offset / ROW_H) as usize).saturating_sub(5);
        let last = (((self.ledger_offset + self.ledger_viewport) / ROW_H) as usize + 5).min(self.ledger.len());
        let mut rows: Vec<(usize, Element<'_, Msg>)> = Vec::new();
        for (k, r) in self.ledger[first..last].iter().enumerate() {
            let gc = if r.gain >= 0.0 { ADD } else { ACCENT };
            let cell = |s: String, w: f32, c: Color| -> Element<'_, Msg> { text(s).size(13).font(MONO).color(c).width(w).wrapping(iced::widget::text::Wrapping::None).into() };
            rows.push((
                first + k,
                container(
                    row![
                        cell(format!("{}", r.exp), 52.0, TEXT),
                        cell(format!("{}", r.parent), 56.0, MUTED),
                        Element::from(container(text(&r.idea).size(13).color(TEXT).wrapping(iced::widget::text::Wrapping::None)).width(150).clip(true)),
                        cell(format!("{:.4}", r.cv), 64.0, TEXT),
                        cell(r.lb.map(|v| format!("{v:.4}")).unwrap_or("—".into()), 64.0, MUTED),
                        cell(format!("{:+.4}", r.gain), 70.0, gc),
                        cell(r.status.to_string(), 70.0, MUTED),
                    ]
                    .spacing(4),
                )
                .height(ROW_H)
                .center_y(ROW_H)
                .padding([0, 12])
                .into(),
            ));
        }
        let table = scrollable(column![
            Space::new().height(first as f32 * ROW_H),
            keyed_column(rows),
            Space::new().height((self.ledger.len() - last) as f32 * ROW_H)
        ])
            .on_scroll(|v| Msg::LedgerScrolled(v.absolute_offset().y, v.bounds().height))
            .height(Length::Fill)
            .style(thin_scroll);
        let head = row![text("‹").color(MUTED), text("Ledger").size(15).color(TEXT), Space::new().width(Length::Fill), text("■  ⤢  ✕").size(14).color(MUTED)].spacing(10).padding([12, 14]);
        container(column![head, header, table])
            .width(500)
            .height(Length::Fill)
            .style(|_| container::Style { background: Some(BG.into()), border: Border { color: HAIR, width: 1.0, radius: 0.0.into() }, ..Default::default() })
            .into()
    }
}

fn kv<'a>(k: &'a str, v: String, c: Color) -> Element<'a, Msg> {
    column![text(k).size(12).color(MUTED), text(v).size(15).font(MONO).color(c)].spacing(2).into()
}

fn dot<'a>(c: Color, d: f32) -> Element<'a, Msg> {
    container(Space::new().width(d).height(d)).style(move |_| rounded(c, d / 2.0)).into()
}

fn bg(c: Color) -> container::Style {
    container::Style { background: Some(c.into()), text_color: Some(TEXT), ..Default::default() }
}

fn rounded(c: Color, r: f32) -> container::Style {
    container::Style { background: Some(c.into()), border: border::rounded(r), ..Default::default() }
}

fn thin_scroll(_t: &Theme, _s: scrollable::Status) -> scrollable::Style {
    let rail = scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: scrollable::Scroller { background: Background::Color(color!(0x3a3a3a)), border: border::rounded(4) },
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: rail,
        horizontal_rail: rail,
        gap: None,
        auto_scroll: scrollable::AutoScroll { background: Background::Color(COMPOSER), border: Border::default(), shadow: Default::default(), icon: TEXT },
    }
}

fn md_settings() -> markdown::Settings {
    let style = markdown::Style {
        // Font::DEFAULT (= the app default font): an explicit family here is copied into
        // every span and overrides the code-block font, so code blocks render proportional
        font: Font::DEFAULT,
        inline_code_highlight: iced::advanced::text::Highlight { background: color!(0x2a2a2a).into(), border: border::rounded(4) },
        inline_code_padding: Padding::from([0, 3]),
        inline_code_color: color!(0xe6c07b),
        inline_code_font: MONO,
        code_block_font: MONO,
        link_color: LINK,
    };
    let mut s = markdown::Settings::with_text_size(BODY, style);
    s.h2_size = 22.0.into();
    s.code_size = 14.0.into();
    s.spacing = 14.0.into();
    s
}

struct Viewer;
impl<'a> markdown::Viewer<'a, Msg> for Viewer {
    fn on_link_click(url: markdown::Uri) -> Msg {
        Msg::Link(url)
    }
    fn paragraph(&self, settings: markdown::Settings, t: &markdown::Text) -> Element<'a, Msg> {
        rich_text(t.spans(settings.style))
            .size(settings.text_size)
            .line_height(iced::widget::text::LineHeight::Absolute(LINE.into()))
            .on_link_click(Msg::Link)
            .into()
    }
    // The stock code_block draws spans whose font overrides the monospace font
    // (iced 0.14 quirk), so draw the raw code as one monospace text.
    fn code_block(&self, settings: markdown::Settings, _lang: Option<&'a str>, code: &'a str, _lines: &'a [markdown::Text]) -> Element<'a, Msg> {
        container(text(code.trim_end()).font(MONO).size(settings.code_size).line_height(iced::widget::text::LineHeight::Absolute(21.0.into())).color(TEXT))
            .width(Length::Fill)
            .padding([12, 16])
            .style(|_| rounded(color!(0x222222), 12.0))
            .into()
    }
}
