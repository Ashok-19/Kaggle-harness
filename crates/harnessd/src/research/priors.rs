//! The priors library (docs/research/02-how-top3-is-won.md "Priors library") by domain, and the
//! cross-competition L3 priors (`global/priors/<domain>.jsonl`), written only after a competition
//! closes, as a diff the user approves. L3 rows hold text about techniques only, never data.

use crate::model::{Comp, ScorerType};
use crate::paths::Ws;
use anyhow::Result;
use serde::{Deserialize, Serialize};

pub const DOMAINS: &[&str] = &["tabular", "llm", "vision", "timeseries", "science", "optimization", "rl"];

/// Recurring winning techniques by domain (research report 02, verified podium writeups).
pub fn library(domain: &str) -> &'static str {
    match domain {
        "tabular" => "original/external dataset appended; numeric features also as categorical; target reframing (predict a total then map, residual/ratio targets); repeated-seed grouped CV; GBDT+NN diversity; hill climbing or ridge stacking over OOF; nested-fold target encoding; feature search at GPU speed; pseudo-labeling with filtering; relative-to-group features (per-patient z-score); test-time online updates; reading the host's tooling or data generator for features (UM MCTS 1st, T549801).",
        "llm" => "distill from the strongest teacher with answer verification; synthetic problems with solver-written traces; tool-integrated reasoning with majority/weighted voting; early-stop and speculative decoding for the time budget; quantization (FP8, AWQ, W4KV8) for T4/L4; DPO or merging to shorten outputs; test-time training on the test file's labeled examples (Jigsaw 1st, T613305); prefix-sharing classification head instead of generation (MAP 1st, T612268); R-Drop; LLM-generated data for rare labels.",
        "vision" => "pretrained backbones (DINOv3, EVA02, Perch v2 for audio); multi-iteration noisy-student with soft labels and a power transform on pseudo-labels (BirdCLEF 1st, T583577); embedding distillation from a larger model; coarse-to-fine localization then classify (nnU-Net); two-stage coordinates then severity (RSNA lumbar); overlap/TTA smoothing; topological post-processing; taxon or class specialists.",
        "timeseries" => "per-lab/per-subject normalization and balancing post-processing (CMI Detect 1st, T603611); handcrafted IMU diffs plus CNN-GRU; per-class thresholds on pooled OOF; frame-rate and ID-swap cleaning; a holdout of the last stretch matched to the test span (Optiver 1st, T487446); online learning during inference.",
        "science" => "classical physics as refinement (full-waveform inversion, Waveform 2nd, T587950); forward-modeled synthetic data; template-based modeling (Stanford RNA 3D 1st, T609774); lab-literature ensembles (CAFA 6 1st); pretraining on synthetic labels; reshaping signals into images for a ViT.",
        "optimization" => "iterated local search with k-opt and kicks (Santa 2024 2nd, T560533); genetic algorithm plus relaxation and symmetry; translating public SA code to C++/Rust; hand-written verifiers; GPU-parallel relaxation; cluster decomposition with short move sequences.",
        "rl" => "simulator rewrite in Rust or C++; PPO self-play at scale; small action spaces; parity tests against replays; multi-agent prompt evolution with human mentorship.",
        _ => "",
    }
}

/// Metrics advice that applies to every domain.
pub const METRICS_PRIOR: &str = "inspect the metric code for tokenizer/format quirks (Prompt Recovery 1st, T494343); use pooled-OOF thresholds; avoid public-LB-only tuning unless the split is random.";

/// Domain of a competition: the user's override, else rules from the contract text.
pub fn domain_of(comp: &Comp, override_: Option<&str>) -> &'static str {
    if let Some(o) = override_ {
        if let Some(d) = DOMAINS.iter().find(|d| **d == o) {
            return d;
        }
    }
    if comp.scorer == ScorerType::ExactObjective {
        return "optimization";
    }
    if comp.scorer == ScorerType::Simulator {
        return "rl";
    }
    let t = format!("{} {} {} {}", comp.competition, comp.target, comp.metric, comp.train_file).to_lowercase();
    let has = |ws: &[&str]| ws.iter().any(|w| t.contains(w));
    if has(&["llm", "language model", "reasoning", "text", "essay", "nlp", "math", "translation", "prompt"]) {
        "llm"
    } else if has(&["image", "audio", "bird", "segmentation", "detection", "x-ray", "mri", "ct scan", "video", "medical"]) {
        "vision"
    } else if has(&["time series", "timeseries", "forecast", "sensor", "imu", "eeg", "ecg"]) {
        "timeseries"
    } else if has(&["protein", "molecule", "chemistry", "rna", "physics", "seismic", "climate", "biology"]) {
        "science"
    } else {
        "tabular"
    }
}

/// One L3 prior row.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Prior {
    pub technique: String,
    pub conditions: String,
    /// Kaggle topic ids where it decided a podium.
    #[serde(default)]
    pub podium_topics: Vec<u64>,
    /// Our measured Δ, when we tested it (exp id kept out: competition data stays local).
    #[serde(default)]
    pub our_delta: Option<f64>,
    pub ts: chrono::DateTime<chrono::Utc>,
}

pub fn priors_path(global: &std::path::Path, domain: &str) -> std::path::PathBuf {
    global.join("priors").join(format!("{domain}.jsonl"))
}

pub fn l3(global: &std::path::Path, domain: &str) -> Vec<Prior> {
    crate::store::read_jsonl(&priors_path(global, domain)).unwrap_or_default()
}

/// Refuse prior text that carries competition data: column names, the slug, ids or long numbers.
pub fn check_prior_text(ws: &Ws, comp: &Comp, text: &str) -> Result<(), String> {
    let low = text.to_lowercase();
    let named = |n: &str| n.len() >= 3 && low.contains(&n.to_lowercase());
    if named(&comp.competition) || named(&ws.slug) {
        return Err("a prior must not name the competition: technique text only".into());
    }
    let mut cols: Vec<String> = comp.target_cols.iter().chain(std::iter::once(&comp.id_col)).map(|c| c.to_lowercase()).collect();
    if let Ok(v) = crate::store::load_json::<serde_json::Value>(&ws.split_dir().join("profile.json")) {
        if let Some(cs) = v.get("columns").and_then(|c| c.as_object()) {
            cols.extend(cs.keys().map(|k| k.to_lowercase()));
        } else if let Some(cs) = v.get("columns").and_then(|c| c.as_array()) {
            cols.extend(cs.iter().filter_map(|c| c.get("name").and_then(|n| n.as_str()).or(c.as_str())).map(|k| k.to_lowercase()));
        }
    }
    let words: Vec<String> = low.split(|c: char| !c.is_alphanumeric() && c != '_').map(String::from).collect();
    if let Some(c) = cols.iter().find(|c| c.len() >= 3 && words.contains(c)) {
        return Err(format!("a prior must not carry competition data (it names the column '{c}')"));
    }
    if text.split(|c: char| !c.is_ascii_digit()).any(|d| d.len() >= 7) {
        return Err("a prior must not carry ids or long numbers".into());
    }
    Ok(())
}

/// Onboarding text: the library block for the domain, metrics advice, and approved L3 priors.
pub fn onboarding_block(global: &std::path::Path, domain: &str) -> String {
    let mut s = format!("PRIORS LIBRARY ({domain}; from verified podium writeups 2024-2026):\n- {}\n- metrics: {METRICS_PRIOR}\n", library(domain));
    let rows = l3(global, domain);
    if !rows.is_empty() {
        s.push_str("L3 PRIORS (from our past competitions, user-approved):\n");
        for p in rows.iter().rev().take(10) {
            s.push_str(&format!(
                "- {} | when: {}{}{}\n",
                super::guards::cut(&p.technique, 120),
                super::guards::cut(&p.conditions, 120),
                if p.podium_topics.is_empty() { String::new() } else { format!(" | podium topics {}", p.podium_topics.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(", ")) },
                p.our_delta.map(|d| format!(" | our Δ {d:+.5}")).unwrap_or_default()
            ));
        }
    }
    s.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_and_library() {
        let mut c = crate::research::test_comp();
        assert_eq!(domain_of(&c, None), "tabular");
        c.target = "Fine-tune an LLM for math reasoning".into();
        assert_eq!(domain_of(&c, None), "llm");
        assert_eq!(domain_of(&c, Some("vision")), "vision");
        assert_eq!(domain_of(&c, Some("bogus")), "llm");
        for d in DOMAINS {
            assert!(!library(d).is_empty(), "{d}");
        }
    }

    #[test]
    fn prior_text_never_carries_competition_data() {
        let (_d, ws) = crate::facts::tests::tmp_ws();
        let c = crate::research::test_comp();
        assert!(check_prior_text(&ws, &c, "pseudo-label the unlabeled rows with a confidence filter").is_ok());
        assert!(check_prior_text(&ws, &c, &format!("on {} use x", c.competition)).is_err());
        assert!(check_prior_text(&ws, &c, &format!("encode {} as a category", c.target_cols[0])).is_err());
        assert!(check_prior_text(&ws, &c, "rows 1234567 were leaked").is_err());
    }
}
