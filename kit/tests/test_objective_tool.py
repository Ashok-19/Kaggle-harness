"""Tests of kit/objective_tool.py with the real Quantum evaluator (file rules, zips, verify gates).

Needs CPython 3.13 with numpy and scipy (the harness venv: `hk py setup`), pytest, and the
local mirror of the competition data (no dqi.kmb needed):
    HK_QUANTUM_COMP_DIR=~/.local/share/kaggle-harness/comps/gq/data/comp \
        ~/.local/share/kaggle-harness/py313/bin/python -m pytest -q kit/tests/test_objective_tool.py
"""
import json
import os
import pathlib
import stat
import zipfile

import pytest

HERE = pathlib.Path(__file__).resolve().parent
COMP = os.environ.get("HK_QUANTUM_COMP_DIR")

import importlib.util

spec = importlib.util.spec_from_file_location("hk_objective_tool", HERE.parent / "objective_tool.py")
T = importlib.util.module_from_spec(spec)
spec.loader.exec_module(T)
EV = T.load_evaluator(str(HERE.parent / "evaluators" / "quantum.py"))

needs_data = pytest.mark.skipif(not COMP, reason="set HK_QUANTUM_COMP_DIR to the competition data mirror")


def _zip(path, entries):
    with zipfile.ZipFile(path, "w") as z:
        for name, data in entries:
            z.writestr(name, data)
    return path


def _sample_entries(prefix=""):
    base = pathlib.Path(COMP) / "sample_submission"
    out = [(prefix + "invsqrt.kmb", (base / "invsqrt.kmb").read_bytes())]
    for p in sorted((base / "dfthcsos").iterdir()):
        out.append((prefix + "dfthcsos/" + p.name, p.read_bytes()))
    return out


def test_unpack_rules_without_data(tmp_path):
    # Duplicate names anywhere in the archive, and symlink entries, are refused.
    z = _zip(tmp_path / "dup.zip", [("invsqrt.kmb", b"x"), ("sub/invsqrt.kmx", b"y"), ("dqi.kmb", b"z"), ("dfthcsos/submission.npz", b"n")])
    errs, found = EV.unpack_submission(z, str(tmp_path / "o1"))
    assert any("exactly one invsqrt" in e for e in errs), errs
    link = tmp_path / "link.zip"
    with zipfile.ZipFile(link, "w") as zf:
        info = zipfile.ZipInfo("invsqrt.kmb")
        info.external_attr = (stat.S_IFLNK | 0o777) << 16
        zf.writestr(info, "/etc/passwd")
    errs, _ = EV.unpack_submission(link, str(tmp_path / "o2"))
    assert errs and "link" in errs[0]
    # Nested layout and __MACOSX copies are found like the metric finds them.
    os.makedirs(tmp_path / "o3")
    z = _zip(tmp_path / "nested.zip", [("a/b/invsqrt.kmb", b"x"), ("__MACOSX/a/b/invsqrt.kmb", b"junk"), ("a/dqi.kmx", b"y"),
                                       ("a/dfthcsos/angle_k_0.kmb", b"k"), ("a/dfthcsos/submission.npz", b"n")])
    errs, found = EV.unpack_submission(z, str(tmp_path / "o3"))
    assert not errs, errs
    assert found == {"invsqrt": ["invsqrt.kmb"], "dqi": ["dqi.kmx"], "dfthcsos": ["dfthcsos/angle_k_0.kmb", "dfthcsos/submission.npz"]}


def test_unpack_keeps_one_task_sha_checked(tmp_path):
    # unpack (champion views, docs/champion-access.md): only the task's files, the same sha as
    # `sha`, unsafe paths and links refused, the size cap checked before anything is written.
    z = _zip(tmp_path / "a.zip", [("invsqrt.kmb", b"k" * 10), ("invsqrt.kmx", b"x"), ("dqi.kmb", b"other task"), ("notes.txt", b"n")])
    dest = tmp_path / "view" / "invsqrt"
    r = T.unpack(str(z), "invsqrt", str(dest))
    assert r["sha256"] == T.task_sha_of_zip(str(z), "invsqrt")
    assert sorted(os.listdir(dest)) == ["invsqrt.kmb", "invsqrt.kmx"] and r["files"] == ["invsqrt.kmb", "invsqrt.kmx"]
    assert r["bytes"] == 11
    assert not (tmp_path / "view" / "invsqrt.part").exists()
    df = _zip(tmp_path / "d.zip", [("dfthcsos/angle_k_0.kmb", b"a"), ("dfthcsos/submission.npz", b"n"), ("invsqrt.kmb", b"i")])
    r = T.unpack(str(df), "dfthcsos", str(tmp_path / "df"))
    assert r["files"] == ["dfthcsos/angle_k_0.kmb", "dfthcsos/submission.npz"] and not (tmp_path / "df" / "invsqrt.kmb").exists()
    bad = _zip(tmp_path / "bad.zip", [("../invsqrt.kmb", b"x")])
    with pytest.raises(ValueError, match="unsafe path"):
        T.unpack(str(bad), "invsqrt", str(tmp_path / "b1"))
    link = tmp_path / "link.zip"
    with zipfile.ZipFile(link, "w") as zf:
        info = zipfile.ZipInfo("invsqrt.kmb")
        info.external_attr = (stat.S_IFLNK | 0o777) << 16
        zf.writestr(info, "/etc/passwd")
    with pytest.raises(ValueError, match="link"):
        T.unpack(str(link), "invsqrt", str(tmp_path / "b2"))
    with pytest.raises(ValueError, match="over the cap"):
        T.unpack(str(z), "invsqrt", str(tmp_path / "b3"), max_bytes=5)
    with pytest.raises(ValueError, match="no dqi files|no invsqrt files"):
        T.unpack(str(_zip(tmp_path / "e.zip", [("x.txt", b"1")])), "invsqrt", str(tmp_path / "b4"))
    assert not any((tmp_path / n).exists() for n in ("b1", "b2", "b3", "b4"))


@needs_data
def test_validate_zip_and_assemble(tmp_path):
    # Without dqi the zip is invalid (exactly one dqi.km[xb] is required).
    z = _zip(tmp_path / "nodqi.zip", _sample_entries("sub/"))
    r = EV.validate_zip(str(z), COMP)
    assert not r["valid"] and any("dqi" in e for e in r["errors"]), r
    # A malformed dqi circuit fails the file checks (not a simulation).
    z = _zip(tmp_path / "bad.zip", _sample_entries() + [("dqi.kmb", b"not a circuit")])
    r = EV.validate_zip(str(z), COMP)
    assert not r["valid"] and any("dqi is invalid" in e for e in r["errors"]), r
    # A dfthcsos stem gap is refused.
    entries = [e for e in _sample_entries() if not e[0].endswith("angle_k_3.kmb")]
    os.makedirs(tmp_path / "chk")
    root = tmp_path / "chk"
    for n, data in entries:
        (root / n).parent.mkdir(parents=True, exist_ok=True)
        (root / n).write_bytes(data)
    errs = EV.check_files(str(root), ["dfthcsos"], COMP)
    assert errs and "angle_k_0" in errs[0], errs
    errs = EV.check_files(str(root), ["invsqrt"], COMP)
    assert errs == [], errs
    # Assemble from per-task zips: canonical layout, task hashes match the parts.
    inv = _zip(tmp_path / "inv.zip", [e for e in _sample_entries() if e[0].startswith("invsqrt")])
    dft = _zip(tmp_path / "dft.zip", [e for e in _sample_entries() if e[0].startswith("dfthcsos")])
    inv_sha = T.task_sha_of_zip(str(inv), "invsqrt")
    res = T.assemble(str(tmp_path / "out.zip"), {"invsqrt": str(inv), "dfthcsos": str(dft)}, COMP, {"invsqrt": inv_sha})
    assert not res["valid"] and "no artifact for dqi" in res["errors"][0]
    res = T.assemble(str(tmp_path / "out.zip"), {"invsqrt": str(inv), "dfthcsos": str(dft), "dqi": str(inv)}, COMP, {"invsqrt": "0" * 64})
    assert not res["valid"] and "does not match" in res["errors"][0], res


@needs_data
def test_verify_gates_smoke_then_full(tmp_path):
    inv = _zip(tmp_path / "inv.zip", [e for e in _sample_entries() if e[0].startswith("invsqrt")])
    sha = T.task_sha_of_zip(str(inv), "invsqrt")
    plan = {"comp_dir": COMP, "workers": 2, "score_salt": EV.DEFAULT_SALT, "smoke_gate": 1.02, "min_rel_gain": 1e-4,
            "audit_salts": [{"id": "a1", "salt": "x" * 40}],
            "candidates": [
                # A champion much better than the reference: the smoke gate stops it.
                {"id": "c0:invsqrt", "task": "invsqrt", "zip": str(inv), "sha256": sha,
                 "champion": {"cost_score": 60000.0, "cost_smoke": 60000.0, "source": "public:x/y"}},
                # A wrong expected sha is refused before anything runs.
                {"id": "c1:invsqrt", "task": "invsqrt", "zip": str(inv), "sha256": "0" * 64, "champion": None},
            ]}
    doc = T.verify(plan, str(tmp_path / "out.json"))
    assert doc["ok"] and doc["done"], doc
    r0, r1 = doc["results"]
    assert r0["level"] == "smoke" and r0["gate"] and r0["cost_score"] is None, r0
    assert r1["error"] and "sha256 mismatch" in r1["error"]
    assert "x" * 40 not in json.dumps(doc), "results never carry a salt"
    assert json.load(open(tmp_path / "out.json"))["done"]


def test_staged_verify_dedupes_and_audits_only_the_best(monkeypatch):
    """Identical artifacts are verified once; per task only the cheapest improving full cost
    is audited (the next only if that audit fails); every id still gets a result."""
    calls = []

    def fake(c, plan, cache, audit=True):
        calls.append((c["id"], audit))
        cost = c["cost"]
        r = {"id": c["id"], "task": c["task"], "ok": True, "error": None, "sha256": c["sha256"], "cost_score": cost,
             "salts_total": 8, "salts_passed": 0, "gate": None}
        if not audit:
            r["salts_total"] = 0
            if cost < 100:
                r["pending_audit"] = True
            else:
                r["gate"] = "no gain"
            return r
        r["salts_passed"] = 0 if c.get("fails_audit") else 8
        return r

    monkeypatch.setattr(T, "verify_candidate", fake)
    cands = [
        {"id": "p1:a", "task": "a", "sha256": "s1", "cost": 90},
        {"id": "p2:a", "task": "a", "sha256": "s1", "cost": 90},          # same artifact as p1:a
        {"id": "p3:a", "task": "a", "sha256": "s2", "cost": 80, "fails_audit": True},
        {"id": "p4:a", "task": "a", "sha256": "s3", "cost": 95},
        {"id": "p1:b", "task": "b", "sha256": "s4", "cost": 150},          # no gain: no audit
    ]
    out = {r["id"]: r for r in T.verify_staged(cands, {}, {})}
    assert set(out) == {"p1:a", "p2:a", "p3:a", "p4:a", "p1:b"}
    staged = [c for c, a in calls if not a]
    assert staged == ["p1:a", "p3:a", "p4:a", "p1:b"], "p2:a is not verified again"
    audited = [c for c, a in calls if a]
    assert audited == ["p3:a", "p1:a"], "cheapest first; the next only because p3 failed; p4 never"
    assert out["p2:a"]["same_as"] == "p1:a" and out["p2:a"]["salts_passed"] == 8
    assert "not audited" in out["p4:a"]["gate"] and "pending_audit" not in out["p4:a"]
    assert out["p1:b"]["gate"] == "no gain"


def test_defer_audit_leaves_the_best_pending(monkeypatch):
    """Phase 1 of a sharded audit: nothing is audited; the would-be audits stay pending."""
    calls = []

    def fake(c, plan, cache, audit=True):
        calls.append((c["id"], audit))
        r = {"id": c["id"], "task": c["task"], "ok": True, "error": None, "sha256": c["sha256"], "cost_score": c["cost"],
             "salts_total": 0, "salts_passed": 0, "gate": None}
        if c["cost"] < 100:
            r["pending_audit"] = True
        return r

    monkeypatch.setattr(T, "verify_candidate", fake)
    cands = [{"id": "c0:a", "task": "a", "sha256": "s1", "cost": 90}, {"id": "c1:a", "task": "a", "sha256": "s2", "cost": 120}]
    out = {r["id"]: r for r in T.verify_staged(cands, {"defer_audit": True}, {})}
    assert [a for _, a in calls] == [False, False], "no audit in phase 1"
    assert out["c0:a"].get("pending_audit") is True and not out["c1:a"].get("pending_audit")
