//! Transcript content and its toolkit-free block model.
//!
//! Every item is parsed into a flat list of [`Block`]s. A block is one run of selectable text
//! (a paragraph, a heading, one list item, a whole code block, a card field...) with styled
//! [`Run`]s that cover its text exactly. Selection positions, find matches and copy all work in
//! terms of `(block index, byte offset in block.text)`, so they never depend on shaping.

use crate::highlight;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::ops::Range;

/// Semantic colour of a card field or badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Normal,
    Muted,
    Good,
    Bad,
    Accent,
}

/// A field of a result card: a small muted label over a fixed-width value.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub label: String,
    pub value: String,
    pub tone: Tone,
}

/// A result card: one muted line (segments joined by " · ", each with its own tone) that
/// expands to an indented label/value grid when it has `fields`. No box.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub line: Vec<(String, Tone)>,
    pub fields: Vec<Field>,
}

/// One tool call (or a thinking block) as a chat line: the tool's name in bold, a one-line
/// summary, an optional note ("failed", "running 45s") in its tone. Expanded: labelled sections
/// (Input, Result, Error, Thinking) in fixed-width boxes, each optionally cut with a "Show more"
/// link ([`Link::Action`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Call {
    pub name: String,
    pub summary: String,
    pub note: Option<(String, Tone)>,
    pub sections: Vec<Section>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Section {
    pub label: String,
    pub text: String,
    /// (link label, action key): "Show 470 more lines", "more:out:1234:toolu_1".
    pub more: Option<(String, String)>,
}

/// What a transcript item shows.
#[derive(Debug, Clone, PartialEq)]
pub enum ItemContent {
    /// Assistant text: markdown, unboxed.
    Markdown(String),
    /// A user message: plain text in a right-aligned bubble.
    User(String),
    /// One muted line that expands to `detail` (fixed-width) on click.
    Tool { summary: String, detail: String },
    /// A tool call with its input and result (expands on click).
    Call(Call),
    Card(Card),
    /// A labelled hairline, e.g. "since you last looked · 3 runs · 1 gate waiting".
    Divider(String),
}

impl ItemContent {
    /// The role of the item, for filtering.
    pub fn role(&self) -> Role {
        match self {
            ItemContent::Markdown(_) => Role::Assistant,
            ItemContent::User(_) => Role::User,
            ItemContent::Tool { .. } | ItemContent::Call(_) => Role::Tool,
            ItemContent::Card(_) => Role::Card,
            ItemContent::Divider(_) => Role::Divider,
        }
    }
}

/// Item roles, as a bit set for [`crate::Transcript::set_role_filter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Assistant = 1,
    User = 2,
    Tool = 4,
    Card = 8,
    Divider = 16,
}

/// Syntax class of a highlighted code token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syn {
    Keyword,
    String,
    Comment,
    Number,
    Function,
    Type,
}

/// Inline style of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Inline {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    /// Index into [`Block::links`].
    pub link: Option<u16>,
    pub syn: Option<Syn>,
    /// A semantic colour (result-card line segments).
    pub tone: Option<Tone>,
}

/// A styled byte range of [`Block::text`]. The runs of a block are contiguous and cover it.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub start: u32,
    pub end: u32,
    pub style: Inline,
}

/// A link target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Url(String),
    /// An id found in text (`exp-0042`), turned into a link.
    Id(String),
    /// An app action ("Show more" on a tool call): the key the app handles.
    Action(String),
}

/// How a block is laid out and painted.
#[derive(Debug, Clone, PartialEq)]
pub enum BlockKind {
    Paragraph,
    Heading(u8),
    /// `marker`: `None` for a continuation paragraph of a list item.
    ListItem { depth: u8, marker: Option<Marker> },
    Quote,
    Code { lang: String },
    Rule,
    UserText,
    ToolSummary { expanded: bool },
    ToolDetail,
    /// A small caption over a tool section ("Input", "Result").
    ToolLabel,
    /// A link line under a tool section ("Show 470 more lines").
    ToolMore,
    /// The one-line summary of a result card.
    CardTitle { expandable: bool, expanded: bool },
    CardLabel,
    CardValue(Tone),
    Divider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    Bullet,
    Number(u64),
    Task(bool),
}

/// One selectable unit of text.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: BlockKind,
    pub text: String,
    pub runs: Vec<Run>,
    pub links: Vec<Link>,
}

impl Block {
    /// A block with one unstyled run.
    pub fn plain(kind: BlockKind, text: impl Into<String>) -> Self {
        let text = text.into();
        let runs = if text.is_empty() {
            Vec::new()
        } else {
            vec![Run { start: 0, end: text.len() as u32, style: Inline::default() }]
        };
        Block { kind, text, runs, links: Vec::new() }
    }

    fn push(&mut self, s: &str, style: Inline) {
        if s.is_empty() {
            return;
        }
        let start = self.text.len() as u32;
        self.text.push_str(s);
        let end = self.text.len() as u32;
        if let Some(last) = self.runs.last_mut() {
            if last.style == style && last.end == start {
                last.end = end;
                return;
            }
        }
        self.runs.push(Run { start, end, style });
    }

    /// The link under a byte offset, if any.
    pub fn link_at(&self, offset: usize) -> Option<&Link> {
        let o = offset as u32;
        let run = self.runs.iter().find(|r| r.start <= o && o < r.end)?;
        self.links.get(run.style.link? as usize)
    }
}

/// Options that affect parsing.
#[derive(Debug, Clone, PartialEq)]
pub struct ParseOptions {
    pub id_prefixes: Vec<&'static str>,
}

impl Default for ParseOptions {
    fn default() -> Self {
        ParseOptions { id_prefixes: vec!["exp-", "E-"] }
    }
}

/// Parse an item into blocks. `expanded` only matters for tool lines and result cards.
pub fn parse_item(content: &ItemContent, expanded: bool, opts: &ParseOptions) -> Vec<Block> {
    match content {
        ItemContent::Markdown(src) => parse_markdown(src, opts),
        ItemContent::User(t) => vec![Block::plain(BlockKind::UserText, t.as_str())],
        ItemContent::Tool { summary, detail } => {
            let mut v = vec![Block::plain(BlockKind::ToolSummary { expanded }, summary.as_str())];
            if expanded && !detail.is_empty() {
                v.push(Block::plain(BlockKind::ToolDetail, detail.trim_end()));
            }
            v
        }
        ItemContent::Call(c) => {
            let kind = if c.sections.is_empty() { BlockKind::CardTitle { expandable: false, expanded: false } } else { BlockKind::ToolSummary { expanded } };
            let mut line = Block { kind, text: String::new(), runs: Vec::new(), links: Vec::new() };
            line.push(&c.name, Inline { bold: true, ..Default::default() });
            if !c.summary.is_empty() {
                line.push("  ", Inline::default());
                line.push(&c.summary, Inline::default());
            }
            if let Some((n, t)) = &c.note {
                line.push(" · ", Inline::default());
                line.push(n, Inline { tone: Some(*t), ..Default::default() });
            }
            let mut v = vec![line];
            if expanded {
                for sec in &c.sections {
                    v.push(Block::plain(BlockKind::ToolLabel, sec.label.as_str()));
                    v.push(Block::plain(BlockKind::ToolDetail, if sec.text.trim().is_empty() { "(empty)" } else { sec.text.trim_end() }));
                    if let Some((label, key)) = &sec.more {
                        let mut m = Block { kind: BlockKind::ToolMore, text: String::new(), runs: Vec::new(), links: vec![Link::Action(key.clone())] };
                        m.push(label, Inline { link: Some(0), ..Default::default() });
                        v.push(m);
                    }
                }
            }
            v
        }
        ItemContent::Card(c) => {
            let mut line = Block { kind: BlockKind::CardTitle { expandable: !c.fields.is_empty(), expanded }, text: String::new(), runs: Vec::new(), links: Vec::new() };
            for (i, (seg, tone)) in c.line.iter().enumerate() {
                if i > 0 {
                    line.push(" · ", Inline::default());
                }
                line.push(seg, Inline { tone: Some(*tone), ..Default::default() });
            }
            let mut v = vec![line];
            if expanded {
                for f in &c.fields {
                    v.push(Block::plain(BlockKind::CardLabel, f.label.as_str()));
                    v.push(Block::plain(BlockKind::CardValue(f.tone), f.value.as_str()));
                }
            }
            v
        }
        ItemContent::Divider(label) => vec![Block::plain(BlockKind::Divider, label.as_str())],
    }
}

/// Parse markdown into blocks.
pub fn parse_markdown(src: &str, opts: &ParseOptions) -> Vec<Block> {
    let mut out = Vec::new();
    let mut cur: Option<Block> = None;
    let mut style = Inline::default();
    let (mut bold, mut italic, mut strike) = (0u32, 0u32, 0u32);
    let mut link: Option<u16> = None;
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut quote = 0u32;
    let mut in_code: Option<String> = None;
    let mut item_has_text = false;

    fn flush(out: &mut Vec<Block>, cur: &mut Option<Block>) {
        if let Some(mut b) = cur.take() {
            if let BlockKind::Code { lang } = &b.kind {
                // drop the fence's trailing newline, then highlight
                while b.text.ends_with('\n') {
                    b.text.pop();
                }
                b.runs = highlight::runs(lang, &b.text);
            }
            if !b.text.is_empty() || b.kind == BlockKind::Rule {
                out.push(b);
            }
        }
    }

    let parser = Parser::new_ext(src, Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS);
    for ev in parser {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    // a tight list item's text arrives without a paragraph; a loose item's first
                    // paragraph belongs to the item, later ones are continuation blocks
                    let in_item = matches!(cur.as_ref().map(|b| &b.kind), Some(BlockKind::ListItem { .. }));
                    if in_item && !item_has_text {
                        continue;
                    }
                    flush(&mut out, &mut cur);
                    let kind = if !lists.is_empty() {
                        BlockKind::ListItem { depth: (lists.len() - 1) as u8, marker: None }
                    } else if quote > 0 {
                        BlockKind::Quote
                    } else {
                        BlockKind::Paragraph
                    };
                    cur = Some(Block::plain(kind, ""));
                }
                Tag::Heading { level, .. } => {
                    flush(&mut out, &mut cur);
                    let l = match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        _ => 3,
                    };
                    cur = Some(Block::plain(BlockKind::Heading(l), ""));
                }
                Tag::BlockQuote(_) => {
                    flush(&mut out, &mut cur);
                    quote += 1;
                }
                Tag::CodeBlock(kind) => {
                    flush(&mut out, &mut cur);
                    let lang = match kind {
                        CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or("").to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    in_code = Some(lang.clone());
                    cur = Some(Block::plain(BlockKind::Code { lang }, ""));
                }
                Tag::List(start) => {
                    flush(&mut out, &mut cur);
                    lists.push(start);
                }
                Tag::Item => {
                    flush(&mut out, &mut cur);
                    let depth = lists.len().saturating_sub(1) as u8;
                    let marker = match lists.last_mut() {
                        Some(Some(n)) => {
                            let m = Marker::Number(*n);
                            *n += 1;
                            m
                        }
                        _ => Marker::Bullet,
                    };
                    item_has_text = false;
                    cur = Some(Block::plain(BlockKind::ListItem { depth, marker: Some(marker) }, ""));
                }
                Tag::Emphasis => italic += 1,
                Tag::Strong => bold += 1,
                Tag::Strikethrough => strike += 1,
                Tag::Link { dest_url, .. } => {
                    let b = cur.get_or_insert_with(|| Block::plain(BlockKind::Paragraph, ""));
                    b.links.push(Link::Url(dest_url.to_string()));
                    link = Some((b.links.len() - 1) as u16);
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::Heading(_) => {
                    let in_item = matches!(cur.as_ref().map(|b| &b.kind), Some(BlockKind::ListItem { .. }));
                    if !in_item {
                        flush(&mut out, &mut cur);
                    }
                }
                TagEnd::CodeBlock => {
                    in_code = None;
                    flush(&mut out, &mut cur);
                }
                TagEnd::BlockQuote(_) => {
                    flush(&mut out, &mut cur);
                    quote = quote.saturating_sub(1);
                }
                TagEnd::Item => flush(&mut out, &mut cur),
                TagEnd::List(_) => {
                    flush(&mut out, &mut cur);
                    lists.pop();
                }
                TagEnd::Emphasis => italic = italic.saturating_sub(1),
                TagEnd::Strong => bold = bold.saturating_sub(1),
                TagEnd::Strikethrough => strike = strike.saturating_sub(1),
                TagEnd::Link => link = None,
                _ => {}
            },
            Event::Text(t) => {
                if in_code.is_some() {
                    if let Some(b) = cur.as_mut() {
                        b.text.push_str(&t);
                    }
                    continue;
                }
                style.bold = bold > 0;
                style.italic = italic > 0;
                style.strike = strike > 0;
                style.code = false;
                style.link = link;
                let b = cur.get_or_insert_with(|| Block::plain(BlockKind::Paragraph, ""));
                item_has_text = true;
                if link.is_none() {
                    push_with_ids(b, &t, style, &opts.id_prefixes);
                } else {
                    b.push(&t, style);
                }
            }
            Event::Code(t) => {
                let b = cur.get_or_insert_with(|| Block::plain(BlockKind::Paragraph, ""));
                item_has_text = true;
                let s = Inline { code: true, link, bold: bold > 0, italic: italic > 0, ..Default::default() };
                b.push(&t, s);
            }
            Event::SoftBreak => {
                if let Some(b) = cur.as_mut() {
                    let s = Inline { link, bold: bold > 0, italic: italic > 0, ..Default::default() };
                    b.push(" ", s);
                }
            }
            Event::HardBreak => {
                if let Some(b) = cur.as_mut() {
                    b.push("\n", Inline::default());
                }
            }
            Event::Rule => {
                flush(&mut out, &mut cur);
                out.push(Block::plain(BlockKind::Rule, ""));
            }
            Event::Html(t) | Event::InlineHtml(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                let b = cur.get_or_insert_with(|| Block::plain(BlockKind::Paragraph, ""));
                item_has_text = true;
                b.push(t.trim_end_matches('\n'), Inline::default());
            }
            Event::TaskListMarker(done) => {
                if let Some(Block { kind: BlockKind::ListItem { marker, .. }, .. }) = cur.as_mut() {
                    *marker = Some(Marker::Task(done));
                }
            }
            Event::FootnoteReference(_) => {}
        }
    }
    flush(&mut out, &mut cur);
    out
}

/// Push text, turning `prefix` + digits at a word start into [`Link::Id`] runs.
fn push_with_ids(b: &mut Block, t: &str, style: Inline, prefixes: &[&'static str]) {
    let mut rest = t;
    'outer: while !rest.is_empty() {
        let bytes = rest.as_bytes();
        for (i, _) in rest.char_indices() {
            let at_word_start = i == 0 && !b.text.ends_with(|c: char| c.is_alphanumeric())
                || i > 0 && !(bytes[i - 1] as char).is_alphanumeric() && bytes[i - 1] != b'-';
            if !at_word_start {
                continue;
            }
            for p in prefixes {
                if rest[i..].starts_with(p) {
                    let digits = rest[i + p.len()..].bytes().take_while(|c| c.is_ascii_digit()).count();
                    if digits == 0 {
                        continue;
                    }
                    let end = i + p.len() + digits;
                    let tail_ok = rest[end..].chars().next().is_none_or(|c| !c.is_alphanumeric());
                    if !tail_ok {
                        continue;
                    }
                    b.push(&rest[..i], style);
                    b.links.push(Link::Id(rest[i..end].to_string()));
                    let ls = Inline { link: Some((b.links.len() - 1) as u16), ..style };
                    b.push(&rest[i..end], ls);
                    rest = &rest[end..];
                    continue 'outer;
                }
            }
        }
        b.push(rest, style);
        break;
    }
}

/// Plain-text prefix for a block when it is copied from its start (list bullets etc.).
fn plain_prefix(kind: &BlockKind) -> String {
    match kind {
        BlockKind::ListItem { depth, marker } => {
            let ind = "  ".repeat(*depth as usize);
            match marker {
                Some(Marker::Bullet) => format!("{ind}- "),
                Some(Marker::Number(n)) => format!("{ind}{n}. "),
                Some(Marker::Task(d)) => format!("{ind}- [{}] ", if *d { "x" } else { " " }),
                None => format!("{ind}  "),
            }
        }
        _ => String::new(),
    }
}

/// The separator between two consecutive blocks of one item.
pub fn block_separator(a: &BlockKind, b: &BlockKind) -> &'static str {
    match (a, b) {
        (BlockKind::ListItem { .. }, BlockKind::ListItem { .. }) => "\n",
        (BlockKind::CardLabel, BlockKind::CardValue(_)) => ": ",
        (BlockKind::CardValue(_), BlockKind::CardLabel) => "\n",
        (BlockKind::CardTitle { .. }, BlockKind::CardLabel) => "\n",
        (BlockKind::ToolSummary { .. }, BlockKind::ToolDetail) => "\n",
        (BlockKind::ToolSummary { .. } | BlockKind::ToolDetail | BlockKind::ToolMore, BlockKind::ToolLabel) => "\n",
        (BlockKind::ToolLabel, BlockKind::ToolDetail) | (BlockKind::ToolDetail, BlockKind::ToolMore) => "\n",
        _ => "\n\n",
    }
}

/// Plain text of `range` of a block. `from_start` adds list markers.
pub fn block_plain(b: &Block, range: Range<usize>) -> String {
    let r = clamp_range(&b.text, range);
    let mut s = if r.start == 0 { plain_prefix(&b.kind) } else { String::new() };
    s.push_str(&b.text[r]);
    s
}

/// Markdown of `range` of a block. `whole_block` wraps code in fences and adds heading marks.
pub fn block_markdown(b: &Block, range: Range<usize>, whole_block: bool) -> String {
    let r = clamp_range(&b.text, range);
    match &b.kind {
        BlockKind::Code { lang } => {
            if whole_block {
                format!("```{lang}\n{}\n```", &b.text[r])
            } else {
                b.text[r].to_string()
            }
        }
        BlockKind::ToolDetail => {
            if whole_block {
                format!("```\n{}\n```", &b.text[r])
            } else {
                b.text[r].to_string()
            }
        }
        BlockKind::Rule => "---".to_string(),
        kind => {
            let mut s = String::new();
            if r.start == 0 {
                match kind {
                    BlockKind::Heading(n) => {
                        s.push_str(&"#".repeat(*n as usize));
                        s.push(' ');
                    }
                    BlockKind::Quote => s.push_str("> "),
                    BlockKind::ListItem { .. } => s.push_str(&plain_prefix(kind)),
                    _ => {}
                }
            }
            for run in &b.runs {
                let a = (run.start as usize).max(r.start);
                let e = (run.end as usize).min(r.end);
                if a >= e {
                    continue;
                }
                let seg = &b.text[a..e];
                let st = run.style;
                let mut piece = if st.code { format!("`{seg}`") } else { seg.to_string() };
                if st.strike {
                    piece = format!("~~{piece}~~");
                }
                if st.italic && !st.code {
                    piece = format!("*{piece}*");
                }
                if st.bold {
                    piece = format!("**{piece}**");
                }
                if let Some(Link::Url(u)) = st.link.and_then(|l| b.links.get(l as usize)) {
                    piece = format!("[{piece}]({u})");
                }
                s.push_str(&piece);
            }
            s
        }
    }
}

fn clamp_range(text: &str, r: Range<usize>) -> Range<usize> {
    let mut a = r.start.min(text.len());
    let mut e = r.end.min(text.len()).max(a);
    while !text.is_char_boundary(a) {
        a -= 1;
    }
    while !text.is_char_boundary(e) {
        e += 1;
    }
    a..e
}

/// Text of all blocks joined with '\n', plus each block's start offset (for find).
pub fn joined_text(blocks: &[Block]) -> (String, Vec<u32>) {
    let mut s = String::new();
    let mut starts = Vec::with_capacity(blocks.len());
    for (i, b) in blocks.iter().enumerate() {
        if i > 0 {
            s.push('\n');
        }
        starts.push(s.len() as u32);
        s.push_str(&b.text);
    }
    (s, starts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md(s: &str) -> Vec<Block> {
        parse_markdown(s, &ParseOptions::default())
    }

    #[test]
    fn paragraphs_headings_lists_code() {
        let b = md("## Title\n\nSome *em* and **bold** `code`.\n\n- one\n- two\n\n```python\nx = 1\n```\n\nEnd.");
        let kinds: Vec<_> = b.iter().map(|b| b.kind.clone()).collect();
        assert_eq!(kinds[0], BlockKind::Heading(2));
        assert_eq!(kinds[1], BlockKind::Paragraph);
        assert!(matches!(kinds[2], BlockKind::ListItem { depth: 0, marker: Some(Marker::Bullet) }));
        assert!(matches!(kinds[3], BlockKind::ListItem { .. }));
        assert_eq!(kinds[4], BlockKind::Code { lang: "python".into() });
        assert_eq!(b[4].text, "x = 1");
        assert_eq!(b[5].text, "End.");
        assert_eq!(b[1].text, "Some em and bold code.");
        // runs cover the text contiguously
        for blk in &b {
            let mut at = 0;
            for r in &blk.runs {
                assert_eq!(r.start, at);
                at = r.end;
            }
            assert_eq!(at as usize, blk.text.len(), "{blk:?}");
        }
        let code = b[1].runs.iter().find(|r| r.style.code).unwrap();
        assert_eq!(&b[1].text[code.start as usize..code.end as usize], "code");
    }

    #[test]
    fn loose_list_and_numbers() {
        let b = md("3. a\n\n   more\n4. b");
        assert!(matches!(b[0].kind, BlockKind::ListItem { marker: Some(Marker::Number(3)), .. }));
        assert_eq!(b[0].text, "a");
        assert!(matches!(b[1].kind, BlockKind::ListItem { marker: None, .. }));
        assert_eq!(b[1].text, "more");
        assert!(matches!(b[2].kind, BlockKind::ListItem { marker: Some(Marker::Number(4)), .. }));
    }

    #[test]
    fn id_links() {
        let b = md("see exp-0042 and E-142, not xexp-1 or exp-12a");
        let ids: Vec<_> = b[0].links.iter().cloned().collect();
        assert_eq!(ids, vec![Link::Id("exp-0042".into()), Link::Id("E-142".into())]);
        let off = b[0].text.find("exp-0042").unwrap() + 2;
        assert_eq!(b[0].link_at(off), Some(&Link::Id("exp-0042".into())));
        assert_eq!(b[0].link_at(0), None);
    }

    #[test]
    fn url_links_roundtrip_markdown() {
        let b = md("a [site](https://x.y) b");
        assert_eq!(b[0].text, "a site b");
        let m = block_markdown(&b[0], 0..b[0].text.len(), true);
        assert_eq!(m, "a [site](https://x.y) b");
    }

    #[test]
    fn markdown_copy_of_partial_and_whole() {
        let b = md("## Head\n\nx **bold** y\n\n```rs\nfn a() {}\n```");
        assert_eq!(block_markdown(&b[0], 0..4, true), "## Head");
        assert_eq!(block_markdown(&b[1], 2..6, false), "**bold**");
        assert_eq!(block_markdown(&b[2], 0..9, true), "```rs\nfn a() {}\n```");
        assert_eq!(block_markdown(&b[2], 3..4, false), "a");
        assert_eq!(block_plain(&md("- item")[0], 0..4), "- item");
        assert_eq!(block_plain(&md("- item")[0], 1..4), "tem");
    }

    #[test]
    fn items_parse() {
        let c = ItemContent::Card(Card {
            line: vec![("exp-1".into(), Tone::Muted), ("New champion".into(), Tone::Good)],
            fields: vec![Field { label: "Gain".into(), value: "+0.001".into(), tone: Tone::Good }],
        });
        let b = parse_item(&c, false, &ParseOptions::default());
        assert_eq!(b.len(), 1, "collapsed: the one line");
        assert_eq!(b[0].text, "exp-1 · New champion");
        assert_eq!(b[0].runs.last().unwrap().style.tone, Some(Tone::Good));
        assert_eq!(parse_item(&c, true, &ParseOptions::default()).len(), 3);
        let t = ItemContent::Tool { summary: "Ran 2".into(), detail: "ls\n".into() };
        assert_eq!(parse_item(&t, false, &ParseOptions::default()).len(), 1);
        let e = parse_item(&t, true, &ParseOptions::default());
        assert_eq!(e[1].text, "ls");
        // A call: bold name, summary, a failed note; open: caption, box, "Show more" link.
        let call = ItemContent::Call(Call {
            name: "Bash".into(),
            summary: "pytest -x".into(),
            note: Some(("failed".into(), Tone::Bad)),
            sections: vec![Section { label: "Input".into(), text: "pytest -x".into(), more: None }, Section { label: "Error".into(), text: "E  assert 1 == 2\n".into(), more: Some(("Show 12 more lines".into(), "more:out:7:t1".into())) }],
        });
        let b = parse_item(&call, false, &ParseOptions::default());
        assert_eq!((b.len(), b[0].text.as_str()), (1, "Bash  pytest -x · failed"));
        assert!(b[0].runs[0].style.bold && b[0].runs.last().unwrap().style.tone == Some(Tone::Bad));
        let e = parse_item(&call, true, &ParseOptions::default());
        let kinds: Vec<&BlockKind> = e.iter().map(|x| &x.kind).collect();
        assert_eq!(kinds, [&BlockKind::ToolSummary { expanded: true }, &BlockKind::ToolLabel, &BlockKind::ToolDetail, &BlockKind::ToolLabel, &BlockKind::ToolDetail, &BlockKind::ToolMore]);
        assert_eq!(e[5].link_at(0), Some(&Link::Action("more:out:7:t1".into())));
        assert_eq!(call.role(), Role::Tool);
        // Nothing to open (hidden thinking): one line without a chevron.
        let th = ItemContent::Call(Call { name: "Thought".into(), summary: "for 41s".into(), ..Default::default() });
        assert!(matches!(parse_item(&th, true, &ParseOptions::default())[0].kind, BlockKind::CardTitle { expandable: false, .. }));
    }

    #[test]
    fn joined() {
        let b = md("a\n\nbc");
        let (s, st) = joined_text(&b);
        assert_eq!(s, "a\nbc");
        assert_eq!(st, vec![0, 2]);
    }
}
