//! The transcript model: items, heights, viewport, selection, find and streaming state.
//!
//! The app owns a [`Transcript`] and mutates it from `update` (push, stream, find...). The
//! [`crate::TranscriptView`] widget borrows it in `view` and drives scrolling and selection
//! itself through interior mutability, so wheel events and drags redraw without sending a
//! message, rebuilding the view or re-running layout.

use crate::doc::{parse_item, parse_markdown, Block, ItemContent, Role};
use crate::find::{Find, ItemText};
use crate::heights::{Anchor, Geometry, Heights};
use crate::layout::{estimate, layout_blocks, layout_item, shape_label, LayoutParams, Segment, ShapedItem};
use crate::power::{Power, PowerSettings};
use crate::selection::{extract, BlockSource, CopyFormat, Pos, Selection};
use crate::stream::freeze_point;
use crate::style::Style;
use crate::worker::{self, index_text, ItemId, Job, Shared};
use iced::advanced::graphics::text::cosmic_text as ct;
use iced::Point;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) struct Stream {
    src: String,
    dirty: bool,
    gen: u32,
    frozen_end: usize,
    frozen: Vec<Arc<Segment>>,
    frozen_blocks: u32,
    frozen_y: f32,
    tail_src: String,
    tail: Option<Arc<Segment>>,
    pub shaped: Option<Arc<ShapedItem>>,
}

pub(crate) struct Item {
    pub id: ItemId,
    pub rev: u32,
    pub content: Arc<ItemContent>,
    pub expanded: bool,
    pub hidden: bool,
    pub stream: Option<Box<Stream>>,
}

pub(crate) struct Visible {
    pub idx: usize,
    /// Content y of the item top.
    pub top: f64,
    pub item: Arc<ShapedItem>,
}

pub(crate) struct Anim {
    from: f64,
    to: f64,
    start: Instant,
    dur: Duration,
}

/// Pending click action, resolved on release if the pointer did not move.
#[derive(Debug, Clone)]
pub(crate) enum Pending {
    Link(crate::doc::Link),
    Toggle(usize),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Drag {
    None,
    Select,
    Scrollbar { grab: f32 },
}

/// Counters for diagnostics and tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    /// Items shaped synchronously on the UI thread (a visible item the worker had not done).
    pub sync_shapes: u64,
    /// Items shaped by the background worker.
    pub worker_shapes: u64,
    pub cached_items: usize,
    /// Streaming ticks and how many of them re-laid out more than the tail.
    pub stream_flushes: u64,
    pub stream_frozen_reshapes: u64,
    pub last_prepare_us: u64,
}

/// Saved scroll position (app-polish.md: restore the position only when not following).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollState {
    pub follow: bool,
    pub item: ItemId,
    pub offset: f32,
}

pub(crate) struct Inner {
    pub items: Vec<Item>,
    next_id: ItemId,
    pub heights: Heights,
    pub style: Arc<Style>,
    pub params: LayoutParams,
    pub gen: u32,
    pub width: f32,
    pub viewport: f32,
    pub anchor: Anchor,
    pub follow: bool,
    pub new_below: usize,
    pub selection: Option<Selection>,
    pub focused: bool,
    pub find: Find,
    index: Vec<Option<ItemText>>,
    pub visible: Vec<Visible>,
    last_range: (usize, usize, u32, i8),
    pub scroll_dir: i8,
    pub anim: Option<Anim>,
    pub power: Power,
    role_mask: u32,
    divider: Option<ItemId>,
    labels: HashMap<String, Arc<ct::Buffer>>,
    labels_gen: u32,
    streaming: Vec<ItemId>,
    pub stats: Stats,
    // interaction state (owned by the widget)
    pub drag: Drag,
    pub last_click: Option<iced::advanced::mouse::Click>,
    pub pending: Option<(Pending, Point)>,
    pub hover_code: Option<(usize, u32)>,
    pub copied: Option<(ItemId, u32)>,
    pub last_frame: Option<Instant>,
    pub hover_scrollbar: bool,
    pub mods: iced::keyboard::Modifiers,
    pending_reveal: Option<(usize, u32, u32)>,
}

/// Default number of shaped items kept: the viewport plus the prefetch window (about 4
/// viewports) several times over.
pub const DEFAULT_CACHE_ITEMS: usize = 128;

/// The transcript model. See the crate docs for the API overview.
pub struct Transcript {
    pub(crate) inner: RefCell<Inner>,
    pub(crate) shared: Arc<Shared>,
}

impl Drop for Transcript {
    fn drop(&mut self) {
        self.shared.lock().quit = true;
        self.shared.cv.notify_all();
    }
}

impl Default for Transcript {
    fn default() -> Self {
        Self::new(Style::dark())
    }
}

impl Transcript {
    /// A transcript with the default shaped-item cache size ([`DEFAULT_CACHE_ITEMS`]).
    pub fn new(style: Style) -> Self {
        Self::with_cache(style, DEFAULT_CACHE_ITEMS)
    }

    /// `cache_items` bounds how many shaped items are kept (about 120 KB each for a typical
    /// assistant message; measured on the spike fixture).
    pub fn with_cache(style: Style, cache_items: usize) -> Self {
        let style = Arc::new(style);
        let params = LayoutParams::new(style.clone(), style.px(style.column_width));
        let shared = Shared::new(params.clone(), cache_items.max(32));
        worker::spawn(shared.clone());
        let inner = Inner {
            items: Vec::new(),
            next_id: 1,
            heights: Heights::default(),
            width: params.width,
            params,
            style,
            gen: 1,
            viewport: 800.0,
            anchor: Anchor::default(),
            follow: true,
            new_below: 0,
            selection: None,
            focused: false,
            find: Find::default(),
            index: Vec::new(),
            visible: Vec::new(),
            last_range: (usize::MAX, 0, 0, 0),
            scroll_dir: 1,
            anim: None,
            power: Power::new(PowerSettings::default()),
            role_mask: u32::MAX,
            divider: None,
            labels: HashMap::new(),
            labels_gen: 0,
            streaming: Vec::new(),
            stats: Stats::default(),
            drag: Drag::None,
            last_click: None,
            pending: None,
            hover_code: None,
            copied: None,
            last_frame: None,
            hover_scrollbar: false,
            mods: iced::keyboard::Modifiers::default(),
            pending_reveal: None,
        };
        Transcript { inner: RefCell::new(inner), shared }
    }

    pub fn len(&self) -> usize {
        self.inner.borrow().items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn id(&self, index: usize) -> Option<ItemId> {
        self.inner.borrow().items.get(index).map(|i| i.id)
    }

    pub fn index_of(&self, id: ItemId) -> Option<usize> {
        self.inner.borrow().idx_of(id, 0)
    }

    pub fn content(&self, index: usize) -> Option<Arc<ItemContent>> {
        self.inner.borrow().items.get(index).map(|i| i.content.clone())
    }

    /// Append an item. When the view is not following the tail, it counts toward "N new ↓".
    pub fn push(&mut self, content: ItemContent) -> ItemId {
        let n = self.len();
        self.insert(n, content)
    }

    /// Append many items with one lock of the worker queue.
    pub fn extend(&mut self, items: impl IntoIterator<Item = ItemContent>) {
        let mut jobs = Vec::new();
        {
            let inner = self.inner.get_mut();
            for c in items {
                let id = inner.next_id;
                inner.next_id += 1;
                let content = Arc::new(c);
                let hidden = inner.role_mask & content.role() as u32 == 0;
                let h = if hidden { 0.0 } else { estimate(&content, false, &inner.style, inner.width) };
                let idx = inner.items.len();
                jobs.push(Job { idx, id, rev: 0, content: content.clone(), expanded: false });
                inner.items.push(Item { id, rev: 0, content, expanded: false, hidden, stream: None });
                inner.heights.push(h);
                inner.index.push(None);
                if !inner.follow {
                    inner.new_below += 1;
                }
            }
        }
        let mut w = self.shared.lock();
        w.index_queue.extend(jobs);
        self.shared.cv.notify_one();
    }

    /// Insert an item before `index` (e.g. older history loaded on demand). The viewport keeps
    /// showing the same content.
    pub fn insert(&mut self, index: usize, content: ItemContent) -> ItemId {
        let inner = self.inner.get_mut();
        let index = index.min(inner.items.len());
        let id = inner.next_id;
        inner.next_id += 1;
        let content = Arc::new(content);
        let hidden = inner.role_mask & content.role() as u32 == 0;
        let h = if hidden { 0.0 } else { estimate(&content, false, &inner.style, inner.width) };
        let at_end = index == inner.items.len();
        inner.items.insert(index, Item { id, rev: 0, content: content.clone(), expanded: false, hidden, stream: None });
        if at_end {
            inner.heights.push(h);
            inner.index.push(None);
            if !inner.follow {
                inner.new_below += 1;
            }
        } else {
            inner.heights.insert(index, h);
            inner.index.insert(index, None);
            if inner.anchor.item >= index && !inner.items.is_empty() {
                inner.anchor.item += 1;
            }
            if let Some(s) = inner.selection.as_mut() {
                s.shift_items(index, 1);
            }
            inner.find.shift_items(index, 1);
            inner.last_range.0 = usize::MAX;
        }
        let job = Job { idx: index, id, rev: 0, content, expanded: false };
        self.shared.lock().index_queue.push_back(job);
        self.shared.cv.notify_one();
        id
    }

    /// Remove an item.
    pub fn remove(&mut self, index: usize) {
        let inner = self.inner.get_mut();
        if index >= inner.items.len() {
            return;
        }
        let id = inner.items[index].id;
        inner.items.remove(index);
        inner.heights.remove(index);
        inner.index.remove(index);
        inner.streaming.retain(|s| *s != id);
        if inner.divider == Some(id) {
            inner.divider = None;
        }
        if inner.anchor.item > index {
            inner.anchor.item -= 1;
        }
        if let Some(s) = inner.selection.as_mut() {
            if s.anchor.item == index || s.focus.item == index {
                inner.selection = None;
            } else {
                s.shift_items(index + 1, -1);
            }
        }
        inner.find.shift_items(index + 1, -1);
        let q = inner.find.query().to_string();
        if !q.is_empty() {
            inner.find.clear();
            inner.ensure_index();
            inner.set_query(&q);
        }
        inner.last_range.0 = usize::MAX;
    }

    /// Replace an item's content.
    pub fn replace(&mut self, index: usize, content: ItemContent) {
        let inner = self.inner.get_mut();
        let Some(it) = inner.items.get_mut(index) else { return };
        it.content = Arc::new(content);
        it.rev += 1;
        it.stream = None;
        inner.changed(index);
    }

    /// "Since you last looked": show one divider before `index` (moving any previous one).
    pub fn set_divider(&mut self, index: usize, label: impl Into<String>) {
        if let Some(old) = self.inner.get_mut().divider.take() {
            if let Some(i) = self.index_of(old) {
                self.remove(i);
            }
        }
        let i = index.min(self.len());
        let id = self.insert(i, ItemContent::Divider(label.into()));
        let inner = self.inner.get_mut();
        inner.divider = Some(id);
        if i < inner.items.len() && !inner.follow {
            // the divider itself is not "new"
            inner.new_below = inner.new_below.saturating_sub(usize::from(i + 1 == inner.items.len()));
        }
    }

    pub fn clear_divider(&mut self) {
        if let Some(old) = self.inner.get_mut().divider.take() {
            if let Some(i) = self.index_of(old) {
                self.remove(i);
            }
        }
    }

    // ---- streaming ----

    /// Start streaming into item `index` (must be markdown). Its current text becomes the start.
    pub fn stream_begin(&mut self, index: usize) {
        let inner = self.inner.get_mut();
        let Some(it) = inner.items.get_mut(index) else { return };
        let ItemContent::Markdown(src) = &*it.content else { return };
        it.stream = Some(Box::new(Stream {
            src: src.clone(),
            dirty: true,
            gen: 0,
            frozen_end: 0,
            frozen: Vec::new(),
            frozen_blocks: 0,
            frozen_y: 0.0,
            tail_src: String::new(),
            tail: None,
            shaped: None,
        }));
        let id = it.id;
        inner.streaming.push(id);
    }

    /// Push an empty assistant message and start streaming into it. Returns its index.
    pub fn stream_push(&mut self) -> usize {
        self.push(ItemContent::Markdown(String::new()));
        let i = self.len() - 1;
        self.stream_begin(i);
        i
    }

    /// Append streamed text. Cheap: the text is laid out once per frame, on the next draw,
    /// and only the paragraph being written is re-laid out.
    pub fn stream_append(&mut self, index: usize, text: &str) {
        let inner = self.inner.get_mut();
        if let Some(st) = inner.items.get_mut(index).and_then(|i| i.stream.as_mut()) {
            st.src.push_str(text);
            st.dirty = true;
        }
    }

    /// Finish streaming: the item becomes a normal markdown item, keeping its layout.
    pub fn stream_end(&mut self, index: usize) {
        let inner = self.inner.get_mut();
        let gen = inner.gen;
        let Some(it) = inner.items.get_mut(index) else { return };
        let Some(st) = it.stream.take() else { return };
        it.content = Arc::new(ItemContent::Markdown(st.src));
        it.rev += 1;
        let (id, rev) = (it.id, it.rev);
        inner.streaming.retain(|s| *s != id);
        if let (Some(sh), false) = (st.shaped, st.dirty || st.gen != gen) {
            self.shared.lock().insert(id, rev, gen, sh);
        }
        inner.index[index] = None;
        let job = Job { idx: index, id, rev, content: inner.items[index].content.clone(), expanded: false };
        self.shared.lock().index_queue.push_back(job);
        self.shared.cv.notify_one();
    }

    // ---- groups, filters ----

    /// Expand or collapse one tool line.
    pub fn set_expanded(&mut self, index: usize, expanded: bool) {
        self.inner.get_mut().set_expanded(index, expanded);
    }

    /// Expand or collapse every tool line.
    pub fn set_all_tools_expanded(&mut self, expanded: bool) {
        let inner = self.inner.get_mut();
        for i in 0..inner.items.len() {
            if matches!(*inner.items[i].content, ItemContent::Tool { .. } | ItemContent::Call(_)) && inner.items[i].expanded != expanded {
                inner.set_expanded(i, expanded);
            }
        }
    }

    /// Show only roles whose bit is in `mask` (bits of [`Role`]); `u32::MAX` shows everything.
    pub fn set_role_filter(&mut self, mask: u32) {
        let inner = self.inner.get_mut();
        inner.role_mask = mask;
        for i in 0..inner.items.len() {
            let hidden = mask & inner.items[i].content.role() as u32 == 0;
            if hidden != inner.items[i].hidden {
                inner.items[i].hidden = hidden;
                let h = if hidden { 0.0 } else { estimate(&inner.items[i].content, inner.items[i].expanded, &inner.style, inner.width) };
                inner.heights.set(i, h);
            }
        }
        inner.last_range.0 = usize::MAX;
    }

    pub fn role_visible(&self, role: Role) -> bool {
        self.inner.borrow().role_mask & role as u32 != 0
    }

    // ---- style, power ----

    /// Change tokens, fonts or zoom: every item is re-laid out (visible ones on the next frame,
    /// the rest in the background). The viewport stays anchored to the same item.
    pub fn set_style(&mut self, style: Style) {
        let inner = self.inner.get_mut();
        inner.style = Arc::new(style);
        inner.bump_gen(&self.shared);
    }

    pub fn style(&self) -> Arc<Style> {
        self.inner.borrow().style.clone()
    }

    pub fn set_zoom(&mut self, zoom: f32) {
        let mut s = (*self.style()).clone();
        s.zoom = zoom.clamp(0.5, 3.0);
        self.set_style(s);
    }

    pub fn set_power(&mut self, p: PowerSettings) {
        self.inner.get_mut().power.settings = p;
    }

    pub fn reduce_motion(&self) -> bool {
        self.inner.borrow().power.reduce_motion()
    }

    /// The AC state as last read (refreshed at most every 10 s while frames are drawn).
    pub fn on_battery(&self) -> bool {
        self.inner.borrow().power.on_battery()
    }

    // ---- viewport ----

    pub fn is_following(&self) -> bool {
        self.inner.borrow().follow
    }

    /// Items appended since the view stopped following the tail ("N new ↓").
    pub fn new_below(&self) -> usize {
        self.inner.borrow().new_below
    }

    pub fn jump_to_bottom(&mut self) {
        self.inner.get_mut().jump_to_bottom();
    }

    pub fn scroll_to_item(&mut self, index: usize) {
        let inner = self.inner.get_mut();
        if index < inner.items.len() {
            inner.follow = false;
            inner.anim = None;
            inner.anchor = Anchor { item: index, offset: 0.0 };
            inner.last_range.0 = usize::MAX;
        }
    }

    pub fn scroll_by(&mut self, dy: f32) {
        self.inner.get_mut().scroll_by(dy as f64);
    }

    pub fn scroll_state(&self) -> ScrollState {
        let i = self.inner.borrow();
        let id = i.items.get(i.anchor.item).map_or(0, |it| it.id);
        ScrollState { follow: i.follow, item: id, offset: i.anchor.offset }
    }

    /// Restore a saved position in the first frame. The position is item-relative, so it is
    /// exact even though most heights are still estimates.
    pub fn restore_scroll(&mut self, s: ScrollState) {
        let idx = self.index_of(s.item);
        let inner = self.inner.get_mut();
        match (s.follow, idx) {
            (false, Some(i)) => {
                inner.follow = false;
                inner.anchor = Anchor { item: i, offset: s.offset };
            }
            _ => inner.follow = true,
        }
    }

    // ---- selection ----

    pub fn selection(&self) -> Option<Selection> {
        self.inner.borrow().selection.filter(|s| !s.is_empty())
    }

    pub fn set_selection(&mut self, s: Option<Selection>) {
        self.inner.get_mut().selection = s;
    }

    pub fn select_all(&mut self) {
        self.inner.get_mut().select_all();
    }

    pub fn clear_selection(&mut self) {
        self.inner.get_mut().selection = None;
    }

    /// The selected text as plain text or markdown.
    pub fn selected_text(&self, fmt: CopyFormat) -> Option<String> {
        self.inner.borrow_mut().selected_text(fmt)
    }

    /// The plain text of a whole item ("copy message").
    pub fn item_text(&self, index: usize, fmt: CopyFormat) -> Option<String> {
        let mut i = self.inner.borrow_mut();
        let b = i.blocks_of(index)?;
        let n = b.count();
        let last = b.block(n.checked_sub(1)?).text.len() as u32;
        Some(extract(Pos::new(index, 0, 0), Pos::new(index, n as u32 - 1, last), fmt, |k| i.blocks_of(k)))
    }

    // ---- find ----

    /// Set the find query; returns the number of matches over the whole transcript.
    pub fn find(&mut self, query: &str) -> usize {
        let inner = self.inner.get_mut();
        inner.ensure_index();
        inner.set_query(query);
        if inner.find.current_match().is_some() {
            inner.reveal_match();
        }
        inner.find.matches().len()
    }

    /// Go to the next match; returns `(current 1-based, total)`.
    pub fn find_next(&mut self) -> Option<(usize, usize)> {
        let inner = self.inner.get_mut();
        inner.find.next_match()?;
        inner.reveal_match();
        self.find_status()
    }

    pub fn find_prev(&mut self) -> Option<(usize, usize)> {
        let inner = self.inner.get_mut();
        inner.find.prev_match()?;
        inner.reveal_match();
        self.find_status()
    }

    pub fn find_status(&self) -> Option<(usize, usize)> {
        let i = self.inner.borrow();
        let n = i.find.matches().len();
        i.find.current().map(|c| (c + 1, n))
    }

    pub fn find_clear(&mut self) {
        self.inner.get_mut().find.clear();
    }

    pub fn stats(&self) -> Stats {
        let mut s = self.inner.borrow().stats;
        let w = self.shared.lock();
        s.worker_shapes = w.shaped_by_worker;
        s.cached_items = w.len();
        s
    }

    /// Run the per-frame work now (normally done in draw). For tests and benches.
    pub fn prepare(&self) {
        self.inner.borrow_mut().prepare(&self.shared, Instant::now());
    }

    /// Set the viewport size the widget would set (for tests and headless use).
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        let shared = self.shared.clone();
        self.inner.get_mut().set_bounds(width, height, &shared);
    }

    /// Wait until the background worker has nothing queued (for tests and benches).
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let t = Instant::now();
        while t.elapsed() < timeout {
            {
                let w = self.shared.lock();
                if w.queue.is_empty() && w.index_queue.is_empty() {
                    drop(w);
                    std::thread::sleep(Duration::from_millis(5));
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }
}

impl Inner {
    pub fn geo(&self) -> Geometry {
        Geometry { pad_top: self.style.px(self.style.pad_top), pad_bottom: self.style.px(self.style.pad_bottom), viewport: self.viewport }
    }

    pub fn idx_of(&self, id: ItemId, hint: usize) -> Option<usize> {
        if self.items.get(hint).is_some_and(|i| i.id == id) {
            return Some(hint);
        }
        // ids grow with pushes, so a binary search usually works; fall back to a scan
        let p = self.items.partition_point(|i| i.id < id);
        if self.items.get(p).is_some_and(|i| i.id == id) {
            return Some(p);
        }
        self.items.iter().position(|i| i.id == id)
    }

    fn item_h(&self, idx: usize, shaped_h: f32) -> f32 {
        if self.items[idx].hidden {
            0.0
        } else {
            shaped_h + self.style.px(self.style.item_gap)
        }
    }

    fn changed(&mut self, index: usize) {
        // the old height stays until the item is re-measured, so nothing below the anchor jumps
        self.index[index] = None;
        self.last_range.0 = usize::MAX;
        if let Some(s) = self.selection {
            if s.touches_item(index) {
                self.selection = None;
            }
        }
    }

    pub(crate) fn set_expanded(&mut self, index: usize, expanded: bool) {
        let Some(it) = self.items.get_mut(index) else { return };
        if it.expanded == expanded {
            return;
        }
        it.expanded = expanded;
        it.rev += 1;
        self.changed(index);
    }

    fn bump_gen(&mut self, shared: &Shared) {
        self.gen += 1;
        self.params = LayoutParams::new(self.style.clone(), self.width);
        let mut w = shared.lock();
        w.gen = self.gen;
        w.params = self.params.clone();
        w.queue.clear();
        drop(w);
        self.last_range.0 = usize::MAX;
        self.labels.clear();
    }

    /// The widget's bounds changed.
    pub fn set_bounds(&mut self, width: f32, height: f32, shared: &Shared) {
        let col = self.style.px(self.style.column_width).min((width - self.style.px(48.0)).max(self.style.px(120.0)));
        self.viewport = height;
        if (col - self.width).abs() > 0.5 {
            self.width = col;
            self.bump_gen(shared);
        }
    }

    pub fn scroll_by(&mut self, dy: f64) {
        if dy == 0.0 {
            return;
        }
        self.anim = None;
        let g = self.geo();
        self.anchor = g.scroll(&self.heights, self.anchor, dy);
        self.scroll_dir = if dy > 0.0 { 1 } else { -1 };
        if dy < 0.0 {
            self.follow = false;
        } else if g.at_bottom(&self.heights, self.anchor) {
            self.follow = true;
            self.new_below = 0;
        }
    }

    pub fn scroll_to_top(&mut self, top: f64, animate: bool) {
        let g = self.geo();
        let to = top.clamp(0.0, g.max_top(&self.heights));
        let from = g.top_of(&self.heights, self.anchor);
        self.follow = false;
        if animate && !self.power.reduce_motion() && (to - from).abs() > 1.0 {
            self.anim = Some(Anim { from, to, start: Instant::now(), dur: Duration::from_millis(160) });
        } else {
            self.anim = None;
            self.anchor = g.anchor_at(&self.heights, to);
        }
        self.scroll_dir = if to >= from { 1 } else { -1 };
    }

    pub fn jump_to_bottom(&mut self) {
        let g = self.geo();
        let to = g.max_top(&self.heights);
        self.scroll_to_top(to, true);
        if self.anim.is_none() {
            self.follow = true;
        }
        self.new_below = 0;
    }

    /// Advance a running scroll animation; true while it needs more frames.
    pub fn step_anim(&mut self, now: Instant) -> bool {
        let Some(a) = &self.anim else { return false };
        let t = (now.duration_since(a.start).as_secs_f64() / a.dur.as_secs_f64()).min(1.0);
        let e = 1.0 - (1.0 - t).powi(3);
        let y = a.from + (a.to - a.from) * e;
        let g = self.geo();
        self.anchor = g.anchor_at(&self.heights, y);
        if t >= 1.0 {
            self.anim = None;
            if g.at_bottom(&self.heights, self.anchor) {
                self.follow = true;
                self.new_below = 0;
            }
            return false;
        }
        true
    }

    pub fn item_top(&self, idx: usize) -> f64 {
        self.geo().pad_top as f64 + self.heights.prefix(idx)
    }

    pub fn top(&self) -> f64 {
        self.geo().top_of(&self.heights, self.anchor)
    }

    /// The shaped item, from the stream, the cache or shaped now on this thread.
    pub fn shaped(&mut self, idx: usize, shared: &Shared) -> Option<Arc<ShapedItem>> {
        let it = self.items.get(idx)?;
        if let Some(st) = &it.stream {
            if let Some(s) = &st.shaped {
                return Some(s.clone());
            }
            self.flush_stream(idx);
            return self.items[idx].stream.as_ref().and_then(|s| s.shaped.clone());
        }
        let (id, rev, content, expanded) = (it.id, it.rev, it.content.clone(), it.expanded);
        if let Some(s) = shared.lock().get(id, rev) {
            self.fix_height(idx, s.height);
            return Some(s);
        }
        let s = Arc::new(layout_item(&content, expanded, &self.params));
        self.stats.sync_shapes += 1;
        shared.lock().insert(id, rev, self.gen, s.clone());
        self.fix_height(idx, s.height);
        Some(s)
    }

    fn fix_height(&mut self, idx: usize, shaped_h: f32) -> bool {
        let h = self.item_h(idx, shaped_h);
        if (self.heights.get(idx) - h).abs() > 0.01 {
            self.heights.set(idx, h);
            return true;
        }
        false
    }

    /// Blocks of an item, for copy: shaped if available, else parsed now.
    pub fn blocks_of(&mut self, idx: usize) -> Option<Arc<dyn BlockSource>> {
        let it = self.items.get(idx)?;
        if it.hidden {
            return None;
        }
        if let Some(st) = &it.stream {
            if let Some(s) = &st.shaped {
                return Some(s.clone() as Arc<dyn BlockSource>);
            }
            let b = parse_markdown(&st.src, &self.params.parse);
            return Some(Arc::new(b));
        }
        Some(Arc::new(parse_item(&it.content, it.expanded, &self.params.parse)))
    }

    fn flush_stream(&mut self, idx: usize) {
        let gen = self.gen;
        let params = self.params.clone();
        let gap = self.style.px(self.style.block_gap);
        let find_active = self.find.is_active();
        let Some(st) = self.items[idx].stream.as_mut() else { return };
        if !st.dirty && st.gen == gen && st.shaped.is_some() {
            return;
        }
        self.stats.stream_flushes += 1;
        if st.gen != gen {
            st.frozen.clear();
            st.frozen_blocks = 0;
            st.frozen_y = 0.0;
            st.frozen_end = 0;
            st.tail = None;
            st.tail_src.clear();
            st.gen = gen;
        }
        let y0 = |st: &Stream| if st.frozen_blocks > 0 { st.frozen_y + gap } else { 0.0 };
        let new_end = freeze_point(&st.src, st.frozen_end);
        if new_end > st.frozen_end {
            let chunk = &st.src[st.frozen_end..new_end];
            let reuse = match &st.tail {
                Some(t) if !t.blocks.is_empty() && st.tail_src.trim_end() == chunk.trim_end() => Some(t.clone()),
                _ => None,
            };
            let seg = match reuse {
                Some(t) => t,
                None => {
                    self.stats.stream_frozen_reshapes += 1;
                    let blocks = parse_markdown(chunk, &params.parse);
                    Arc::new(layout_blocks(blocks, &params, y0(st), st.frozen_blocks))
                }
            };
            if !seg.blocks.is_empty() {
                st.frozen_y = seg.y1;
                st.frozen_blocks += seg.blocks.len() as u32;
                st.frozen.push(seg);
            }
            st.frozen_end = new_end;
            st.tail = None;
            st.tail_src.clear();
        }
        let tail_src = &st.src[st.frozen_end..];
        if st.tail.is_none() || tail_src != st.tail_src {
            let blocks = parse_markdown(tail_src, &params.parse);
            st.tail = Some(Arc::new(layout_blocks(blocks, &params, y0(st), st.frozen_blocks)));
            st.tail_src = tail_src.to_string();
        }
        let mut segs = Vec::with_capacity(st.frozen.len() + 1);
        segs.extend(st.frozen.iter().cloned());
        if let Some(t) = &st.tail {
            if !t.blocks.is_empty() {
                segs.push(t.clone());
            }
        }
        let height = segs.last().map_or(0.0, |s| s.y1);
        let shaped = Arc::new(ShapedItem { segs, height });
        st.shaped = Some(shaped.clone());
        st.dirty = false;
        self.fix_height(idx, height);
        if find_active {
            let blocks: Vec<Block> = shaped.segs.iter().flat_map(|s| s.blocks.iter().cloned()).collect();
            let t = index_text(&blocks);
            self.find.update_item(idx, Some(&t));
            self.index[idx] = Some(t);
        } else {
            self.index[idx] = None;
        }
    }

    /// Fill missing find-index entries synchronously (normally the worker has done this).
    pub fn ensure_index(&mut self) {
        for i in 0..self.items.len() {
            if self.index[i].is_some() || self.items[i].hidden {
                continue;
            }
            let blocks: Vec<Block> = match &self.items[i].stream {
                Some(st) => parse_markdown(&st.src, &self.params.parse),
                None => parse_item(&self.items[i].content, self.items[i].expanded, &self.params.parse),
            };
            self.index[i] = Some(index_text(&blocks));
        }
    }

    pub fn set_query(&mut self, q: &str) {
        let near = self.anchor.item;
        let n = self.items.len();
        let (index, items) = (&self.index, &self.items);
        self.find.set_query(q, n, near, |i| if items[i].hidden { None } else { index[i].as_ref() });
    }

    /// Scroll so the current match is a third of the way down the viewport.
    pub fn reveal_match(&mut self) {
        let Some(m) = self.find.current_match() else { return };
        self.pending_reveal = Some((m.item, m.block, m.start));
        self.last_range.0 = usize::MAX;
    }

    pub(crate) fn select_all(&mut self) {
        let n = self.items.len();
        let Some(last) = (0..n).rev().find(|i| !self.items[*i].hidden) else { return };
        let Some(first) = (0..n).find(|i| !self.items[*i].hidden) else { return };
        let Some(b) = self.blocks_of(last) else { return };
        let nb = b.count();
        if nb == 0 {
            return;
        }
        let end = Pos::new(last, nb as u32 - 1, b.block(nb - 1).text.len() as u32);
        self.selection = Some(Selection { anchor: Pos::new(first, 0, 0), focus: end });
    }

    pub(crate) fn selected_text(&mut self, fmt: CopyFormat) -> Option<String> {
        let s = self.selection.filter(|s| !s.is_empty())?;
        let (a, b) = s.ordered();
        Some(extract(a, b, fmt, |i| self.blocks_of(i)))
    }

    pub fn label(&mut self, text: &str, mono: bool, size: f32) -> Arc<ct::Buffer> {
        if self.labels_gen != self.gen {
            self.labels.clear();
            self.labels_gen = self.gen;
        }
        let key = format!("{mono}{size}{text}");
        if let Some(b) = self.labels.get(&key) {
            return b.clone();
        }
        let font = if mono { self.style.mono_font } else { self.style.body_font };
        let b = shape_label(text, font, self.style.px(size), self.style.px(size * 1.5));
        if self.labels.len() > 64 {
            self.labels.clear();
        }
        self.labels.insert(key, b.clone());
        b
    }

    /// Per-frame work: streamed text, worker results, viewport, visible items, prefetch.
    pub fn prepare(&mut self, shared: &Shared, now: Instant) {
        let t0 = Instant::now();
        self.power.refresh(now);
        // worker results
        let (measured, indexed) = {
            let mut w = shared.lock();
            (std::mem::take(&mut w.measured), std::mem::take(&mut w.indexed))
        };
        for m in measured {
            if m.gen != self.gen {
                continue;
            }
            if let Some(i) = self.idx_of(m.id, m.idx) {
                if self.items[i].rev == m.rev && self.items[i].stream.is_none() {
                    self.fix_height(i, m.height);
                }
            }
        }
        let find_active = self.find.is_active();
        for x in indexed {
            if let Some(i) = self.idx_of(x.id, x.idx) {
                if self.items[i].rev == x.rev && self.items[i].stream.is_none() {
                    if find_active {
                        self.find.update_item(i, Some(&x.text));
                    }
                    self.index[i] = Some(x.text);
                }
            }
        }
        // streamed text: one layout per frame however many appends arrived
        for k in 0..self.streaming.len() {
            let id = self.streaming[k];
            if let Some(i) = self.idx_of(id, self.items.len().saturating_sub(1)) {
                self.flush_stream(i);
            }
        }
        if let Some((item, block, off)) = self.pending_reveal.take() {
            if let Some(s) = self.shaped(item, shared) {
                let y = s.caret(block as usize, off as usize).map_or(0.0, |(p, _)| p.y);
                let target = self.item_top(item) + y as f64 - self.viewport as f64 / 3.0;
                self.scroll_to_top(target, true);
            }
        }
        self.step_anim(now);
        let g = self.geo();
        // visible items, shaped; heights fixed up until the range is stable
        let mut range = 0..0;
        for _ in 0..4 {
            self.anchor = if self.follow { g.bottom(&self.heights) } else { g.clamp(&self.heights, self.anchor) };
            range = g.range(&self.heights, self.anchor, 0.0, 0.0);
            let mut changed = false;
            for i in range.clone() {
                if self.items[i].hidden {
                    continue;
                }
                let before = self.heights.get(i);
                let _ = self.shaped(i, shared);
                changed |= self.heights.get(i) != before;
            }
            if !changed {
                break;
            }
        }
        self.visible.clear();
        for i in range.clone() {
            if self.items[i].hidden {
                continue;
            }
            if let Some(s) = self.shaped(i, shared) {
                let top = self.item_top(i);
                self.visible.push(Visible { idx: i, top, item: s });
            }
        }
        // prefetch around the viewport, scroll direction first
        let key = (range.start, range.end, self.gen, self.scroll_dir);
        if key != self.last_range {
            self.last_range = key;
            let n = self.items.len();
            let vp = self.viewport;
            let (before, after) = if self.scroll_dir >= 0 { (vp, vp * 3.0) } else { (vp * 3.0, vp) };
            let wide = g.range(&self.heights, self.anchor, before, after);
            let fwd: Vec<usize> = (range.end..wide.end.min(n)).collect();
            let back: Vec<usize> = (wide.start..range.start).rev().collect();
            let order: Vec<usize> = if self.scroll_dir >= 0 { fwd.into_iter().chain(back).collect() } else { back.into_iter().chain(fwd).collect() };
            let mut w = shared.lock();
            w.queue.clear();
            for i in order {
                let it = &self.items[i];
                if it.hidden || it.stream.is_some() || w.has(it.id, it.rev) {
                    continue;
                }
                w.queue.push_back(Job { idx: i, id: it.id, rev: it.rev, content: it.content.clone(), expanded: it.expanded });
            }
            if !w.queue.is_empty() {
                shared.cv.notify_one();
            }
        }
        self.stats.last_prepare_us = t0.elapsed().as_micros() as u64;
    }

    /// Content point -> (item, item-relative point). Content x is relative to the column.
    pub fn locate(&self, p: Point) -> Option<(usize, Point)> {
        if self.items.is_empty() {
            return None;
        }
        let g = self.geo();
        let y = p.y as f64 - g.pad_top as f64;
        let (mut idx, _) = self.heights.locate(y.max(0.0));
        // skip hidden items forward/backward
        while idx > 0 && self.items[idx].hidden {
            idx -= 1;
        }
        if self.items[idx].hidden {
            return None;
        }
        let top = self.item_top(idx);
        Some((idx, Point::new(p.x, (p.y as f64 - top) as f32)))
    }

    /// Hit-test a content point into a selection position.
    pub fn hit(&mut self, p: Point, shared: &Shared) -> Option<Pos> {
        let (idx, ip) = self.locate(p)?;
        let s = self.shaped(idx, shared)?;
        let (b, o) = s.hit(ip)?;
        Some(Pos::new(idx, b, o))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::power::ReduceMotion;

    fn md(i: usize) -> ItemContent {
        ItemContent::Markdown(format!(
            "## Step {i}\n\nParagraph {i} about the fold and the holdout, with `cv_score` and some more words to wrap.\n\n- a {i}\n- b\n\n```py\nx = {i}\nprint(x)\n```"
        ))
    }

    fn fixture(n: usize) -> Transcript {
        let mut t = Transcript::new(Style::dark());
        t.set_power(PowerSettings { reduce_motion: ReduceMotion::On, battery_fps_cap: 60, force_battery: Some(false) });
        t.extend((0..n).map(|i| match i % 4 {
            0 | 1 => md(i),
            2 => ItemContent::Tool { summary: format!("Ran {i} commands"), detail: "ls\npwd".into() },
            _ => ItemContent::User(format!("user message {i}")),
        }));
        t.set_viewport(1000.0, 900.0);
        t
    }

    fn visible_first(t: &Transcript) -> (usize, f64) {
        let i = t.inner.borrow();
        let v = &i.visible[0];
        (v.idx, v.top - i.top())
    }

    #[test]
    fn virtualizes_and_follows_tail() {
        let t = fixture(10_000);
        t.prepare();
        let i = t.inner.borrow();
        assert!(i.follow);
        assert!(i.visible.len() < 30, "only visible items: {}", i.visible.len());
        assert_eq!(i.visible.last().unwrap().idx, 9_999);
        assert!(i.stats.sync_shapes as usize <= i.visible.len() + 4);
        assert!(i.geo().at_bottom(&i.heights, i.anchor));
    }

    #[test]
    fn new_items_pill_and_no_jump() {
        let mut t = fixture(2_000);
        t.prepare();
        t.scroll_by(-3_000.0);
        t.prepare();
        assert!(!t.is_following());
        let before = visible_first(&t);
        for k in 0..3 {
            t.push(md(10_000 + k));
        }
        t.prepare();
        assert_eq!(t.new_below(), 3);
        assert_eq!(visible_first(&t), before, "appending below never moves the view");
        t.jump_to_bottom();
        t.prepare();
        assert!(t.is_following());
        assert_eq!(t.new_below(), 0);
    }

    #[test]
    fn height_corrections_above_do_not_jump() {
        let t = fixture(5_000);
        t.prepare();
        {
            let mut i = t.inner.borrow_mut();
            let g = i.geo();
            i.anchor = g.anchor_at(&i.heights, i.heights.total() / 2.0);
            i.follow = false;
            i.scroll_dir = -1; // prefetch mostly above the viewport
        }
        t.prepare();
        let a0 = t.inner.borrow().anchor;
        let v0 = visible_first(&t);
        assert!(t.wait_idle(Duration::from_secs(20)));
        t.prepare();
        let i = t.inner.borrow();
        assert!(i.stats.sync_shapes > 0);
        assert_eq!(i.anchor, a0);
        drop(i);
        let v1 = visible_first(&t);
        assert_eq!(v0.0, v1.0);
        assert!((v0.1 - v1.1).abs() < 0.01, "screen offset of the first item {v0:?} {v1:?}");
        assert!(t.stats().worker_shapes > 10, "worker prefetched");
    }

    #[test]
    fn streaming_freezes_paragraphs_and_batches() {
        let mut t = fixture(100);
        let i = t.stream_push();
        t.prepare();
        let mut expected = String::new();
        for k in 0..60 {
            let line = format!("\n\nStreamed line {k}: some words `x` here.");
            expected.push_str(&line);
            t.stream_append(i, &line);
            t.prepare();
        }
        let st = t.stats();
        assert!(st.stream_frozen_reshapes <= 1, "frozen paragraphs reused the tail layout: {st:?}");
        {
            let inner = t.inner.borrow();
            let sh = inner.items[i].stream.as_ref().unwrap().shaped.clone().unwrap();
            assert_eq!(sh.block_count(), 60);
            assert!(sh.segs.len() >= 59, "one frozen segment per paragraph");
            // tail segment holds just the last paragraph
            assert_eq!(sh.segs.last().unwrap().blocks.len(), 1);
        }
        // batching: many appends, one flush
        let f0 = t.stats().stream_flushes;
        for k in 0..10 {
            t.stream_append(i, &format!(" more {k}"));
        }
        t.prepare();
        assert_eq!(t.stats().stream_flushes, f0 + 1);
        t.stream_end(i);
        t.prepare();
        let txt = t.item_text(i, CopyFormat::Plain).unwrap();
        assert!(txt.starts_with("Streamed line 0: some words x here."));
        assert!(txt.ends_with("more 9"));
        assert!(t.is_following());
    }

    #[test]
    fn find_counts_everything_and_reveals() {
        let mut t = fixture(3_000);
        t.prepare();
        let n = t.find("holdout");
        let expected = (0..3_000).filter(|i| i % 4 < 2).count();
        assert_eq!(n, expected);
        assert_eq!(t.find("HOLDOUT"), expected, "ASCII case-insensitive");
        assert_eq!(t.find("step 17\n"), 0);
        let n2 = t.find("paragraph 17 ");
        assert_eq!(n2, 1);
        t.prepare();
        let i = t.inner.borrow();
        assert!(!i.follow);
        assert!(i.visible.iter().any(|v| v.idx == 17), "match item is on screen");
        drop(i);
        // a refinement that keeps the prefix only searches previous matches
        assert_eq!(t.find("paragraph 17 a"), 1);
        assert_eq!(t.find_status(), Some((1, 1)));
    }

    #[test]
    fn selection_across_items_copies_text_and_markdown() {
        let mut t = Transcript::new(Style::dark());
        t.extend([
            ItemContent::Markdown("First **bold** para.\n\n```rs\nfn x() {}\n```".into()),
            ItemContent::User("hello there".into()),
            ItemContent::Markdown("- one\n- two".into()),
        ]);
        t.set_selection(Some(Selection { anchor: Pos::new(0, 0, 6), focus: Pos::new(2, 0, 3) }));
        assert_eq!(t.selected_text(CopyFormat::Plain).unwrap(), "bold para.\n\nfn x() {}\n\nhello there\n\n- one");
        assert_eq!(
            t.selected_text(CopyFormat::Markdown).unwrap(),
            "**bold** para.\n\n```rs\nfn x() {}\n```\n\nhello there\n\n- one"
        );
        t.select_all();
        let all = t.selected_text(CopyFormat::Plain).unwrap();
        assert!(all.starts_with("First bold para.") && all.ends_with("- two"));
    }

    #[test]
    fn hit_testing_through_the_model() {
        let mut t = fixture(50);
        t.scroll_to_item(0);
        t.prepare();
        let mut i = t.inner.borrow_mut();
        let shared = t.shared.clone();
        let top0 = i.item_top(0) as f32;
        // just inside item 0's paragraph block: block 1 offset 0 at its origin
        let s = i.shaped(0, &shared).unwrap();
        let o = s.shaped_block(1).unwrap().origin;
        let p = i.hit(Point::new(o.x + 0.5, top0 + o.y + 4.0), &shared).unwrap();
        assert_eq!(p, Pos::new(0, 1, 0));
        // a point in item 1
        let top1 = i.item_top(1) as f32;
        let p1 = i.hit(Point::new(2.0, top1 + 3.0), &shared).unwrap();
        assert_eq!(p1.item, 1);
    }

    #[test]
    fn width_change_relayouts_and_keeps_anchor() {
        let mut t = fixture(500);
        t.scroll_to_item(200);
        t.prepare();
        let h_wide = t.inner.borrow().heights.get(200);
        t.set_viewport(500.0, 900.0);
        t.prepare();
        let i = t.inner.borrow();
        assert_eq!(i.anchor.item, 200);
        assert!(i.heights.get(200) > h_wide, "narrower column wraps more");
    }

    #[test]
    fn collapse_expand_all_tools() {
        let mut t = fixture(40);
        t.scroll_to_item(0);
        t.prepare();
        let h0 = t.inner.borrow().heights.get(2);
        t.set_all_tools_expanded(true);
        t.prepare();
        let h1 = t.inner.borrow().heights.get(2);
        assert!(h1 > h0);
        t.set_all_tools_expanded(false);
        t.prepare();
        assert_eq!(t.inner.borrow().heights.get(2), h0);
    }

    #[test]
    fn insert_above_and_divider_keep_view() {
        let mut t = fixture(300);
        t.scroll_to_item(150);
        t.prepare();
        let id = t.scroll_state().item;
        t.insert(0, md(9999));
        t.set_divider(100, "since you last looked · 3 runs");
        t.prepare();
        assert_eq!(t.scroll_state().item, id);
        assert_eq!(t.inner.borrow().anchor.item, 152);
        assert!(matches!(*t.content(100).unwrap(), ItemContent::Divider(_)));
        t.set_divider(10, "moved");
        assert_eq!(t.len(), 302);
        assert!(matches!(*t.content(10).unwrap(), ItemContent::Divider(_)));
    }

    #[test]
    fn restore_scroll_is_item_relative() {
        let mut t = fixture(1000);
        t.scroll_to_item(400);
        t.scroll_by(37.0);
        t.prepare();
        let s = t.scroll_state();
        let mut t2 = fixture(1000);
        t2.restore_scroll(s);
        t2.prepare();
        let s2 = t2.scroll_state();
        assert_eq!((s2.item, s2.follow), (s.item, false));
        assert!((s2.offset - s.offset).abs() < 0.01);
    }

    #[test]
    fn role_filter_hides_items() {
        let mut t = fixture(40);
        t.set_role_filter(Role::Assistant as u32);
        t.scroll_to_item(0);
        t.prepare();
        let i = t.inner.borrow();
        assert!(i.visible.iter().all(|v| matches!(*i.items[v.idx].content, ItemContent::Markdown(_))));
    }
}
