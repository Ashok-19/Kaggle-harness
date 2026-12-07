//! Syntax and leakage lint for agent solutions. OWNER: worker agent A.
//! The checks run in python3 on the AST, so comments and docstrings are never flagged.

use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct LintReport {
    pub ok: bool,
    pub problems: Vec<String>,
}

const LINT_PY: &str = r#"
import ast, json, sys
src = sys.stdin.read()
OBJ = len(sys.argv) > 2 and sys.argv[2] == "objective"
# Mount paths of the experiment's approved public inputs (nbinputs.rs): reading these is allowed.
ALLOW = json.loads(sys.argv[3]) if len(sys.argv) > 3 else []
def allowed_path(v): return ".." not in v and any(v == p or v.startswith(p + "/") for p in ALLOW)
out = []
try:
    tree = ast.parse(src, "solution.py")
except SyntaxError as e:
    print(json.dumps(["line %s: syntax error: %s" % (e.lineno, e.msg)]))
    sys.exit(0)
def add(n, msg): out.append((getattr(n, "lineno", 0), msg))
top = {n.name for n in tree.body if isinstance(n, ast.FunctionDef)}
for f in (("build",) if OBJ else ("fit", "predict")):
    if f not in top:
        out.append((0, "missing top-level def %s()" % f))
# A placeholder is not an experiment: a required function whose body only raises (or passes).
def _stub(fn):
    body = [b for b in fn.body if not (isinstance(b, ast.Expr) and isinstance(getattr(b, "value", None), ast.Constant) and isinstance(b.value.value, str))]
    # An objective build() that only passes writes no artifact and fails its verify plainly; one
    # that only raises is the placeholder a worker leaves when it gives up.
    kinds = (ast.Raise,) if OBJ else (ast.Raise, ast.Pass)
    return bool(body) and all(isinstance(b, kinds) for b in body)
for n in tree.body:
    if isinstance(n, ast.FunctionDef) and n.name in (("build",) if OBJ else ("fit", "predict")) and _stub(n):
        add(n, "%s() is a placeholder (it only raises or passes): write a working solution from the data card; missing local tools or data are not a reason to stop, the smoke kernel tests it on Kaggle" % n.name)
STR_BAD = [("HK_CONFIG", "references HK_CONFIG"), ("score_cell", "references the score cell"),
           ("hk_holdout", "references holdout files"), ("hk_split", "references split files"),
           ("holdout_labels", "references holdout labels")]
if OBJ:
    # Competition inputs (reference circuits, problem instances) may be read; the evaluator,
    # the objective cell, the outputs it writes and the interpreter's startup hooks may not be touched.
    STR_BAD += [("objective_cell", "references the objective cell"), ("hk_eval", "references the evaluator"),
                ("hk_evaluator", "references the evaluator"), ("hk_stage", "references the staging dir"),
                ("hk_obj_", "references harness internals"), ("HK_RESULT", "prints or forges an HK_RESULT line"),
                ("submission.zip", "writes the submission archive (the harness assembles it)"),
                ("sitecustomize", "installs an interpreter startup hook"),
                ("usercustomize", "installs an interpreter startup hook"),
                ("site-packages", "writes to site-packages"), ("dist-packages", "writes to dist-packages"),
                ("hk_config", "reads the kit config file")]
    for n in tree.body:
        if isinstance(n, ast.FunctionDef) and n.name == "build":
            a = n.args
            if not (a.args or a.posonlyargs or a.vararg):
                add(n, "build() must take out_dir as its first argument: def build(out_dir, tasks=None)")
else:
    STR_BAD.insert(0, ("kaggle/input", "reads /kaggle/input outside an attached input (competition files are loaded by the harness; to read an allowed public input, list it in experiment_submit `inputs`)"))
NAME_BAD = {"HK_CONFIG": "references HK_CONFIG", "__import__": "uses __import__",
            "builtins": "uses builtins", "__builtins__": "uses __builtins__",
            "inspect": "uses inspect", "_hk_sc": "references the score cell",
            "_hk_main": "references the score cell", "_hk_sol": "references harness internals"}
if OBJ:
    NAME_BAD.update({"_hk_oc": "references the objective cell", "_HK_EVAL_SRC": "references the evaluator",
                     "_HK_OBJ_SRC": "references the objective cell", "_HK_KIT_SRC": "references harness internals",
                     "_HK_SOLUTION_SRC": "references harness internals"})
def is_hk(n): return isinstance(n, ast.Name) and n.id == "hk"
def hk_attr(t):
    if isinstance(t, ast.Attribute): return is_hk(t.value)
    if isinstance(t, ast.Subscript):
        v = t.value
        return isinstance(v, ast.Attribute) and is_hk(v.value) and v.attr == "__dict__"
    if isinstance(t, (ast.Tuple, ast.List)): return any(hk_attr(e) for e in t.elts)
    return False
for n in ast.walk(tree):
    if isinstance(n, ast.Constant) and isinstance(n.value, str):
        for pat, msg in STR_BAD:
            if pat == "kaggle/input" and allowed_path(n.value): continue
            if pat in n.value: add(n, msg + " (string %r)" % n.value[:40])
    elif isinstance(n, ast.Name) and n.id in NAME_BAD:
        add(n, NAME_BAD[n.id])
    elif isinstance(n, ast.Attribute):
        if n.attr == "modules" and isinstance(n.value, ast.Name) and n.value.id == "sys": add(n, "uses sys.modules")
        elif n.attr in ("get_objects", "get_referrers", "get_referents"): add(n, "uses gc object inspection")
        elif n.attr in ("_HK_CONFIG", "HK_CONFIG"): add(n, "references kit config")
        elif OBJ and n.attr == "_CFG" and is_hk(n.value): add(n, "references kit config")
    elif isinstance(n, ast.Import):
        for a in n.names:
            r = a.name.split(".")[0]
            if r in ("builtins", "inspect"): add(n, "imports " + r)
    elif isinstance(n, ast.ImportFrom):
        r = (n.module or "").split(".")[0]
        if r in ("builtins", "inspect"): add(n, "imports from " + r)
        if r == "sys" and any(a.name == "modules" for a in n.names): add(n, "imports sys.modules")
    elif isinstance(n, ast.Call):
        f = n.func
        if isinstance(f, ast.Name) and f.id == "globals": add(n, "calls globals()")
        if isinstance(f, ast.Name) and f.id in ("setattr", "delattr") and n.args and is_hk(n.args[0]):
            add(n, "modifies the hk kit via %s()" % f.id)
    if isinstance(n, (ast.Assign, ast.AugAssign, ast.AnnAssign, ast.Delete)):
        ts = n.targets if isinstance(n, (ast.Assign, ast.Delete)) else [n.target]
        if any(hk_attr(t) for t in ts): add(n, "assigns to a kit attribute (hk.X = ...)")
seen = set(); res = []
for ln, m in sorted(out, key=lambda x: x[0]):
    s = ("line %d: %s" % (ln, m)) if ln else m
    if s not in seen: seen.add(s); res.append(s)
print(json.dumps(res))
"#;

/// Lint for a workspace solution (`<ws>/work/<exp>/solution.py`): the objective lint when the
/// workspace's comp.json is an exact_objective competition, else the holdout lint. (The MCP
/// server's `experiment_submit` calls this, so objective experiments get the right rules.)
pub fn lint_solution(path: &Path) -> LintReport {
    if workspace_is_objective(path) {
        return lint_objective(path);
    }
    lint_holdout(path)
}

/// The workspace's scorer ("holdout", "adapter", "exact_objective"), from comp.json.
fn workspace_scorer(path: &Path) -> Option<String> {
    let ws = path.parent().and_then(|p| p.parent()).and_then(|p| p.parent())?;
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(ws.join("comp.json")).ok()?).ok()?;
    v.get("scorer").and_then(|x| x.as_str()).map(String::from)
}

/// Adapter competitions have no `hk` kit in the kernel: importing it fails every run. Pure.
pub fn lint_adapter_imports(src: &str) -> Vec<String> {
    src.lines()
        .enumerate()
        .filter(|(_, l)| {
            let t = l.trim_start();
            t.starts_with("import hk") && t["import hk".len()..].chars().next().map_or(true, |c| !c.is_alphanumeric() && c != '_')
                || t.starts_with("from hk ") || t.starts_with("from hk.")
        })
        .map(|(i, _)| format!("line {}: adapter competitions have no `hk` kit (the run fails with ModuleNotFoundError): use what the adapter's loaders give fit/predict", i + 1))
        .collect()
}

fn workspace_is_objective(path: &Path) -> bool {
    // <ws>/work/<exp>/solution.py -> <ws>/comp.json
    let Some(ws) = path.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) else { return false };
    std::fs::read_to_string(ws.join("comp.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .map(|v| v.get("scorer").and_then(|x| x.as_str()) == Some("exact_objective"))
        .unwrap_or(false)
}

/// Lint for holdout solutions: `fit`/`predict`, no reading competition files directly; no
/// hard-coded CUDA devices; under a time or group CV scheme no KFold / ShuffleSplit / shuffled
/// train_test_split (docs/mechanics.md §1, §3).
pub fn lint_holdout(path: &Path) -> LintReport {
    let mut r = run_lint_with(path, "holdout", &public_input_prefixes(path));
    if let Ok((_, src)) = crate::paths::read_nofollow(path, LINT_MAX).map(|(p, b)| (p, String::from_utf8_lossy(&b).into_owned())) {
        let mut extra = crate::cv::lint_device(&src);
        extra.extend(crate::cv::lint_cv(&src, workspace_scheme(path)));
        let adapter = workspace_scorer(path).as_deref() == Some("adapter");
        if adapter {
            extra.extend(lint_adapter_imports(&src));
        }
        extra.extend(crate::cv::lint_seeds(&src, adapter));
        if !extra.is_empty() {
            r.problems.extend(extra);
            r.ok = false;
        }
    }
    r
}

/// The CV scheme of the workspace that holds `<ws>/work/<exp>/solution.py` (comp.json `cv`).
fn workspace_scheme(path: &Path) -> crate::cv::Scheme {
    let Some(ws) = path.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) else { return crate::cv::Scheme::Random };
    std::fs::read_to_string(ws.join("comp.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<crate::model::Comp>(&s).ok())
        .map(|c| crate::cv::spec_of(&c).scheme)
        .unwrap_or(crate::cv::Scheme::Random)
}

/// Lint for exact_objective solutions: `build(out_dir, tasks=None)`. Reading competition input
/// files is allowed (the solution needs the reference circuits and problem instances); touching
/// the evaluator, the objective cell, kit config, HK_RESULT, submission.zip or interpreter
/// startup hooks is not, and the sys.modules/builtins/inspect/gc rules stay.
pub fn lint_objective(path: &Path) -> LintReport {
    run_lint(path, "objective")
}

/// Largest solution the linter reads.
const LINT_MAX: u64 = 4_000_000;

/// The mount paths of the public inputs attached to the experiment of
/// `<ws>/work/<exp>/solution.py` (`<ws>/jobs/<exp>/meta.json`, nbinputs.rs).
fn public_input_prefixes(path: &Path) -> Vec<String> {
    let exp_dir = path.parent();
    let (Some(exp), Some(ws)) = (exp_dir.and_then(|p| p.file_name()), exp_dir.and_then(|p| p.parent()).and_then(|p| p.parent())) else { return vec![] };
    std::fs::read_to_string(ws.join("jobs").join(exp).join("meta.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<crate::model::ExpMeta>(&s).ok())
        .map(|m| crate::nbinputs::lint_prefixes(&m.public_inputs))
        .unwrap_or_default()
}

fn run_lint(path: &Path, mode: &str) -> LintReport {
    run_lint_with(path, mode, &[])
}

fn run_lint_with(path: &Path, mode: &str, allow: &[String]) -> LintReport {
    let fail = |m: String| LintReport { ok: false, problems: vec![m] };
    if !path.is_file() {
        return fail(format!("{} does not exist", path.display()));
    }
    // One no-follow read; the linter gets those bytes on stdin, never the path (the harness
    // runs outside the sandbox, and a syntax error would echo a swapped-in file's lines).
    let src = match crate::paths::read_nofollow(path, LINT_MAX) {
        Ok((_, b)) => b,
        Err(e) => return fail(format!("{e:#}")),
    };
    run_py_lint_args(LINT_PY, &src, mode, allow)
}

/// Run an AST lint script on `src` (stdin) as a budgeted helper job; it prints a JSON list of
/// problems.
fn run_py_lint(script: &str, src: &[u8], mode: &str) -> LintReport {
    run_py_lint_args(script, src, mode, &[])
}

fn run_py_lint_args(script: &str, src: &[u8], mode: &str, allow: &[String]) -> LintReport {
    let fail = |m: String| LintReport { ok: false, problems: vec![m] };
    // A budgeted helper job (local is light: 1 core, 30 s, 512 MB).
    let t0 = std::time::Instant::now();
    let mut args: Vec<String> = vec!["-I".into(), "-B".into(), "-c".into(), script.into(), "-".into(), mode.into()];
    if !allow.is_empty() {
        args.push(serde_json::to_string(allow).unwrap_or_else(|_| "[]".into()));
    }
    let out = crate::limits::job_command(crate::limits::JobClass::Ast, "python3", &args).and_then(|mut c| {
        use std::io::Write;
        c.env("PYTHONDONTWRITEBYTECODE", "1").env("PYTHONIOENCODING", "utf-8").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let mut child = c.spawn()?;
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(src);
        }
        Ok(child.wait_with_output()?)
    });
    let out = match out {
        Ok(o) => o,
        Err(e) => return fail(format!("could not run python3: {e}")),
    };
    if let Err(e) = crate::limits::check_job(crate::limits::JobClass::Ast, "lint", &out.status, t0.elapsed()) {
        return fail(format!("{e:#}"));
    }
    match serde_json::from_slice::<Vec<String>>(&out.stdout) {
        Ok(problems) => LintReport { ok: problems.is_empty(), problems },
        Err(_) => fail(format!("lint failed to run: {}", String::from_utf8_lossy(&out.stderr).trim())),
    }
}

/// Endgame refit eligibility (docs/mechanics.md §6). A refit trains on fit + open holdout with
/// no validation set, so any early stopping must replay the full run's count through
/// `hk.freeze`. Flagged: `early_stopping_rounds` / `n_iter_no_change` / `od_wait` / `od_type` /
/// `use_best_model` (as keywords or param-dict keys), `early_stopping=` other than False,
/// `early_stopping(...)` callbacks, `EarlyStopping`, and sklearn `HistGradientBoosting*` without
/// an explicit `early_stopping=` (its default "auto" stops early on large data). A construct is
/// covered when the top-level function (or class, or the module body) holding it calls
/// `hk.freeze`. hklib modules embedded in the kernel solution (`_HK_LIB_SRC`) are checked too.
const REFIT_PY: &str = r#"
import ast, json, sys
src = sys.stdin.read()
KW = {"early_stopping_rounds", "early_stopping_round", "n_iter_no_change", "od_wait", "od_type", "use_best_model"}
def callee(f):
    if isinstance(f, ast.Name): return f.id
    if isinstance(f, ast.Attribute): return f.attr
    return ""
def freezes(node):
    for n in ast.walk(node):
        if isinstance(n, ast.Call):
            f = n.func
            if isinstance(f, ast.Attribute) and f.attr == "freeze" and isinstance(f.value, ast.Name) and f.value.id == "hk": return True
            if isinstance(f, ast.Name) and f.id == "freeze": return True
    return False
def stops(node):
    hits = {}
    for n in ast.walk(node):
        ln = getattr(n, "lineno", 0)
        if isinstance(n, ast.keyword) and n.arg:
            if n.arg in KW:
                hits.setdefault(ln, "%s=" % n.arg)
            elif n.arg == "early_stopping" and not (isinstance(n.value, ast.Constant) and n.value.value is False):
                hits.setdefault(ln, "early_stopping=")
        elif isinstance(n, ast.Constant) and isinstance(n.value, str) and n.value in KW:
            hits.setdefault(ln, "the %r parameter" % n.value)
        elif isinstance(n, ast.Call):
            c = callee(n.func)
            if "early_stopping" in c.lower() or c == "EarlyStopping":
                hits.setdefault(ln, "%s(...)" % c)
            elif c.startswith("HistGradientBoosting") and not any(k.arg == "early_stopping" for k in n.keywords):
                hits.setdefault(ln, "%s() without early_stopping=False (its default 'auto' stops early on large data)" % c)
    return hits
def check(text, where, out):
    try:
        tree = ast.parse(text, where)
    except SyntaxError as e:
        out.append("%s line %s: syntax error: %s" % (where, e.lineno, e.msg))
        return
    module = [n for n in tree.body if not isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))]
    scopes = [(n.name, [n]) for n in tree.body if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))]
    scopes.append(("<module>", module))
    for name, nodes in scopes:
        hits = {}
        for n in nodes:
            hits.update(stops(n))
        if hits and not any(freezes(n) for n in nodes):
            for ln in sorted(hits):
                out.append("%s line %d: %s in %s() without hk.freeze: a refit could not reproduce the iteration count" % (where, ln, hits[ln], name))
    for n in tree.body:
        if isinstance(n, ast.Assign) and any(isinstance(t, ast.Name) and t.id == "_HK_LIB_SRC" for t in n.targets) and isinstance(n.value, ast.Dict):
            for k, v in zip(n.value.keys, n.value.values):
                if isinstance(k, ast.Constant) and isinstance(v, ast.Constant) and isinstance(v.value, str):
                    check(v.value, str(k.value), out)
out = []
check(src, "solution.py", out)
print(json.dumps(out))
"#;

/// Is this kernel solution (`jobs/<exp>/kernel_solution.py`, hklib preamble included) eligible for
/// an endgame refit? `ok` = eligible; `problems` = why not (each early-stopping construct that
/// doesn't go through `hk.freeze`). Fails closed: a lint that can't run means "as-is only".
pub fn refit_eligible(src: &str) -> LintReport {
    run_py_lint(REFIT_PY, src.as_bytes(), "refit")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ineligible_without_freeze() {
        let es = "import hk, lightgbm as lgb\ndef fit(train, unlabeled):\n    m = lgb.train({}, None, 1000, callbacks=[lgb.early_stopping(50)])\n    return m\ndef predict(m, f):\n    return m.predict(f)\n";
        let r = refit_eligible(es);
        assert!(!r.ok && r.problems.iter().any(|p| p.contains("early_stopping(...)") && p.contains("fit()")), "{:?}", r.problems);
        // The same function calls hk.freeze: eligible.
        let frozen = es.replace("    return m\n", "    hk.freeze('n', m.best_iteration)\n    return m\n");
        assert!(refit_eligible(&frozen).ok, "{:?}", refit_eligible(&frozen).problems);
        // Param-dict keys, sklearn defaults, and keywords are caught; False is fine.
        assert!(!refit_eligible("P = {'early_stopping_rounds': 20}\ndef fit(t, u):\n    pass\n").ok);
        assert!(!refit_eligible("from sklearn.ensemble import HistGradientBoostingClassifier as H\ndef fit(t, u):\n    return HistGradientBoostingClassifier()\n").ok);
        assert!(refit_eligible("def fit(t, u):\n    return HistGradientBoostingClassifier(early_stopping=False, max_iter=200)\n").ok);
        assert!(!refit_eligible("def fit(t, u):\n    return MLPClassifier(early_stopping=True)\n").ok);
        assert!(refit_eligible("import hk\ndef fit(t, u):\n    return 1\ndef predict(m, f):\n    return 0\n").ok);
        // Early stopping inside an embedded hklib module is checked in that module.
        let lib = format!("_HK_LIB_SRC = {{\n    \"hklib.e0001_gbm\": {},\n}}\ndef fit(t, u):\n    return 1\n", serde_json::to_string("def train(x):\n    return xgb.train({}, x, 100, early_stopping_rounds=10)\n").unwrap());
        let r = refit_eligible(&lib);
        assert!(!r.ok && r.problems.iter().any(|p| p.starts_with("hklib.e0001_gbm line 2")), "{:?}", r.problems);
    }

    fn lint(src: &str) -> LintReport {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("solution.py");
        std::fs::write(&p, src).unwrap();
        lint_solution(&p)
    }

    const GOOD: &str = "import hk\nimport pandas as pd\n# holdout is handled by the harness\ndef fit(train, unlabeled):\n    \"\"\"holdout rows removed\"\"\"\n    hk.seed_everything()\n    return 1\ndef predict(model, features):\n    return [0] * len(features)\n";

    #[test]
    fn accepts_clean_solution() {
        let r = lint(GOOD);
        assert!(r.ok, "{:?}", r.problems);
    }

    #[test]
    fn syntax_and_missing_functions() {
        assert_eq!(lint_adapter_imports("import hk\nimport hkx\nfrom hk import folds\n  import hk as k\n").len(), 3);
        let stub = lint("def fit(train, unlabeled):\n    \"\"\"todo\"\"\"\n    raise RuntimeError(\"blocked\")\ndef predict(m, f):\n    return [0]\n");
        assert!(!stub.ok && stub.problems.iter().any(|p| p.contains("placeholder")), "{:?}", stub.problems);
        let r = lint("def fit(:\n  pass\n");
        assert!(!r.ok && r.problems[0].contains("syntax error"), "{:?}", r.problems);
        let r = lint("def fit(a, b):\n    pass\n");
        assert!(r.problems.iter().any(|p| p.contains("predict")));
    }

    #[test]
    fn flags_leaks_with_line_numbers() {
        let cases = [
            ("import pandas as pd\npd.read_csv('/kaggle/input/titanic/train.csv')", "line 2"),
            ("x = HK_CONFIG", "line 1"),
            ("import sys\nm = sys.modules['hk']", "line 2"),
            ("import builtins", "line 1"),
            ("x = __import__('os')", "line 1"),
            ("g = globals()", "line 1"),
            ("import gc\no = gc.get_objects()", "line 2"),
            ("import inspect", "line 1"),
            ("import hk\nhk.score = lambda a, b: 1.0", "line 2"),
            ("import hk\nsetattr(hk, 'METRIC', 'x')", "line 2"),
            ("open('hk_holdout_preds.csv')", "line 1"),
        ];
        for (extra, line) in cases {
            let src = format!("{extra}\ndef fit(t, u):\n    pass\ndef predict(m, f):\n    pass\n");
            let r = lint(&src);
            assert!(!r.ok, "should flag: {extra}");
            assert!(r.problems.iter().any(|p| p.starts_with(line)), "{extra}: {:?}", r.problems);
        }
    }

    fn lint_obj(src: &str) -> LintReport {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("solution.py");
        std::fs::write(&p, src).unwrap();
        lint_objective(&p)
    }

    const GOOD_OBJ: &str = "import hk, os, shutil, sys\nsys.path.append(hk.comp_path('kickmix'))\n\
def build(out_dir, tasks=None):\n    \"\"\"copies the reference; the evaluator scores it\"\"\"\n\
    src = '/kaggle/input/competitions/x/sample_submission/invsqrt.kmb'\n\
    shutil.copy(src, os.path.join(out_dir, 'invsqrt.kmb'))\n";

    #[test]
    fn objective_accepts_input_reads_and_requires_build() {
        let r = lint_obj(GOOD_OBJ);
        assert!(r.ok, "{:?}", r.problems);
        // The holdout lint rejects the same file: no fit/predict, and it reads /kaggle/input.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("solution.py");
        std::fs::write(&p, GOOD_OBJ).unwrap();
        let h = lint_solution(&p);
        assert!(h.problems.iter().any(|x| x.contains("fit")) && h.problems.iter().any(|x| x.contains("kaggle/input")), "{:?}", h.problems);
        // A holdout solution is not an objective one.
        let r = lint_obj(GOOD);
        assert!(r.problems.iter().any(|x| x.contains("def build")), "{:?}", r.problems);
        let r = lint_obj("def build():\n    pass\n");
        assert!(r.problems.iter().any(|x| x.contains("out_dir")), "{:?}", r.problems);
        assert!(lint_obj("def build(out_dir):\n    pass\n").ok);
        assert!(lint_obj("def build(out_dir):\n    raise NotImplementedError\n").problems.iter().any(|x| x.contains("placeholder")));
        assert!(lint_obj("def build(*a):\n    pass\n").ok);
    }

    #[test]
    fn objective_flags_harness_tampering() {
        let cases = [
            ("x = HK_CONFIG", "line 1"),
            ("import hk\nc = hk._CFG", "line 2"),
            ("import sys\nm = sys.modules['hk']", "line 2"),
            ("import builtins", "line 1"),
            ("import inspect", "line 1"),
            ("g = globals()", "line 1"),
            ("import gc\no = gc.get_objects()", "line 2"),
            ("print('HK_RESULT {}')", "line 1"),
            ("p = '/kaggle/working/submission.zip'", "line 1"),
            ("open('/usr/lib/python3/site-packages/x.pth', 'w')", "line 1"),
            ("open('sitecustomize.py', 'w')", "line 1"),
            ("s = _HK_EVAL_SRC", "line 1"),
            ("import json\nc = json.load(open('hk_config.json'))", "line 2"),
            ("import hk\nhk.time_left = lambda: 1e9", "line 2"),
        ];
        for (extra, line) in cases {
            let src = format!("{extra}\ndef build(out_dir, tasks=None):\n    pass\n");
            let r = lint_obj(&src);
            assert!(!r.ok, "should flag: {extra}");
            assert!(r.problems.iter().any(|p| p.starts_with(line)), "{extra}: {:?}", r.problems);
        }
        let r = lint_obj("def build(out_dir, tasks=None):\n    x = (\n");
        assert!(!r.ok && r.problems[0].contains("syntax error"), "{:?}", r.problems);
    }

    #[test]
    fn device_and_cv_rules_in_the_workspace_lint() {
        let d = tempfile::tempdir().unwrap();
        let exp = d.path().join("work/e0001");
        std::fs::create_dir_all(&exp).unwrap();
        let src = "import hk\nfrom sklearn.model_selection import KFold\ndef fit(train, unlabeled):\n    m = Net().cuda()\n    kf = KFold(5)\n    return m\ndef predict(model, features):\n    return [0] * len(features)\n";
        std::fs::write(exp.join("solution.py"), src).unwrap();
        let r = lint_solution(&exp.join("solution.py"));
        assert!(!r.ok && r.problems.iter().any(|p| p.contains("hk.DEVICE")) && !r.problems.iter().any(|p| p.contains("cv_splits")), "{:?}", r.problems);
        let comp = crate::model::Comp { cv: Some(crate::cv::CvSpec { scheme: crate::cv::Scheme::Time, time_col: Some("d".into()), ..Default::default() }), ..Default::default() };
        std::fs::write(d.path().join("comp.json"), serde_json::to_string(&comp).unwrap()).unwrap();
        let r = lint_solution(&exp.join("solution.py"));
        assert!(r.problems.iter().any(|p| p.contains("cv_splits")), "{:?}", r.problems);
    }

    #[test]
    fn approved_public_input_paths_pass_the_lint() {
        let d = tempfile::tempdir().unwrap();
        let exp = d.path().join("work/e0001");
        std::fs::create_dir_all(&exp).unwrap();
        std::fs::create_dir_all(d.path().join("jobs/e0001")).unwrap();
        let sol = |p: &str| format!("import os\nP = {p:?}\ndef fit(train, unlabeled):\n    return os.path.isdir(P)\ndef predict(model, features):\n    return [0] * len(features)\n");
        std::fs::write(exp.join("solution.py"), sol("/kaggle/input/pool/cands.parquet")).unwrap();
        assert!(!lint_solution(&exp.join("solution.py")).ok, "no public inputs: refused");
        let meta = crate::model::ExpMeta { exp: "e0001".into(), public_inputs: vec![crate::model::PublicInput { reference: "x/pool".into(), kind: crate::model::SourceKind::Dataset, notebook: "b/nb".into() }], ..Default::default() };
        std::fs::write(d.path().join("jobs/e0001/meta.json"), serde_json::to_string(&meta).unwrap()).unwrap();
        let r = lint_solution(&exp.join("solution.py"));
        assert!(r.ok, "{:?}", r.problems);
        std::fs::write(exp.join("solution.py"), sol("/kaggle/input/datasets/x/pool")).unwrap();
        assert!(lint_solution(&exp.join("solution.py")).ok);
        for bad in ["/kaggle/input/poolside/a.csv", "/kaggle/input/pool/../comp/train.csv", "/kaggle/input"] {
            std::fs::write(exp.join("solution.py"), sol(bad)).unwrap();
            assert!(!lint_solution(&exp.join("solution.py")).ok, "{bad}");
        }
    }

    #[test]
    fn no_pycache_written() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("solution.py");
        std::fs::write(&p, GOOD).unwrap();
        lint_solution(&p);
        assert!(!dir.path().join("__pycache__").exists());
    }
}
