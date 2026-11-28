//! Deterministic fixture shared by both spike prototypes (included with #[path]).
//! 10k transcript items, 14 sidebar competitions, 1k ledger rows.
#![allow(dead_code)]

pub const N_ITEMS: usize = 10_000;
pub const N_LEDGER: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    User,
    Assistant,
    Tool,
    Result,
}

#[derive(Clone, Debug)]
pub struct ResultCard {
    pub exp: u32,
    pub holdout: f64,
    pub gain: f64,
    pub ci_lo: f64,
    pub ci_hi: f64,
    pub p_better: f64,
    pub verdict: &'static str,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    /// Markdown for Assistant, plain text for User/Tool.
    pub text: String,
    pub result: Option<ResultCard>,
}

pub struct Competition {
    pub name: String,
    pub group: &'static str,
    pub status: Status,
    pub score: f64,
    pub gap: f64,
    pub gates: u32,
}

#[derive(Clone, Copy)]
pub enum Status {
    Running,
    Gate,
    Paused,
    LimitPaused,
}

pub struct LedgerRow {
    pub exp: u32,
    pub parent: u32,
    pub idea: String,
    pub cv: f64,
    pub lb: Option<f64>,
    pub gain: f64,
    pub status: &'static str,
    pub mins: u32,
}

/// xorshift64*, deterministic.
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1)
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    pub fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn pick<'a, T: ?Sized>(&mut self, xs: &'a [&'a T]) -> &'a T {
        xs[self.below(xs.len() as u64) as usize]
    }
}

const WORDS: &[&str] = &[
    "fold", "holdout", "feature", "target", "encoding", "lightgbm", "gradient", "learning",
    "rate", "validation", "leak", "split", "ensemble", "stack", "seed", "variance", "public",
    "private", "leaderboard", "shake", "submission", "kernel", "quota", "timeline", "baseline",
    "residual", "calibration", "the", "a", "of", "and", "with", "against", "under", "before",
    "after", "strategist", "auditor", "experimenter", "spot-check", "frontier", "champion",
];
const IDENTS: &[&str] = &[
    "cv_score", "n_folds=5", "df.groupby", "lgb.train", "np.mean", "oof_preds", "seed=42",
    "early_stopping", "target_enc", "kfold.split", "roc_auc", "train.parquet",
];
const TOOLS: &[&str] = &[
    "Ran 2 commands, read 3 files",
    "Read train.py, ran smoke kernel",
    "Searched discussions, read 4 posts",
    "Edited features.py (+41 −7)",
    "Ran 1 command, started watching kernel",
    "Pushed kernel v12, polling status",
];
const CODE: &[&str] = &[
    "import numpy as np",
    "import pandas as pd",
    "from sklearn.model_selection import StratifiedKFold",
    "kf = StratifiedKFold(n_splits=5, shuffle=True, random_state=42)",
    "for fold, (tr, va) in enumerate(kf.split(X, y)):",
    "    model = lgb.train(params, lgb.Dataset(X[tr], y[tr]))",
    "    oof[va] = model.predict(X[va])",
    "    print(f\"fold {fold}: {roc_auc_score(y[va], oof[va]):.5f}\")",
    "score = roc_auc_score(y, oof)",
    "df['ratio'] = df['a'] / (df['b'] + 1e-9)",
    "params = dict(learning_rate=0.03, num_leaves=63, feature_fraction=0.8)",
];

fn sentence(r: &mut Rng, words: usize) -> String {
    let mut s = String::new();
    for i in 0..words {
        if i > 0 {
            s.push(' ');
        }
        if r.below(9) == 0 {
            s.push('`');
            s.push_str(r.pick(IDENTS));
            s.push('`');
        } else if r.below(23) == 0 {
            s.push_str("**");
            s.push_str(r.pick(WORDS));
            s.push_str("**");
        } else {
            s.push_str(r.pick(WORDS));
        }
    }
    let mut c = s.chars();
    let first = c.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    format!("{first}{}.", c.as_str())
}

fn assistant(r: &mut Rng, i: usize) -> String {
    let mut md = String::new();
    if r.below(3) == 0 {
        md.push_str(&format!("## Step {i}: {}\n\n", sentence(r, 4).trim_end_matches('.')));
    }
    let paras = 1 + r.below(2);
    for _ in 0..paras {
        let n = 12 + r.below(30) as usize;
        md.push_str(&sentence(r, n));
        md.push_str("\n\n");
    }
    if r.below(2) == 0 {
        for _ in 0..(2 + r.below(3)) {
            md.push_str("- ");
            let n = 4 + r.below(10) as usize;
            md.push_str(&sentence(r, n));
            md.push('\n');
        }
        md.push('\n');
    }
    if r.below(2) == 0 {
        md.push_str("```python\n");
        for _ in 0..(3 + r.below(8)) {
            md.push_str(r.pick(CODE));
            md.push('\n');
        }
        md.push_str("```\n\n");
    }
    if r.below(3) == 0 {
        let n = 8 + r.below(12) as usize;
        md.push_str(&sentence(r, n));
        md.push('\n');
    }
    md.trim_end().to_string()
}

pub fn transcript() -> Vec<Item> {
    let mut r = Rng::new(7);
    let mut v = Vec::with_capacity(N_ITEMS);
    for i in 0..N_ITEMS {
        let roll = r.below(100);
        let item = if i == N_ITEMS - 1 {
            // last item: assistant message that streaming mode appends to
            Item { kind: Kind::Assistant, text: assistant(&mut r, i), result: None }
        } else if roll < 6 {
            let n = 6 + r.below(20) as usize;
            Item { kind: Kind::User, text: sentence(&mut r, n), result: None }
        } else if roll < 50 {
            Item { kind: Kind::Assistant, text: assistant(&mut r, i), result: None }
        } else if roll < 86 {
            Item { kind: Kind::Tool, text: r.pick(TOOLS).to_string(), result: None }
        } else {
            let holdout = 0.80 + r.f() * 0.1;
            let gain = (r.f() - 0.4) * 0.01;
            Item {
                kind: Kind::Result,
                text: String::new(),
                result: Some(ResultCard {
                    exp: i as u32,
                    holdout,
                    gain,
                    ci_lo: gain - 0.002,
                    ci_hi: gain + 0.002,
                    p_better: 0.3 + r.f() * 0.7,
                    verdict: r.pick(&["pass", "pass", "flag: leak?", "fail"]),
                }),
            }
        };
        v.push(item);
    }
    v
}

pub fn stream_line(n: usize) -> String {
    let mut r = Rng::new(1000 + n as u64);
    let w = 10 + r.below(8) as usize;
    format!("\n\nStreamed line {n}: {}", sentence(&mut r, w))
}

pub fn competitions() -> Vec<Competition> {
    let names = [
        ("titanic", "Pinned"),
        ("playground-s6e11", "Pinned"),
        ("home-credit-risk", "Active"),
        ("llm-detect-ai-text", "Active"),
        ("rsna-lumbar", "Active"),
        ("isic-skin-cancer", "Active"),
        ("eedi-misconceptions", "Active"),
        ("child-mind-sleep", "Active"),
        ("lmsys-arena", "Finished"),
        ("ariel-exoplanet", "Finished"),
        ("um-game-playing", "Finished"),
        ("cmi-detect-behavior", "Finished"),
        ("arc-prize-2026", "Hackathons"),
        ("gemma-hackathon", "Hackathons"),
    ];
    let mut r = Rng::new(3);
    names
        .iter()
        .enumerate()
        .map(|(i, (n, g))| Competition {
            name: n.to_string(),
            group: g,
            status: [Status::Running, Status::Gate, Status::Paused, Status::LimitPaused][i % 4],
            score: 0.7 + r.f() * 0.25,
            gap: r.f() * 0.02,
            gates: if i % 3 == 1 { 1 + (i as u32 % 3) } else { 0 },
        })
        .collect()
}

pub fn ledger() -> Vec<LedgerRow> {
    let mut r = Rng::new(11);
    (0..N_LEDGER)
        .map(|i| LedgerRow {
            exp: i as u32 + 1,
            parent: if i == 0 { 0 } else { r.below(i as u64) as u32 + 1 },
            idea: {
                let n = 3 + r.below(4) as usize;
                sentence(&mut r, n).replace('`', "").replace("**", "")
            },
            cv: 0.80 + r.f() * 0.1,
            lb: if r.below(4) == 0 { Some(0.79 + r.f() * 0.1) } else { None },
            gain: (r.f() - 0.4) * 0.01,
            status: r.pick(&["champion", "kept", "dropped", "audit", "running"]),
            mins: 2 + r.below(90) as u32,
        })
        .collect()
}
