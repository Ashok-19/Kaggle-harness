//! The background shaping worker and the shared shaped-item cache.
//!
//! The UI thread owns the transcript and, once per frame, hands the worker a priority list
//! (the items just outside the viewport, in scroll direction first). The worker parses and
//! shapes them off the UI thread and stores the results in an LRU cache keyed by
//! `(item id, revision)` and tagged with the layout generation (width, zoom, style); a result
//! from an older generation is a miss. When it has nothing to shape, the worker builds the
//! find index (parse only) for every item. It sleeps on a condvar otherwise: no polling.

use crate::doc::{joined_text, parse_item, Block, ItemContent};
use crate::find::ItemText;
use crate::layout::{layout_item, LayoutParams, ShapedItem};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

pub type ItemId = u64;

#[derive(Clone)]
pub(crate) struct Job {
    pub idx: usize,
    pub id: ItemId,
    pub rev: u32,
    pub content: Arc<ItemContent>,
    pub expanded: bool,
}

pub(crate) struct Measured {
    pub idx: usize,
    pub id: ItemId,
    pub rev: u32,
    pub gen: u32,
    pub height: f32,
}

pub(crate) struct Indexed {
    pub idx: usize,
    pub id: ItemId,
    pub rev: u32,
    pub text: ItemText,
}

struct Entry {
    rev: u32,
    gen: u32,
    item: Arc<ShapedItem>,
    used: u64,
}

pub(crate) struct Work {
    pub gen: u32,
    pub params: LayoutParams,
    cache: HashMap<ItemId, Entry>,
    tick: u64,
    pub cap: usize,
    pub queue: VecDeque<Job>,
    pub index_queue: VecDeque<Job>,
    pub measured: Vec<Measured>,
    pub indexed: Vec<Indexed>,
    pub quit: bool,
    pub shaped_by_worker: u64,
}

impl Work {
    pub fn get(&mut self, id: ItemId, rev: u32) -> Option<Arc<ShapedItem>> {
        self.tick += 1;
        let t = self.tick;
        let gen = self.gen;
        let e = self.cache.get_mut(&id)?;
        if e.rev != rev || e.gen != gen {
            return None;
        }
        e.used = t;
        Some(e.item.clone())
    }

    pub fn has(&self, id: ItemId, rev: u32) -> bool {
        self.cache.get(&id).is_some_and(|e| e.rev == rev && e.gen == self.gen)
    }

    pub fn insert(&mut self, id: ItemId, rev: u32, gen: u32, item: Arc<ShapedItem>) {
        self.tick += 1;
        self.cache.insert(id, Entry { rev, gen, item, used: self.tick });
        if self.cache.len() > self.cap + self.cap / 8 {
            // evict the least recently used eighth in one pass
            let mut v: Vec<(u64, ItemId)> = self.cache.iter().map(|(k, e)| (e.used, *k)).collect();
            v.sort_unstable();
            for (_, k) in v.iter().take(self.cache.len() - self.cap) {
                self.cache.remove(k);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.cache.len()
    }
}

pub(crate) struct Shared {
    pub work: Mutex<Work>,
    pub cv: Condvar,
}

impl Shared {
    pub fn new(params: LayoutParams, cap: usize) -> Arc<Self> {
        Arc::new(Shared {
            work: Mutex::new(Work {
                gen: 1,
                params,
                cache: HashMap::new(),
                tick: 0,
                cap,
                queue: VecDeque::new(),
                index_queue: VecDeque::new(),
                measured: Vec::new(),
                indexed: Vec::new(),
                quit: false,
                shaped_by_worker: 0,
            }),
            cv: Condvar::new(),
        })
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) fn index_text(blocks: &[Block]) -> ItemText {
    let (s, starts) = joined_text(blocks);
    ItemText::new(&s, starts)
}

pub(crate) fn spawn(shared: Arc<Shared>) {
    let _ = std::thread::Builder::new().name("hk-ui-shape".into()).spawn(move || run(shared));
}

enum Task {
    Shape(Job, LayoutParams, u32),
    Index(Job, LayoutParams),
}

fn run(shared: Arc<Shared>) {
    loop {
        let task = {
            let mut w = shared.lock();
            loop {
                if w.quit {
                    return;
                }
                if let Some(j) = w.queue.pop_front() {
                    if w.has(j.id, j.rev) {
                        continue;
                    }
                    break Task::Shape(j, w.params.clone(), w.gen);
                }
                if let Some(j) = w.index_queue.pop_front() {
                    break Task::Index(j, w.params.clone());
                }
                w = shared.cv.wait(w).unwrap_or_else(|e| e.into_inner());
            }
        };
        match task {
            Task::Shape(j, params, gen) => {
                let item = layout_item(&j.content, j.expanded, &params);
                let blocks: Vec<Block> = item.segs.iter().flat_map(|s| s.blocks.iter().cloned()).collect();
                let text = index_text(&blocks);
                let height = item.height;
                let mut w = shared.lock();
                if w.gen == gen {
                    w.insert(j.id, j.rev, gen, Arc::new(item));
                    w.measured.push(Measured { idx: j.idx, id: j.id, rev: j.rev, gen, height });
                    w.shaped_by_worker += 1;
                }
                w.indexed.push(Indexed { idx: j.idx, id: j.id, rev: j.rev, text });
            }
            Task::Index(j, params) => {
                let blocks = parse_item(&j.content, j.expanded, &params.parse);
                let text = index_text(&blocks);
                shared.lock().indexed.push(Indexed { idx: j.idx, id: j.id, rev: j.rev, text });
            }
        }
    }
}
