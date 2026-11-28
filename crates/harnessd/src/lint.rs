//! Syntax and leakage lint for agent solutions. OWNER: worker agent A.
//! The checks run in python3 on the AST, so comments and docstrings are never flagged.

use std::path::Path;
use std::process::Command;

#[derive(Clone, Debug, Default)]
pub struct LintReport {
    pub ok: bool,
    pub problems: Vec<String>,
}

const LINT_PY: &str = r#"
import ast, json, sys
src = open(sys.argv[1], encoding="utf-8").read()
out = []
try:
    tree = ast.parse(src, sys.argv[1])
except SyntaxError as e:
    print(json.dumps(["line %s: syntax error: %s" % (e.lineno, e.msg)]))
    sys.exit(0)
def add(n, msg): out.append((getattr(n, "lineno", 0), msg))
top = {n.name for n in tree.body if isinstance(n, ast.FunctionDef)}
for f in ("fit", "predict"):
    if f not in top:
        out.append((0, "missing top-level def %s()" % f))
STR_BAD = [("kaggle/input", "reads /kaggle/input (competition files are loaded by the harness)"),
           ("HK_CONFIG", "references HK_CONFIG"), ("score_cell", "references the score cell"),
           ("hk_holdout", "references holdout files"), ("hk_split", "references split files"),
           ("holdout_labels", "references holdout labels")]
NAME_BAD = {"HK_CONFIG": "references HK_CONFIG", "__import__": "uses __import__",
            "builtins": "uses builtins", "__builtins__": "uses __builtins__",
            "inspect": "uses inspect", "_hk_sc": "references the score cell",
            "_hk_main": "references the score cell", "_hk_sol": "references harness internals"}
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
            if pat in n.value: add(n, msg + " (string %r)" % n.value[:40])
    elif isinstance(n, ast.Name) and n.id in NAME_BAD:
        add(n, NAME_BAD[n.id])
    elif isinstance(n, ast.Attribute):
        if n.attr == "modules" and isinstance(n.value, ast.Name) and n.value.id == "sys": add(n, "uses sys.modules")
        elif n.attr in ("get_objects", "get_referrers", "get_referents"): add(n, "uses gc object inspection")
        elif n.attr in ("_HK_CONFIG", "HK_CONFIG"): add(n, "references kit config")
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

pub fn lint_solution(path: &Path) -> LintReport {
    let fail = |m: String| LintReport { ok: false, problems: vec![m] };
    if !path.is_file() {
        return fail(format!("{} does not exist", path.display()));
    }
    let out = Command::new("python3")
        .args(["-I", "-B", "-c", LINT_PY])
        .arg(path)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) => return fail(format!("could not run python3: {e}")),
    };
    match serde_json::from_slice::<Vec<String>>(&out.stdout) {
        Ok(problems) => LintReport { ok: problems.is_empty(), problems },
        Err(_) => fail(format!("lint failed to run: {}", String::from_utf8_lossy(&out.stderr).trim())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn no_pycache_written() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("solution.py");
        std::fs::write(&p, GOOD).unwrap();
        lint_solution(&p);
        assert!(!dir.path().join("__pycache__").exists());
    }
}
