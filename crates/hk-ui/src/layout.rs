//! Shaping and item layout: blocks -> positioned cosmic-text buffers.
//!
//! This runs on the shaping worker thread as well as on the UI thread. It only touches
//! iced's global font system (taking its write lock once per buffer) and produces an immutable
//! [`ShapedItem`] that the widget draws with `fill_raw`, hit-tests and highlights.

use crate::doc::{parse_item, Block, BlockKind, Inline, ItemContent, Marker, ParseOptions, Syn, Tone};
use crate::style::Style;
use iced::advanced::graphics::text::{cosmic_text as ct, font_system, to_attributes};
use iced::{font, Color, Font, Point, Rectangle, Size};
use std::sync::Arc;

/// A shaped block: one buffer at an item-relative origin.
#[derive(Debug)]
pub struct ShapedBlock {
    pub buffer: Option<Arc<ct::Buffer>>,
    pub origin: Point,
    pub size: Size,
    /// Byte offset of each buffer line (lines are split at '\n').
    pub line_starts: Vec<u32>,
    pub color: Color,
}

/// A painted decoration (drawn behind text unless it is text itself).
#[derive(Debug, Clone)]
pub enum Deco {
    Rect { bounds: Rectangle, color: Color, radius: f32, border: Option<(f32, Color)> },
    Text { buffer: Arc<ct::Buffer>, origin: Point, color: Color },
}

/// A laid-out run of consecutive blocks of one item. A normal item is one segment; a
/// streaming item is its frozen segments plus one tail segment, so a tick re-lays out only
/// the tail and shares the frozen ones (`Arc`).
#[derive(Debug)]
pub struct Segment {
    /// Index of `blocks[0]` within the item.
    pub first: u32,
    pub blocks: Vec<Block>,
    pub shaped: Vec<ShapedBlock>,
    pub decos: Vec<Deco>,
    /// Item-relative top and bottom.
    pub y0: f32,
    pub y1: f32,
    /// Code blocks (item block index, background rect) for the copy button.
    pub code: Vec<(u32, Rectangle)>,
    /// The click target that expands / collapses a tool line.
    pub toggle: Option<Rectangle>,
}

/// An item laid out at a given width.
#[derive(Debug)]
pub struct ShapedItem {
    pub segs: Vec<Arc<Segment>>,
    /// Height of the laid-out content (without the gap after the item).
    pub height: f32,
}

/// Everything that determines a layout besides the content.
#[derive(Debug, Clone)]
pub struct LayoutParams {
    pub style: Arc<Style>,
    pub width: f32,
    pub parse: ParseOptions,
}

impl LayoutParams {
    pub fn new(style: Arc<Style>, width: f32) -> Self {
        let parse = ParseOptions { id_prefixes: style.id_prefixes.clone() };
        LayoutParams { style, width, parse }
    }
}

fn tone(s: &Style, t: Tone) -> Color {
    match t {
        Tone::Normal => s.text,
        Tone::Muted => s.muted,
        Tone::Good => s.good,
        Tone::Bad => s.bad,
        Tone::Accent => s.accent,
    }
}

fn ct_color(c: Color) -> ct::Color {
    let [r, g, b, a] = c.into_rgba8();
    ct::Color::rgba(r, g, b, a)
}

struct TextSpec<'a> {
    font: Font,
    size: f32,
    line: f32,
    width: Option<f32>,
    color: Color,
    style: &'a Style,
    tnum: bool,
}

fn run_attrs<'a>(spec: &TextSpec<'a>, st: &Inline, idx: usize) -> ct::Attrs<'static> {
    let s = spec.style;
    let mut font = if st.code && st.syn.is_none() { s.mono_font } else { spec.font };
    if st.bold {
        font.weight = font::Weight::Bold;
    }
    if st.italic {
        font.style = font::Style::Italic;
    }
    let mut a = to_attributes(font).metadata(idx);
    let color = if st.link.is_some() {
        Some(s.link)
    } else if let Some(syn) = st.syn {
        Some(match syn {
            Syn::Keyword => s.syntax.keyword,
            Syn::String => s.syntax.string,
            Syn::Comment => s.syntax.comment,
            Syn::Number => s.syntax.number,
            Syn::Function => s.syntax.function,
            Syn::Type => s.syntax.ty,
        })
    } else if st.code {
        Some(s.inline_code)
    } else {
        st.tone.filter(|t| *t != Tone::Normal).map(|t| tone(s, t))
    };
    if let Some(c) = color {
        a = a.color(ct_color(c));
    }
    if st.code && st.syn.is_none() {
        a = a.metrics(ct::Metrics::new(spec.size * 0.88, spec.line));
    }
    if spec.tnum {
        let mut f = ct::FontFeatures::new();
        f.enable(ct::FeatureTag::new(b"tnum"));
        a = a.font_features(f);
    }
    a
}

/// Shape a block's text into a buffer.
fn shape(block: &Block, spec: &TextSpec<'_>) -> ct::Buffer {
    let mut guard = font_system().write().expect("font system");
    let fs = guard.raw();
    let mut buf = ct::Buffer::new(fs, ct::Metrics::new(spec.size, spec.line));
    buf.set_size(fs, spec.width, None);
    buf.set_wrap(fs, ct::Wrap::WordOrGlyph);
    let mut default = to_attributes(spec.font).color(ct_color(spec.color));
    if spec.tnum {
        let mut f = ct::FontFeatures::new();
        f.enable(ct::FeatureTag::new(b"tnum"));
        default = default.font_features(f);
    }
    if block.runs.is_empty() {
        buf.set_text(fs, &block.text, &default, ct::Shaping::Advanced, None);
    } else {
        let spans = block
            .runs
            .iter()
            .enumerate()
            .map(|(i, r)| (&block.text[r.start as usize..r.end as usize], run_attrs(spec, &r.style, i)));
        buf.set_rich_text(fs, spans, &default, ct::Shaping::Advanced, None);
    }
    buf
}

/// Shape a short label (markers, chevrons, button labels).
pub fn shape_label(text: &str, font: Font, size: f32, line: f32) -> Arc<ct::Buffer> {
    let mut guard = font_system().write().expect("font system");
    let fs = guard.raw();
    let mut buf = ct::Buffer::new(fs, ct::Metrics::new(size, line));
    buf.set_size(fs, None, None);
    buf.set_text(fs, text, &to_attributes(font), ct::Shaping::Advanced, None);
    Arc::new(buf)
}

/// Width and height of a shaped buffer's laid-out text.
pub fn measure(buf: &ct::Buffer) -> Size {
    let (w, h) = buf.layout_runs().fold((0.0f32, 0.0f32), |(w, h), r| (w.max(r.line_w), h + r.line_height));
    Size::new(w, h)
}

fn line_starts(text: &str) -> Vec<u32> {
    let mut v = vec![0];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            v.push(i as u32 + 1);
        }
    }
    v
}

struct Builder<'a> {
    p: &'a LayoutParams,
    shaped: Vec<ShapedBlock>,
    decos: Vec<Deco>,
    code: Vec<(u32, Rectangle)>,
}

impl<'a> Builder<'a> {
    fn put(&mut self, block: &Block, spec: TextSpec<'_>, origin: Point) -> Size {
        let buf = shape(block, &spec);
        let size = measure(&buf);
        let size = Size::new(spec.width.unwrap_or(size.width).max(size.width), size.height.max(spec.line));
        self.inline_code_decos(block, &buf, origin);
        self.shaped.push(ShapedBlock {
            buffer: Some(Arc::new(buf)),
            origin,
            size,
            line_starts: line_starts(&block.text),
            color: spec.color,
        });
        size
    }

    fn empty(&mut self, origin: Point, size: Size) {
        self.shaped.push(ShapedBlock { buffer: None, origin, size, line_starts: vec![0], color: Color::TRANSPARENT });
    }

    /// Rounded backgrounds behind inline code runs.
    fn inline_code_decos(&mut self, block: &Block, buf: &ct::Buffer, origin: Point) {
        if !block.runs.iter().any(|r| r.style.code && r.style.syn.is_none()) {
            return;
        }
        let s = &self.p.style;
        for run in buf.layout_runs() {
            let mut cur: Option<(usize, f32, f32)> = None;
            let flush = |c: Option<(usize, f32, f32)>, decos: &mut Vec<Deco>| {
                if let Some((_, x0, x1)) = c {
                    decos.push(Deco::Rect {
                        bounds: Rectangle::new(
                            Point::new(origin.x + x0 - s.px(3.0), origin.y + run.line_top + s.px(3.0)),
                            Size::new(x1 - x0 + s.px(6.0), run.line_height - s.px(6.0)),
                        ),
                        color: s.inline_code_bg,
                        radius: s.px(4.0),
                        border: None,
                    });
                }
            };
            for g in run.glyphs {
                let is_code = block.runs.get(g.metadata).is_some_and(|r| r.style.code && r.style.syn.is_none());
                match (&mut cur, is_code) {
                    (Some((m, _, x1)), true) if *m == g.metadata => *x1 = g.x + g.w,
                    (_, true) => {
                        flush(cur.take(), &mut self.decos);
                        cur = Some((g.metadata, g.x, g.x + g.w));
                    }
                    (_, false) => flush(cur.take(), &mut self.decos),
                }
            }
            flush(cur, &mut self.decos);
        }
    }
}

/// Parse and lay out an item.
pub fn layout_item(content: &ItemContent, expanded: bool, p: &LayoutParams) -> ShapedItem {
    let blocks = parse_item(content, expanded, &p.parse);
    let seg = layout_blocks(blocks, p, 0.0, 0);
    ShapedItem { height: seg.y1, segs: vec![Arc::new(seg)] }
}

/// Lay out parsed blocks starting at item-relative `y0`, numbering them from `first`
/// (used to append streamed blocks below frozen ones).
pub fn layout_blocks(blocks: Vec<Block>, p: &LayoutParams, y0: f32, first: u32) -> Segment {
    let s = &*p.style;
    let w = p.width.max(s.px(40.0));
    let mut b = Builder { p, shaped: Vec::with_capacity(blocks.len()), decos: Vec::new(), code: Vec::new() };
    let mut toggle = None;
    let body = |font: Font, size: f32, line: f32, width: f32, color: Color| TextSpec {
        font,
        size: s.px(size),
        line: s.px(line),
        width: Some(width),
        color,
        style: s,
        tnum: false,
    };
    let first_kind = blocks.first().map(|b| b.kind.clone());
    let mut y = y0;
    match first_kind {
        Some(BlockKind::UserText) => {
            let pad = (s.px(18.0), s.px(12.0));
            let maxw = (s.px(s.user_max_width) - 2.0 * pad.0).min(w - 2.0 * pad.0).max(s.px(40.0));
            let spec = TextSpec { width: Some(maxw), ..body(s.body_font, s.body_size, s.body_line, maxw, s.text) };
            let buf = shape(&blocks[0], &spec);
            let m = measure(&buf);
            let tw = m.width.ceil();
            let bw = tw + 2.0 * pad.0;
            let x0 = w - bw;
            let th = m.height.max(spec.line);
            b.decos.push(Deco::Rect {
                bounds: Rectangle::new(Point::new(x0, y), Size::new(bw, th + 2.0 * pad.1)),
                color: s.bubble,
                radius: s.px(s.radius),
                border: None,
            });
            b.shaped.push(ShapedBlock {
                buffer: Some(Arc::new(buf)),
                origin: Point::new(x0 + pad.0, y + pad.1),
                size: Size::new(tw, th),
                line_starts: line_starts(&blocks[0].text),
                color: s.text,
            });
            y += th + 2.0 * pad.1;
        }
        Some(BlockKind::ToolSummary { expanded }) => {
            let spec = body(s.body_font, 15.0, 24.0, w - s.px(30.0), s.muted);
            let sz = b.put(&blocks[0], TextSpec { width: Some(w - s.px(30.0)), ..spec }, Point::new(0.0, y));
            let tw = measure(b.shaped[0].buffer.as_ref().unwrap()).width;
            let chev = shape_label(if expanded { "⌄" } else { "›" }, s.body_font, s.px(15.0), s.px(24.0));
            b.decos.push(Deco::Text { buffer: chev, origin: Point::new(tw + s.px(6.0), y), color: s.muted });
            toggle = Some(Rectangle::new(Point::new(0.0, y), Size::new(tw + s.px(24.0), sz.height)));
            y += sz.height;
            // Tool detail boxes, with a caption over each (calls) and a "Show more" link under.
            for d in blocks.iter().skip(1) {
                match d.kind {
                    BlockKind::ToolLabel => {
                        y += s.px(8.0);
                        let sz = b.put(d, body(s.body_font, 12.0, 18.0, w, s.muted), Point::new(0.0, y));
                        y += sz.height;
                    }
                    BlockKind::ToolMore => {
                        y += s.px(4.0);
                        let sz = b.put(d, body(s.body_font, 13.0, 20.0, w, s.muted), Point::new(0.0, y));
                        y += sz.height;
                    }
                    _ => {
                        y += s.px(if matches!(blocks.get(1).map(|x| &x.kind), Some(BlockKind::ToolLabel)) { 2.0 } else { 6.0 });
                        let pad = (s.px(14.0), s.px(10.0));
                        let spec = body(s.mono_font, 13.0, 19.0, w - 2.0 * pad.0, s.muted);
                        let top = y;
                        let sz = b.put(d, spec, Point::new(pad.0, y + pad.1));
                        let h = sz.height + 2.0 * pad.1;
                        b.decos.insert(0, Deco::Rect {
                            bounds: Rectangle::new(Point::new(0.0, top), Size::new(w, h)),
                            color: s.code_bg,
                            radius: s.px(8.0),
                            border: None,
                        });
                        y += h;
                    }
                }
            }
        }
        Some(BlockKind::CardTitle { expandable, expanded }) => {
            // One muted line with a chevron; expanded, an indented label/value grid, no box.
            let lw = w - s.px(30.0);
            let sz = b.put(&blocks[0], body(s.body_font, 14.0, 22.0, lw, s.muted), Point::new(0.0, y));
            if expandable {
                let tw = measure(b.shaped[0].buffer.as_ref().unwrap()).width;
                let chev = shape_label(if expanded { "⌄" } else { "›" }, s.body_font, s.px(14.0), s.px(22.0));
                b.decos.push(Deco::Text { buffer: chev, origin: Point::new(tw + s.px(6.0), y), color: s.muted });
                toggle = Some(Rectangle::new(Point::new(0.0, y), Size::new(tw + s.px(24.0), sz.height)));
            }
            y += sz.height;
            if blocks.len() > 1 {
                y += s.px(6.0);
                let indent = s.px(16.0);
                let lcol = blocks[1..]
                    .iter()
                    .step_by(2)
                    .map(|l| measure(&shape(l, &TextSpec { width: None, ..body(s.body_font, 13.0, 20.0, 0.0, s.muted) })).width)
                    .fold(0.0f32, f32::max);
                let vx = indent + lcol + s.px(16.0);
                let mut i = 1;
                while i < blocks.len() {
                    let lh = b.put(&blocks[i], body(s.body_font, 13.0, 20.0, lcol + 1.0, s.muted), Point::new(indent, y)).height;
                    let mut vh = 0.0;
                    if let Some(v) = blocks.get(i + 1) {
                        let c = match v.kind {
                            BlockKind::CardValue(t) if t != Tone::Normal => tone(s, t),
                            _ => s.text,
                        };
                        let vspec = TextSpec { tnum: true, ..body(s.num_font, 13.0, 20.0, (w - vx).max(s.px(40.0)), c) };
                        vh = b.put(v, vspec, Point::new(vx, y)).height;
                    }
                    y += lh.max(vh) + s.px(2.0);
                    i += 2;
                }
            }
        }
        Some(BlockKind::Divider) => {
            let spec = TextSpec { width: None, ..body(s.body_font, 13.0, 20.0, 0.0, s.muted) };
            let buf = shape(&blocks[0], &spec);
            let m = measure(&buf);
            let lx = ((w - m.width) / 2.0).max(0.0);
            let ly = y + s.px(8.0);
            let mid = ly + m.height / 2.0;
            let gap = s.px(12.0);
            for (x0, x1) in [(0.0, lx - gap), (lx + m.width + gap, w)] {
                if x1 > x0 {
                    b.decos.push(Deco::Rect {
                        bounds: Rectangle::new(Point::new(x0, mid), Size::new(x1 - x0, 1.0)),
                        color: s.hairline,
                        radius: 0.0,
                        border: None,
                    });
                }
            }
            b.shaped.push(ShapedBlock {
                buffer: Some(Arc::new(buf)),
                origin: Point::new(lx, ly),
                size: m,
                line_starts: vec![0],
                color: s.muted,
            });
            y = ly + m.height + s.px(8.0);
        }
        Some(_) => {
            // markdown
            let mut prev: Option<&BlockKind> = None;
            for (bi, blk) in blocks.iter().enumerate() {
                if let Some(pk) = prev {
                    let tight = matches!((pk, &blk.kind), (BlockKind::ListItem { .. }, BlockKind::ListItem { .. }));
                    y += if tight { s.px(4.0) } else { s.px(s.block_gap) };
                    if matches!(blk.kind, BlockKind::Heading(_)) {
                        y += s.px(6.0);
                    }
                }
                match &blk.kind {
                    BlockKind::Heading(n) => {
                        let size = s.h_sizes[(*n as usize).clamp(1, 3) - 1];
                        let font = Font { weight: font::Weight::Bold, ..s.body_font };
                        let sz = b.put(blk, body(font, size, (size * 1.35).round(), w, s.text), Point::new(0.0, y));
                        y += sz.height;
                    }
                    BlockKind::ListItem { depth, marker } => {
                        let ind = s.px(26.0) * (*depth as f32 + 1.0);
                        let spec = body(s.body_font, s.body_size, s.body_line, w - ind, s.text);
                        let line = spec.line;
                        let sz = b.put(blk, spec, Point::new(ind, y));
                        match marker {
                            Some(Marker::Bullet) => {
                                let r = s.px(2.5);
                                b.decos.push(Deco::Rect {
                                    bounds: Rectangle::new(Point::new(ind - s.px(14.0) - r, y + line / 2.0 - r), Size::new(2.0 * r, 2.0 * r)),
                                    color: s.text,
                                    radius: r,
                                    border: None,
                                });
                            }
                            Some(m) => {
                                let label = match m {
                                    Marker::Number(n) => format!("{n}."),
                                    Marker::Task(true) => "☑".to_string(),
                                    _ => "☐".to_string(),
                                };
                                let buf = shape_label(&label, s.body_font, s.px(s.body_size), line);
                                let lw = measure(&buf).width;
                                b.decos.push(Deco::Text { buffer: buf, origin: Point::new(ind - s.px(8.0) - lw, y), color: s.muted });
                            }
                            None => {}
                        }
                        y += sz.height;
                    }
                    BlockKind::Quote => {
                        let ind = s.px(16.0);
                        let sz = b.put(blk, body(s.body_font, s.body_size, s.body_line, w - ind, s.muted), Point::new(ind, y));
                        b.decos.push(Deco::Rect {
                            bounds: Rectangle::new(Point::new(0.0, y), Size::new(s.px(3.0), sz.height)),
                            color: s.hairline,
                            radius: 1.5,
                            border: None,
                        });
                        y += sz.height;
                    }
                    BlockKind::Code { .. } => {
                        let pad = (s.px(16.0), s.px(12.0));
                        let spec = body(s.mono_font, s.code_size, s.code_line, w - 2.0 * pad.0, s.syntax.plain);
                        let top = y;
                        let sz = b.put(blk, spec, Point::new(pad.0, y + pad.1));
                        let bg = Rectangle::new(Point::new(0.0, top), Size::new(w, sz.height + 2.0 * pad.1));
                        b.decos.push(Deco::Rect { bounds: bg, color: s.code_bg, radius: s.px(s.radius), border: None });
                        b.code.push((first + bi as u32, bg));
                        y += bg.height;
                    }
                    BlockKind::Rule => {
                        b.decos.push(Deco::Rect {
                            bounds: Rectangle::new(Point::new(0.0, y + s.px(8.0)), Size::new(w, 1.0)),
                            color: s.hairline,
                            radius: 0.0,
                            border: None,
                        });
                        b.empty(Point::new(0.0, y), Size::new(w, s.px(17.0)));
                        y += s.px(17.0);
                    }
                    _ => {
                        let sz = b.put(blk, body(s.body_font, s.body_size, s.body_line, w, s.text), Point::new(0.0, y));
                        y += sz.height;
                    }
                }
                prev = Some(&blk.kind);
            }
        }
        None => {}
    }
    Segment { first, blocks, shaped: b.shaped, decos: b.decos, y0, y1: y, code: b.code, toggle }
}

/// A cheap height estimate for an item that has not been shaped yet.
pub fn estimate(content: &ItemContent, expanded: bool, s: &Style, width: f32) -> f32 {
    let cw = s.px(s.body_size) * 0.53; // average glyph advance of Noto Sans
    let per_line = (width / cw).max(10.0);
    let lines = |t: &str, pl: f32| -> f32 { t.lines().map(|l| (l.len() as f32 / pl).ceil().max(1.0)).sum::<f32>() };
    let body = match content {
        ItemContent::Markdown(src) => {
            let mut h = 0.0;
            let mut in_code = false;
            let mut blocks = 0.0;
            let mut prev_blank = true;
            for l in src.lines() {
                if l.trim_start().starts_with("```") {
                    in_code = !in_code;
                    if in_code {
                        h += s.px(24.0);
                        blocks += 1.0;
                    }
                } else if in_code {
                    h += s.px(s.code_line);
                } else if l.trim().is_empty() {
                    prev_blank = true;
                    continue;
                } else {
                    if prev_blank || l.starts_with("- ") {
                        blocks += 1.0;
                    }
                    let size = if l.starts_with('#') { 1.4 } else { 1.0 };
                    h += s.px(s.body_line) * size * (l.len() as f32 / (per_line / size)).ceil().max(1.0);
                }
                prev_blank = false;
            }
            h + (blocks - 1.0f32).max(0.0) * s.px(s.block_gap)
        }
        ItemContent::User(t) => s.px(s.body_line) * lines(t, s.px(s.user_max_width - 36.0) / cw) + s.px(24.0),
        ItemContent::Tool { detail, .. } => {
            s.px(24.0) + if expanded { s.px(19.0) * lines(detail, per_line) + s.px(26.0) } else { 0.0 }
        }
        ItemContent::Call(c) => {
            s.px(24.0)
                + if expanded {
                    c.sections.iter().map(|x| s.px(26.0 + 2.0) + s.px(19.0) * lines(&x.text, per_line) + s.px(20.0) + if x.more.is_some() { s.px(24.0) } else { 0.0 }).sum::<f32>()
                } else {
                    0.0
                }
        }
        ItemContent::Card(c) => s.px(22.0) + if expanded { s.px(6.0 + 22.0) * c.fields.len() as f32 } else { 0.0 },
        ItemContent::Divider(_) => s.px(36.0),
    };
    body + s.px(s.item_gap)
}

impl ShapedItem {
    pub fn block_count(&self) -> usize {
        self.segs.last().map_or(0, |s| s.first as usize + s.blocks.len())
    }

    fn seg_of(&self, bi: usize) -> Option<(&Segment, usize)> {
        let k = self.segs.partition_point(|s| s.first as usize <= bi).checked_sub(1)?;
        let s = &self.segs[k];
        let local = bi - s.first as usize;
        (local < s.blocks.len()).then_some((&**s, local))
    }

    pub fn block(&self, bi: usize) -> Option<&Block> {
        self.seg_of(bi).map(|(s, l)| &s.blocks[l])
    }

    pub fn shaped_block(&self, bi: usize) -> Option<&ShapedBlock> {
        self.seg_of(bi).map(|(s, l)| &s.shaped[l])
    }

    /// Hit-test an item-relative point: the nearest (block, byte offset).
    pub fn hit(&self, p: Point) -> Option<(u32, u32)> {
        let k = self.segs.iter().position(|s| p.y < s.y1).unwrap_or(self.segs.len().checked_sub(1)?);
        let s = &self.segs[k];
        s.hit(p).map(|(b, o)| (b + s.first, o))
    }

    /// (block, run index) of the glyph under an item-relative point.
    pub fn run_at(&self, p: Point) -> Option<(u32, usize)> {
        let s = self.segs.iter().find(|s| p.y >= s.y0 && p.y < s.y1)?;
        s.run_at(p).map(|(b, r)| (b + s.first, r))
    }

    pub fn range_rects(&self, bi: usize, range: std::ops::Range<usize>, eol: bool, out: &mut Vec<Rectangle>) {
        if let Some((s, l)) = self.seg_of(bi) {
            s.range_rects(l, range, eol, out);
        }
    }

    pub fn caret(&self, bi: usize, offset: usize) -> Option<(Point, f32)> {
        let (s, l) = self.seg_of(bi)?;
        s.caret(l, offset)
    }

    pub fn toggle(&self) -> Option<Rectangle> {
        self.segs.first().and_then(|s| s.toggle)
    }

    pub fn code_blocks(&self) -> impl Iterator<Item = &(u32, Rectangle)> {
        self.segs.iter().flat_map(|s| s.code.iter())
    }
}

impl Segment {
    /// Hit-test an item-relative point: the nearest (local block, byte offset).
    pub fn hit(&self, p: Point) -> Option<(u32, u32)> {
        if self.shaped.is_empty() {
            return None;
        }
        // blocks whose vertical span contains y; pick the horizontally nearest
        let mut best: Option<(usize, f32)> = None;
        for (i, sb) in self.shaped.iter().enumerate() {
            if p.y >= sb.origin.y && p.y < sb.origin.y + sb.size.height {
                let dx = if p.x < sb.origin.x {
                    sb.origin.x - p.x
                } else if p.x > sb.origin.x + sb.size.width {
                    p.x - sb.origin.x - sb.size.width
                } else {
                    0.0
                };
                if best.is_none_or(|(_, d)| dx < d) {
                    best = Some((i, dx));
                }
            }
        }
        let i = match best {
            Some((i, _)) => i,
            None => {
                // above a block -> its start; below everything -> end of the last block
                match self.shaped.iter().position(|sb| sb.origin.y > p.y) {
                    Some(i) => return Some((i as u32, 0)),
                    None => {
                        let last = self.blocks.len() - 1;
                        return Some((last as u32, self.blocks[last].text.len() as u32));
                    }
                }
            }
        };
        let sb = &self.shaped[i];
        let Some(buf) = &sb.buffer else { return Some((i as u32, 0)) };
        let lx = (p.x - sb.origin.x).max(0.0);
        let ly = (p.y - sb.origin.y).max(0.0);
        let len = self.blocks[i].text.len() as u32;
        let off = match buf.hit(lx, ly) {
            Some(c) => sb.line_starts.get(c.line).copied().unwrap_or(0) + c.index as u32,
            None => len,
        };
        Some((i as u32, off.min(len)))
    }

    /// The glyph's run metadata (index into the block's runs) under an item-relative point.
    fn run_at(&self, p: Point) -> Option<(u32, usize)> {
        for (i, sb) in self.shaped.iter().enumerate() {
            let Some(buf) = &sb.buffer else { continue };
            let r = Rectangle::new(sb.origin, sb.size);
            if !r.contains(p) {
                continue;
            }
            let lx = p.x - sb.origin.x;
            let ly = p.y - sb.origin.y;
            for run in buf.layout_runs() {
                if ly >= run.line_top && ly < run.line_top + run.line_height {
                    for g in run.glyphs {
                        if lx >= g.x && lx < g.x + g.w {
                            return Some((i as u32, g.metadata));
                        }
                    }
                }
            }
        }
        None
    }

    /// Rectangles (item-relative) covering `range` of block `bi`. `eol` extends the last line
    /// with a small newline marker (selection continues past the block).
    fn range_rects(&self, bi: usize, range: std::ops::Range<usize>, eol: bool, out: &mut Vec<Rectangle>) {
        let Some(sb) = self.shaped.get(bi) else { return };
        let Some(buf) = &sb.buffer else {
            if eol {
                out.push(Rectangle::new(sb.origin, Size::new(sb.size.width.min(8.0), sb.size.height)));
            }
            return;
        };
        let mut last_rect: Option<Rectangle> = None;
        for run in buf.layout_runs() {
            let ls = sb.line_starts.get(run.line_i).copied().unwrap_or(0) as usize;
            let le = ls + run.text.len();
            let a = range.start.max(ls);
            let e = range.end.min(le);
            let line_selected_past_end = range.end > le;
            if a > e || (a == e && !line_selected_past_end) {
                continue;
            }
            // only runs (visual lines) whose glyphs intersect [a, e)
            let (ga, ge) = run.glyphs.first().zip(run.glyphs.last()).map_or((0, 0), |(f, l)| (f.start, l.end));
            let la = a - ls;
            let lend = e - ls;
            if !run.glyphs.is_empty() && (lend < ga || la > ge) {
                continue;
            }
            let c0 = ct::Cursor::new(run.line_i, la);
            let c1 = ct::Cursor::new(run.line_i, lend);
            let (x, w) = run.highlight(c0, c1).unwrap_or((0.0, 0.0));
            let extra = if line_selected_past_end && lend >= ge { 6.0 } else { 0.0 };
            let r = Rectangle::new(
                Point::new(sb.origin.x + x, sb.origin.y + run.line_top),
                Size::new(w + extra, run.line_height),
            );
            if r.width > 0.0 {
                out.push(r);
                last_rect = Some(r);
            }
        }
        if eol && last_rect.is_none() && range.start >= self.blocks[bi].text.len() {
            out.push(Rectangle::new(sb.origin, Size::new(6.0, sb.size.height.min(30.0))));
        }
    }

    /// Item-relative caret position (top) and line height for a block offset.
    fn caret(&self, bi: usize, offset: usize) -> Option<(Point, f32)> {
        let sb = self.shaped.get(bi)?;
        let Some(buf) = &sb.buffer else { return Some((sb.origin, sb.size.height)) };
        let mut fallback = None;
        for run in buf.layout_runs() {
            let ls = sb.line_starts.get(run.line_i).copied().unwrap_or(0) as usize;
            if offset < ls || offset > ls + run.text.len() {
                continue;
            }
            let lo = offset - ls;
            for g in run.glyphs {
                if g.start <= lo && lo < g.end {
                    return Some((Point::new(sb.origin.x + g.x, sb.origin.y + run.line_top), run.line_height));
                }
            }
            // at the end of this visual line
            let end_x = run.glyphs.last().map_or(0.0, |g| g.x + g.w);
            fallback = Some((Point::new(sb.origin.x + end_x, sb.origin.y + run.line_top), run.line_height));
        }
        fallback.or(Some((sb.origin, sb.size.height)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Card;
    use crate::doc::Field;

    fn params(w: f32) -> LayoutParams {
        LayoutParams::new(Arc::new(Style::dark()), w)
    }

    #[test]
    fn markdown_layout_and_hit() {
        let it = layout_item(
            &ItemContent::Markdown("## Head\n\nA paragraph with `code` and more words.\n\n```py\nx = 1\ny = 2\n```".into()),
            false,
            &params(600.0),
        );
        let seg = &it.segs[0];
        assert_eq!(it.block_count(), 3);
        assert_eq!(seg.shaped.len(), 3);
        assert!(it.height > 100.0);
        assert_eq!(it.code_blocks().count(), 1);
        // blocks are stacked
        assert!(seg.shaped[1].origin.y > seg.shaped[0].origin.y + seg.shaped[0].size.height - 0.1);
        // hit at the start of the paragraph
        let p = seg.shaped[1].origin;
        assert_eq!(it.hit(Point::new(p.x + 1.0, p.y + 5.0)), Some((1, 0)));
        // far right of the code block's second line -> end of that line
        let c = &seg.shaped[2];
        let (bi, off) = it.hit(Point::new(c.origin.x + 500.0, c.origin.y + c.size.height - 3.0)).unwrap();
        assert_eq!(bi, 2);
        assert_eq!(off as usize, seg.blocks[2].text.len());
        // below everything -> end of last
        assert_eq!(it.hit(Point::new(0.0, it.height + 50.0)), Some((2, seg.blocks[2].text.len() as u32)));
        // selection rects exist for a range and caret round-trips
        let mut rects = Vec::new();
        it.range_rects(1, 2..11, false, &mut rects);
        assert_eq!(rects.len(), 1);
        let (cp, _) = it.caret(1, 2).unwrap();
        let back = it.hit(Point::new(cp.x + 1.0, cp.y + 3.0)).unwrap();
        assert_eq!(back, (1, 2));
        // inline code got a background
        assert!(seg.decos.len() >= 2);
    }

    #[test]
    fn wraps_with_width() {
        let text = "word ".repeat(80);
        let wide = layout_item(&ItemContent::Markdown(text.clone()), false, &params(890.0));
        let narrow = layout_item(&ItemContent::Markdown(text), false, &params(300.0));
        assert!(narrow.height > wide.height * 2.0);
        let mut rects = Vec::new();
        narrow.range_rects(0, 0..399, false, &mut rects);
        assert!(rects.len() >= 4, "one rect per visual line");
    }

    #[test]
    fn user_card_tool_divider() {
        let p = params(890.0);
        let u = layout_item(&ItemContent::User("hi there".into()), false, &p);
        assert!(u.segs[0].shaped[0].origin.x > 600.0, "right aligned");
        let card = ItemContent::Card(Card {
            line: vec![("exp-0001".into(), Tone::Muted), ("New champion".into(), Tone::Good)],
            fields: vec![
                Field { label: "Holdout".into(), value: "0.81234".into(), tone: Tone::Normal },
                Field { label: "Gain".into(), value: "+0.00120".into(), tone: Tone::Good },
            ],
        });
        let c = layout_item(&card, false, &p);
        assert_eq!(c.segs[0].shaped.len(), 1, "collapsed: one line");
        assert!(c.toggle().is_some(), "with fields it expands");
        let open = layout_item(&card, true, &p);
        assert_eq!(open.segs[0].shaped.len(), 5);
        assert!(open.height > c.height);
        assert!(open.segs[0].shaped[2].origin.x > open.segs[0].shaped[1].origin.x, "values sit right of the labels");
        let plain = layout_item(&ItemContent::Card(Card { line: vec![("Run finished".into(), Tone::Muted)], fields: vec![] }), false, &p);
        assert!(plain.toggle().is_none(), "nothing to expand");
        let t = ItemContent::Tool { summary: "Ran 2 commands".into(), detail: "ls -la\npwd".into() };
        let closed = layout_item(&t, false, &p);
        let open = layout_item(&t, true, &p);
        assert!(closed.toggle().is_some());
        assert!(open.height > closed.height);
        let d = layout_item(&ItemContent::Divider("since you last looked".into()), false, &p);
        assert_eq!(d.segs[0].shaped.len(), 1);
        let call = ItemContent::Call(crate::doc::Call {
            name: "Read".into(),
            summary: "a.py".into(),
            note: None,
            sections: vec![crate::doc::Section { label: "Result".into(), text: "1\n2\n3".into(), more: Some(("Show 40 more lines".into(), "k".into())) }],
        });
        let closed = layout_item(&call, false, &p);
        let open = layout_item(&call, true, &p);
        assert!(closed.toggle().is_some());
        assert_eq!(open.segs[0].shaped.len(), 4, "one shaped block per block");
        let est = estimate(&call, true, &p.style, 890.0);
        assert!((est - (open.height + p.style.item_gap)).abs() < open.height * 0.35, "estimate {est} vs {}", open.height);
    }

    #[test]
    fn estimate_is_close() {
        let src = "Some paragraph text that is long enough to wrap a couple of times when the column is narrow, which it is. ".repeat(3);
        let p = params(890.0);
        let real = layout_item(&ItemContent::Markdown(src.clone()), false, &p).height + p.style.item_gap;
        let est = estimate(&ItemContent::Markdown(src), false, &p.style, 890.0);
        assert!((real - est).abs() / real < 0.5, "real {real} est {est}");
    }
}
