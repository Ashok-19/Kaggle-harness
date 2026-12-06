//! Harness-computed model families (docs/m1-s3.md "Families are computed by the harness").
//!
//! Family = model bucket + representation hash, from the solution's AST (python3 `ast`, never
//! executed):
//! - **bucket** from imports and constructor/train calls: `gbdt` (LightGBM, XGBoost, CatBoost,
//!   sklearn tree ensembles), `nn-tabular`, `nn-sequence` (sequence models and CNNs), `linear`,
//!   `knn`, `rule` (no learned model) or `other`. With several, the most-called one wins
//!   (ties: gbdt > nn-sequence > nn-tabular > linear > knn > other).
//! - **representation**: engineered column names (string keys assigned as columns, `assign(...)`
//!   keywords, f-string patterns) plus the target / loss transform (`objective=`/`loss=`-style
//!   string kwargs, log1p/sqrt/Box-Cox/quantile transforms of the target). Hashed (8 hex) for
//!   the label `bucket/rephash` recorded in the card and the ledger.
//!
//! Family *equality* for quotas and the trap (`same_family`): same bucket, same transforms, and
//! engineered-column Jaccard ≥ `REP_JACCARD`. An exact hash would make every one-feature tweak a
//! "new family" and void the exploration quota.
//!
//! The strategist's `family` label is only a dispatch hint (`label_bucket`, `claims_different`).
//! A run labelled "different" that has the champion's bucket and holdout-prediction correlation
//! ≥ `MISLABEL_CORR` is relabelled into the champion's family; after `MISLABEL_LIMIT` mislabels the
//! daemon ignores strategist labels for dispatch (state.ignore_family_labels).

use crate::model::*;
use crate::paths::Ws;
use crate::store;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

pub const REP_JACCARD: f64 = 0.5;
pub const MISLABEL_CORR: f64 = 0.97;
pub const MISLABEL_LIMIT: u32 = 2;
/// N1: an off-family run counts toward the exploration quota only when its holdout residuals
/// correlate below this with the champion's (a relabelled pipeline that errs the same way is
/// not diversity; `MISLABEL_CORR` already treats >= 0.97 on raw predictions as one family).
pub const QUOTA_RESID_CORR: f64 = 0.95;

pub const BUCKETS: &[&str] = &["gbdt", "nn-sequence", "nn-tabular", "linear", "knn", "other", "rule"];

const FAMILY_PY: &str = r#"
import ast, json, sys
src = open(sys.argv[1], encoding="utf-8", errors="replace").read()
try:
    tree = ast.parse(src)
except SyntaxError as e:
    print(json.dumps({"error": "syntax error line %s" % e.lineno})); sys.exit(0)
imp = {}
for n in ast.walk(tree):
    if isinstance(n, ast.Import):
        for a in n.names:
            imp[a.asname or a.name.split(".")[0]] = a.name if a.asname else a.name.split(".")[0]
    elif isinstance(n, ast.ImportFrom):
        for a in n.names:
            imp[a.asname or a.name] = (n.module or "") + "." + a.name
GBDT_MOD = ("lightgbm", "xgboost", "catboost")
NN_MOD = ("torch", "tensorflow", "keras", "jax", "flax", "pytorch_lightning", "lightning", "fastai", "timm", "transformers", "pytorch_tabnet")
SEQ_NAMES = ("Conv1d", "Conv2d", "Conv3d", "Conv1D", "Conv2D", "Conv3D", "LSTM", "GRU", "RNN", "Transformer", "TransformerEncoder",
             "TransformerEncoderLayer", "MultiheadAttention", "MultiHeadAttention", "Bidirectional", "AutoModel", "AutoModelForSequenceClassification",
             "create_model", "resnet18", "resnet34", "resnet50", "efficientnet_b0", "Embedding1D", "TemporalConvNet")
TREE_SK = ("GradientBoosting", "HistGradientBoosting", "RandomForest", "ExtraTrees", "DecisionTree", "AdaBoost")
LIN_SK = ("LogisticRegression", "LinearRegression", "Ridge", "RidgeClassifier", "Lasso", "ElasticNet", "SGDClassifier", "SGDRegressor",
          "LinearSVC", "LinearSVR", "BayesianRidge", "HuberRegressor", "Perceptron", "PassiveAggressive", "Lars", "OLS", "Logit", "GLM", "QuantileRegressor", "PoissonRegressor", "TweedieRegressor")
KNN_SK = ("KNeighbors", "NearestNeighbors", "RadiusNeighbors", "IndexFlatL2", "IndexFlatIP")
OTHER_SK = ("GaussianNB", "MultinomialNB", "BernoulliNB", "GaussianProcess", "SVC", "SVR", "NuSVC", "NuSVR", "IsolationForest", "LinearDiscriminantAnalysis", "QuadraticDiscriminantAnalysis")
def dotted(f):
    parts = []
    while isinstance(f, ast.Attribute):
        parts.append(f.attr); f = f.value
    if isinstance(f, ast.Name):
        parts.append(f.id)
    return list(reversed(parts))
counts = {}
models = []
def add(b, name):
    counts[b] = counts.get(b, 0) + 1; models.append(name)
for n in ast.walk(tree):
    if not isinstance(n, ast.Call): continue
    d = dotted(n.func)
    if not d: continue
    root = imp.get(d[0], d[0])
    full = ".".join([root] + d[1:])
    last = d[-1]
    mod = full.split(".")[0]
    if mod in GBDT_MOD and (last[:1].isupper() or last in ("train", "cv")):
        add("gbdt", full)
    elif mod in NN_MOD:
        if any(last.startswith(s) for s in SEQ_NAMES): add("nn-sequence", full)
        elif last in ("Linear", "Dense", "Sequential", "Model", "TabNetClassifier", "TabNetRegressor", "MLP"): add("nn-tabular", full)
    elif last.startswith("MLP"): add("nn-tabular", full)
    elif any(last.startswith(s) for s in TREE_SK): add("gbdt", full)
    elif any(last.startswith(s) for s in LIN_SK): add("linear", full)
    elif any(last.startswith(s) for s in KNN_SK): add("knn", full)
    elif any(last == s or last.startswith(s + "Classifier") or last.startswith(s + "Regressor") for s in OTHER_SK): add("other", full)
# If an NN library builds sequence layers anywhere, a model with Linear heads is still sequence.
if counts.get("nn-sequence") and counts.get("nn-tabular"):
    counts["nn-sequence"] += counts.pop("nn-tabular")
cols, trans = set(), set()
def const_str(x):
    return x.value if isinstance(x, ast.Constant) and isinstance(x.value, str) else None
def fpattern(x):
    if isinstance(x, ast.JoinedStr):
        return "".join(v.value if isinstance(v, ast.Constant) else "{}" for v in x.values)
    return None
def target_like(node):
    s = ast.dump(node)
    return "TARGET" in s or "'y'" in s or "'target'" in s or "'label'" in s or "id='y'" in s or "id='target'" in s
TRANSFORM_CALLS = ("log1p", "expm1", "log", "sqrt", "boxcox", "yeojohnson", "PowerTransformer", "QuantileTransformer", "TransformedTargetRegressor", "rankdata", "arcsinh")
LOSS_KW = ("objective", "loss", "loss_function", "criterion", "eval_metric", "metric", "loss_fn")
for n in ast.walk(tree):
    if isinstance(n, (ast.Assign, ast.AugAssign, ast.AnnAssign)):
        targets = n.targets if isinstance(n, ast.Assign) else [n.target]
        for t in targets:
            for tt in (t.elts if isinstance(t, (ast.Tuple, ast.List)) else [t]):
                if isinstance(tt, ast.Subscript):
                    k = tt.slice
                    c = const_str(k) or fpattern(k)
                    if c: cols.add(c)
                    elif isinstance(k, (ast.List, ast.Tuple)):
                        for e in k.elts:
                            c = const_str(e) or fpattern(e)
                            if c: cols.add(c)
    elif isinstance(n, ast.Call):
        d = dotted(n.func)
        last = d[-1] if d else ""
        if last == "assign":
            for kw in n.keywords:
                if kw.arg: cols.add(kw.arg)
        for kw in n.keywords:
            if kw.arg in LOSS_KW:
                c = const_str(kw.value)
                if c: trans.add("%s=%s" % (kw.arg, c))
                elif isinstance(kw.value, ast.Call):
                    dd = dotted(kw.value.func)
                    if dd: trans.add("%s=%s" % (kw.arg, dd[-1]))
        if last in TRANSFORM_CALLS and any(target_like(a) for a in n.args):
            trans.add(last)
        if last in ("PowerTransformer", "QuantileTransformer", "TransformedTargetRegressor"):
            trans.add(last)
    elif isinstance(n, ast.Dict):
        for k, v in zip(n.keys, n.values):
            kk = const_str(k) if k is not None else None
            if kk in LOSS_KW:
                c = const_str(v)
                if c: trans.add("%s=%s" % (kk, c))
# Estimator keyword literals (drift check: did a run change the model, or only refactor?).
def lit(x):
    if isinstance(x, ast.Constant) and isinstance(x.value, (int, float, str, bool)) or (isinstance(x, ast.Constant) and x.value is None):
        return repr(x.value)
    if isinstance(x, ast.UnaryOp) and isinstance(x.op, ast.USub) and isinstance(x.operand, ast.Constant):
        return "-" + repr(x.operand.value)
    return None
dicts = {}
for n in ast.walk(tree):
    if isinstance(n, ast.Assign) and isinstance(n.value, ast.Dict):
        for t in n.targets:
            if isinstance(t, ast.Name):
                dicts[t.id] = n.value
def dict_kw(est, d, out):
    for k, v in zip(d.keys, d.values):
        kk = const_str(k) if k is not None else None
        lv = lit(v)
        if kk and lv is not None: out.add("%s.%s=%s" % (est, kk, lv))
kwargs = set()
for n in ast.walk(tree):
    if not isinstance(n, ast.Call): continue
    d = dotted(n.func)
    if not d: continue
    last = d[-1]
    root = imp.get(d[0], d[0]).split(".")[0]
    est_call = (last.endswith("Classifier") or last.endswith("Regressor") or last.startswith("CatBoost") or last.startswith("MLP")
                or (last == "train" and root in ("lightgbm", "xgboost")) or any(last.startswith(x) for x in TREE_SK + LIN_SK + KNN_SK + OTHER_SK))
    if not est_call: continue
    est = last if last != "train" else root + ".train"
    for kw in n.keywords:
        if kw.arg is None:
            if isinstance(kw.value, ast.Dict): dict_kw(est, kw.value, kwargs)
            elif isinstance(kw.value, ast.Name) and kw.value.id in dicts: dict_kw(est, dicts[kw.value.id], kwargs)
            continue
        lv = lit(kw.value)
        if lv is not None: kwargs.add("%s.%s=%s" % (est, kw.arg, lv))
        elif kw.arg == "params" and isinstance(kw.value, ast.Dict): dict_kw(est, kw.value, kwargs)
        elif kw.arg == "params" and isinstance(kw.value, ast.Name) and kw.value.id in dicts: dict_kw(est, dicts[kw.value.id], kwargs)
    if last == "train" and n.args:
        a0 = n.args[0]
        if isinstance(a0, ast.Dict): dict_kw(est, a0, kwargs)
        elif isinstance(a0, ast.Name) and a0.id in dicts: dict_kw(est, dicts[a0.id], kwargs)
print(json.dumps({"counts": counts, "models": sorted(set(models))[:20], "columns": sorted(cols)[:200], "transforms": sorted(trans)[:20], "model_kwargs": sorted(kwargs)[:80]}))
"#;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FamilyInfo {
    pub bucket: String,
    pub rep_hash: String,
    pub columns: Vec<String>,
    pub transforms: Vec<String>,
    #[serde(default)]
    pub models: Vec<String>,
}

impl FamilyInfo {
    pub fn label(&self) -> String {
        format!("{}/{}", self.bucket, self.rep_hash)
    }
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default)]
    counts: BTreeMap<String, u32>,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    columns: Vec<String>,
    #[serde(default)]
    transforms: Vec<String>,
    #[serde(default)]
    model_kwargs: Vec<String>,
    #[serde(default)]
    error: Option<String>,
}

/// Primary bucket from call counts. Pure.
pub fn primary_bucket(counts: &BTreeMap<String, u32>) -> String {
    let mut best: Option<(&str, u32)> = None;
    for b in BUCKETS {
        let c = counts.get(*b).copied().unwrap_or(0);
        if c > 0 && best.map(|x| c > x.1).unwrap_or(true) {
            best = Some((b, c));
        }
    }
    best.map(|b| b.0.to_string()).unwrap_or_else(|| "rule".into())
}

/// Representation hash: 8 hex of sha256(sorted columns | sorted transforms). Pure.
pub fn rep_hash(columns: &[String], transforms: &[String]) -> String {
    let mut c: Vec<&String> = columns.iter().collect();
    c.sort();
    c.dedup();
    let mut t: Vec<&String> = transforms.iter().collect();
    t.sort();
    t.dedup();
    let s = format!("{}|{}", c.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(","), t.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(","));
    store::sha256_hex(s.as_bytes())[..8].to_string()
}

/// Compute the family of a solution file.
#[allow(dead_code)]
pub fn compute(solution: &Path) -> Result<FamilyInfo> {
    compute_full(solution).map(|x| x.0)
}

/// The family of a solution file and its estimator keyword literals (`Est.kw=value`, sorted).
pub fn compute_full(solution: &Path) -> Result<(FamilyInfo, Vec<String>)> {
    let t0 = std::time::Instant::now();
    let out = crate::limits::job_command(crate::limits::JobClass::Ast, "python3", &["-I".into(), "-c".into(), FAMILY_PY.into(), solution.to_string_lossy().into()])?.output().context("run python3 for family analysis")?;
    crate::limits::check_job(crate::limits::JobClass::Ast, "family analysis", &out.status, t0.elapsed())?;
    if !out.status.success() {
        bail!("family analysis failed: {}", store::tail(&String::from_utf8_lossy(&out.stderr), 400));
    }
    let r: Raw = serde_json::from_slice(&out.stdout).context("family analysis output")?;
    if let Some(e) = r.error {
        bail!("family analysis: {e}");
    }
    let bucket = primary_bucket(&r.counts);
    Ok((FamilyInfo { rep_hash: rep_hash(&r.columns, &r.transforms), bucket, columns: r.columns, transforms: r.transforms, models: r.models }, r.model_kwargs))
}

/// Family equality for quotas, the trap and acceptance tightening. Pure.
pub fn same_family(a: &FamilyInfo, b: &FamilyInfo) -> bool {
    if a.bucket != b.bucket {
        return false;
    }
    let ta: HashSet<&String> = a.transforms.iter().collect();
    let tb: HashSet<&String> = b.transforms.iter().collect();
    if ta != tb {
        return false;
    }
    let ca: HashSet<&String> = a.columns.iter().collect();
    let cb: HashSet<&String> = b.columns.iter().collect();
    if ca.is_empty() && cb.is_empty() {
        return true;
    }
    let inter = ca.intersection(&cb).count() as f64;
    let uni = ca.union(&cb).count() as f64;
    inter / uni >= REP_JACCARD
}

pub fn info_of(a: &ExpAnalysis) -> Option<FamilyInfo> {
    let bucket = a.bucket.clone()?;
    Some(FamilyInfo {
        rep_hash: rep_hash(&a.columns, &a.transforms),
        bucket,
        columns: a.columns.clone(),
        transforms: a.transforms.clone(),
        models: vec![],
    })
}

/// Does a full run count toward the exploration quota? Its computed family must differ from
/// the champion its residuals were compared with (`recorded`, from `resid_vs`; `current` when
/// none was recorded or it has no analysis), and its residual correlation with that champion must
/// be below `QUOTA_RESID_CORR` (runs analysed before residuals were recorded: family only). Pure.
pub fn quota_diverse(a: &ExpAnalysis, recorded: Option<&FamilyInfo>, current: &FamilyInfo) -> bool {
    let Some(f) = info_of(a).filter(|_| a.full_run) else { return false };
    !same_family(&f, recorded.unwrap_or(current)) && a.resid_corr.map(|c| c < QUOTA_RESID_CORR).unwrap_or(true)
}

/// Bucket named by a free-text label or idea text (keyword match). Pure.
pub fn label_bucket(label: &str) -> Option<&'static str> {
    let l = label.to_lowercase();
    let has = |ws: &[&str]| ws.iter().any(|w| l.contains(w));
    if let Some(b) = BUCKETS.iter().find(|b| l.split(|c: char| !(c.is_alphanumeric() || c == '-')).any(|t| t == **b)) {
        return Some(b);
    }
    if has(&["lstm", "gru", "rnn", "transformer", "cnn", "conv", "bert", "attention", "sequence model", "resnet", "efficientnet", "wavenet", "1d-cnn"]) {
        return Some("nn-sequence");
    }
    if has(&["mlp", "neural", "tabnet", "deep learning", " nn", "nn ", "dnn", "autoencoder"]) {
        return Some("nn-tabular");
    }
    if has(&["lightgbm", "lgbm", "xgboost", "xgb", "catboost", "gradient boost", "boosted tree", "random forest", "extra trees", "gbm", "gbdt", "tree ensemble", "decision tree"]) {
        return Some("gbdt");
    }
    if has(&["logistic", "linear", "ridge", "lasso", "elastic net", "elasticnet", "glm", "svm"]) {
        return Some("linear");
    }
    if has(&["knn", "nearest neighbo", "k-nn", "faiss"]) {
        return Some("knn");
    }
    if has(&["rule-based", "heuristic", "rule based", "hand-crafted rule"]) {
        return Some("rule");
    }
    None
}

fn norm_label(s: &str) -> String {
    s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Does a strategist label claim a family different from the champion's? Pure.
pub fn claims_different(label: Option<&str>, champ_bucket: &str, champ_label: Option<&str>) -> bool {
    let Some(l) = label.filter(|l| !l.trim().is_empty()) else { return false };
    match label_bucket(l) {
        Some(b) => b != champ_bucket,
        None => champ_label.map(|c| norm_label(c) != norm_label(l)).unwrap_or(false),
    }
}

/// Mislabel: claimed different, but the champion's bucket and highly correlated predictions. Pure.
pub fn is_mislabel(claimed_different: bool, cand_bucket: &str, champ_bucket: &str, corr: Option<f64>) -> bool {
    claimed_different && cand_bucket == champ_bucket && corr.map(|c| c >= MISLABEL_CORR).unwrap_or(false)
}

// ---------- analysis.jsonl ----------

pub fn analysis_path(ws: &Ws) -> PathBuf {
    ws.root.join("analysis.jsonl")
}

/// Latest analysis row per exp, in first-appearance order.
pub fn analyses(ws: &Ws) -> Result<Vec<ExpAnalysis>> {
    let rows: Vec<ExpAnalysis> = store::read_jsonl(&analysis_path(ws))?;
    let mut order: Vec<String> = vec![];
    let mut m: std::collections::HashMap<String, ExpAnalysis> = Default::default();
    for r in rows {
        if !m.contains_key(&r.exp) {
            order.push(r.exp.clone());
        }
        m.insert(r.exp.clone(), r);
    }
    Ok(order.into_iter().filter_map(|e| m.remove(&e)).collect())
}

pub fn analysis_of(ws: &Ws, exp: &str) -> Result<Option<ExpAnalysis>> {
    Ok(analyses(ws)?.into_iter().find(|a| a.exp == exp))
}

pub fn record(ws: &Ws, a: &ExpAnalysis) -> Result<()> {
    store::append_jsonl(&analysis_path(ws), a)
}

/// Promotion attempts in the current champion family: the trailing streak of scored candidates
/// compared against a champion of `champ_bucket` that were themselves in its family. Pure.
pub fn attempts_in_family(records: &[ExpAnalysis], champ_bucket: &str) -> u32 {
    let mut n = 0;
    for r in records.iter().rev() {
        if r.champ_bucket.as_deref() != Some(champ_bucket) {
            break;
        }
        if r.full_run && r.in_champion_family {
            n += 1;
        }
    }
    n
}

/// The ablation-first idea for a new family champion.
pub fn ablation_idea(exp: &str, family: &str) -> IdeaDraft {
    IdeaDraft {
        text: format!("leave-one-out ablation of the top 3 components of {exp}"),
        mechanism: format!(
            "{exp} is a new family champion: before tuning it, measure which of its components (feature groups, \
             preprocessing, model settings, post-processing) carry the gain, so effort goes where the gain is"
        ),
        test: "re-run the champion with each of its 3 most important components removed in turn (about 3 CPU kernels); \
               report the holdout drop per component; a drop within noise marks that component as dead weight"
            .into(),
        family: Some(family.to_string()),
        parent: Some(exp.to_string()),
        priority: Some(1),
        refs: vec![exp.to_string()],
        research: None,
        runtime_h: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fam(code: &str) -> FamilyInfo {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("solution.py");
        std::fs::write(&p, code).unwrap();
        compute(&p).unwrap()
    }

    #[test]
    fn buckets_on_sample_solutions() {
        let f = fam("import lightgbm as lgb\nimport numpy as np\ndef fit(train, unlabeled):\n    train['ratio'] = train['a'] / train['b']\n    m = lgb.LGBMClassifier(objective='binary', n_estimators=500)\n    return m.fit(train.drop(columns=['y']), train['y'])\ndef predict(m, X):\n    X['ratio'] = X['a'] / X['b']\n    return m.predict(X)\n");
        assert_eq!(f.bucket, "gbdt");
        assert_eq!(f.columns, vec!["ratio"]);
        assert_eq!(f.transforms, vec!["objective=binary"]);
        assert_eq!(f.label(), format!("gbdt/{}", f.rep_hash));
        let f = fam("from sklearn.linear_model import LogisticRegression\nimport numpy as np\ndef fit(train, unlabeled):\n    out = train.assign(logfare=np.log1p(train['Fare']))\n    return LogisticRegression(C=0.3).fit(out, train['y'])\ndef predict(m, X):\n    return m.predict(X)\n");
        assert_eq!(f.bucket, "linear");
        assert_eq!(f.columns, vec!["logfare"]);
        let f = fam("import torch\nimport torch.nn as nn\nclass Net(nn.Module):\n    def __init__(self):\n        super().__init__()\n        self.a = nn.Linear(10, 32)\n        self.b = nn.Linear(32, 1)\ndef fit(train, unlabeled):\n    return Net()\ndef predict(m, X):\n    return X\n");
        assert_eq!(f.bucket, "nn-tabular");
        let f = fam("import torch.nn as nn\nclass Net(nn.Module):\n    def __init__(self):\n        super().__init__()\n        self.c = nn.Conv1d(4, 16, 3)\n        self.r = nn.LSTM(16, 32)\n        self.h = nn.Linear(32, 1)\ndef fit(train, unlabeled):\n    return Net()\ndef predict(m, X):\n    return X\n");
        assert_eq!(f.bucket, "nn-sequence");
        let f = fam("from sklearn.neighbors import KNeighborsClassifier\ndef fit(train, unlabeled):\n    return KNeighborsClassifier(15).fit(train[['a']], train['y'])\ndef predict(m, X):\n    return m.predict(X[['a']])\n");
        assert_eq!(f.bucket, "knn");
        let f = fam("def fit(train, unlabeled):\n    return None\ndef predict(m, X):\n    return (X['Sex'] == 'female').astype(int)\n");
        assert_eq!(f.bucket, "rule");
        let f = fam("from sklearn.ensemble import RandomForestClassifier, HistGradientBoostingRegressor\nimport numpy as np\nimport hk\ndef fit(train, unlabeled):\n    y = np.log1p(train[hk.TARGET_COLS[0]])\n    return HistGradientBoostingRegressor().fit(train, y)\ndef predict(m, X):\n    return np.expm1(m.predict(X))\n");
        assert_eq!(f.bucket, "gbdt");
        assert_eq!(f.transforms, vec!["log1p"]);
        let f = fam("from sklearn.naive_bayes import GaussianNB\ndef fit(t, u):\n    return GaussianNB().fit(t, t['y'])\ndef predict(m, X):\n    return m.predict(X)\n");
        assert_eq!(f.bucket, "other");
        // Stacking: the most-used model type wins.
        let mut c = BTreeMap::new();
        c.insert("linear".to_string(), 1);
        c.insert("gbdt".to_string(), 3);
        assert_eq!(primary_bucket(&c), "gbdt");
        c.insert("linear".to_string(), 3);
        assert_eq!(primary_bucket(&c), "gbdt", "ties go to the earlier bucket");
    }

    #[test]
    fn model_kwargs_are_extracted() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("solution.py");
        std::fs::write(&p, "import lightgbm as lgb\nfrom sklearn.linear_model import LogisticRegression\nP = {'num_leaves': 63, 'objective': 'binary'}\ndef fit(train, u):\n    m = lgb.LGBMClassifier(n_estimators=500, reg_alpha=-1.0, **{'max_depth': 6})\n    b = lgb.train(P, None, num_boost_round=100)\n    c = LogisticRegression(C=0.3, penalty=None)\n    return m\ndef predict(m, X):\n    return m.predict(X)\n").unwrap();
        let (f, kw) = compute_full(&p).unwrap();
        assert_eq!(f.bucket, "gbdt");
        for want in ["LGBMClassifier.n_estimators=500", "LGBMClassifier.reg_alpha=-1.0", "LGBMClassifier.max_depth=6", "lightgbm.train.num_leaves=63", "lightgbm.train.num_boost_round=100", "LogisticRegression.C=0.3", "LogisticRegression.penalty=None"] {
            assert!(kw.iter().any(|k| k == want), "missing {want}: {kw:?}");
        }
    }

    #[test]
    fn quota_diverse_needs_low_residual_correlation() {
        let champ = FamilyInfo { bucket: "gbdt".into(), columns: vec!["a".into()], ..Default::default() };
        let a = |r: Option<f64>| ExpAnalysis { bucket: Some("linear".into()), full_run: true, resid_corr: r, ..Default::default() };
        assert!(quota_diverse(&a(Some(0.5)), None, &champ));
        assert!(!quota_diverse(&a(Some(0.95)), None, &champ));
        assert!(quota_diverse(&a(None), None, &champ), "analysed before residuals: family only");
        assert!(!quota_diverse(&ExpAnalysis { full_run: false, ..a(Some(0.1)) }, None, &champ));
    }

    #[test]
    fn family_equality_and_hash() {
        let a = FamilyInfo { bucket: "gbdt".into(), rep_hash: String::new(), columns: vec!["a".into(), "b".into(), "c".into()], transforms: vec![], models: vec![] };
        let mut b = a.clone();
        b.columns.push("d".into()); // one new feature: same family
        assert!(same_family(&a, &b));
        assert_ne!(rep_hash(&a.columns, &a.transforms), rep_hash(&b.columns, &b.transforms));
        assert_eq!(rep_hash(&["b".into(), "a".into()], &[]), rep_hash(&["a".into(), "b".into()], &[]));
        let mut c = a.clone();
        c.columns = vec!["x".into(), "y".into(), "z".into()]; // new representation
        assert!(!same_family(&a, &c));
        let mut d = a.clone();
        d.transforms = vec!["log1p".into()]; // new target transform
        assert!(!same_family(&a, &d));
        let mut e = a.clone();
        e.bucket = "linear".into();
        assert!(!same_family(&a, &e));
    }

    #[test]
    fn mislabel_detection() {
        assert_eq!(label_bucket("LightGBM with target encoding"), Some("gbdt"));
        assert_eq!(label_bucket("1D-CNN over the sequence"), Some("nn-sequence"));
        assert_eq!(label_bucket("nn-tabular"), Some("nn-tabular"));
        assert_eq!(label_bucket("graph features"), None);
        // "xgboost" vs a gbdt champion: not a different family.
        assert!(!claims_different(Some("xgboost"), "gbdt", Some("lightgbm")));
        assert!(claims_different(Some("neural net (MLP)"), "gbdt", None));
        assert!(claims_different(Some("graph features"), "gbdt", Some("tabular gbdt")));
        assert!(!claims_different(None, "gbdt", None));
        // Claimed different, same bucket, predictions 0.98 correlated: mislabel.
        assert!(is_mislabel(true, "gbdt", "gbdt", Some(0.98)));
        assert!(!is_mislabel(true, "gbdt", "gbdt", Some(0.90)), "different enough predictions");
        assert!(!is_mislabel(true, "linear", "gbdt", Some(0.99)), "really a different bucket");
        assert!(!is_mislabel(false, "gbdt", "gbdt", Some(0.99)), "never claimed different");
    }

    #[test]
    fn attempts_streak() {
        let r = |cb: &str, inf: bool| ExpAnalysis { champ_bucket: Some(cb.into()), in_champion_family: inf, full_run: true, ..Default::default() };
        let recs = vec![r("linear", true), r("gbdt", true), r("gbdt", false), r("gbdt", true), r("gbdt", true)];
        assert_eq!(attempts_in_family(&recs, "gbdt"), 3);
        assert_eq!(attempts_in_family(&recs, "linear"), 0);
        let d = ablation_idea("e0007", "gbdt/abcd1234");
        assert!(d.text.contains("e0007") && d.parent.as_deref() == Some("e0007") && d.priority == Some(1));
    }
}
