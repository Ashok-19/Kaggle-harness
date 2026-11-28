"""Tests of kit/evaluators/quantum.py against the competition's verifiers and official metric.

Needs CPython 3.13 with numpy, scipy, pandas and pytest, and a local mirror of the competition data:
    HK_QUANTUM_COMP_DIR   dir with kickmix/, verifiers/ (incl. FeMoCo76o113e.fcidump) and
                          sample_submission/ (invsqrt.kmb, dfthcsos/; dqi.kmb is not needed)
    HK_QUANTUM_METRIC     optional: the official metric notebook's code as a .py file
                          (kaggle kernels pull metric/google-quantum-ai-metric), for the parity tests
    HK_SLOW=1             optional: also run invsqrt at full shots (~150 s on 16 cores)

    HK_QUANTUM_COMP_DIR=... python3.13 -m pytest -q kit/tests/test_quantum_evaluator.py
"""
import importlib.util
import math
import os
import pathlib
import shutil

import pytest

HERE = pathlib.Path(__file__).resolve().parent
COMP = os.environ.get("HK_QUANTUM_COMP_DIR")
METRIC = os.environ.get("HK_QUANTUM_METRIC")

spec = importlib.util.spec_from_file_location("hk_quantum_eval", HERE.parent / "evaluators" / "quantum.py")
Q = importlib.util.module_from_spec(spec)
spec.loader.exec_module(Q)

needs_comp = pytest.mark.skipif(not COMP or not os.path.isdir(COMP or ""), reason="HK_QUANTUM_COMP_DIR not set")
DQI_REF = 2.0e13  # placeholder when REFERENCE_COSTS["dqi"] is not measured yet; only used for ratios
REF = {"dqi": Q.REFERENCE_COSTS["dqi"] or DQI_REF}


def _sample_dir(tmp, tasks=("invsqrt", "dfthcsos")):
    base = pathlib.Path(COMP) / "sample_submission"
    for t in tasks:
        for r in Q.task_artifacts(base, t):
            dst = tmp / r
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(base / r, dst)
    return tmp


def test_task_layout_without_data(tmp_path):
    (tmp_path / "dfthcsos").mkdir()
    for n in ("dfthcsos/angle_k_0.kmb", "dfthcsos/angle_k_1.kmx", "dfthcsos/submission.npz", "dfthcsos/notes.txt",
              "invsqrt.kmx", "dqi.kmb", "dqi.kmx"):
        (tmp_path / n).write_bytes(b"x")
    assert Q.task_artifacts(tmp_path, "invsqrt") == ["invsqrt.kmx"]
    assert Q.task_artifacts(tmp_path, "dqi") == ["dqi.kmb", "dqi.kmx"]
    assert Q.task_artifacts(tmp_path, "dfthcsos") == [
        "dfthcsos/angle_k_0.kmb", "dfthcsos/angle_k_1.kmx", "dfthcsos/submission.npz"]
    r = Q.evaluate(tmp_path, ["nope"])
    assert not r["valid"] and "unknown tasks" in r["errors"][0]
    r = Q.evaluate(tmp_path / "missing", ["invsqrt"])
    assert not r["valid"] and "no artifacts" in r["errors"][0]


@needs_comp
def test_smoke_sample_scores_about_one(tmp_path):
    d = _sample_dir(tmp_path)
    r = Q.evaluate(d, mode="smoke", comp_dir=COMP, reference_costs=REF)
    assert r["valid"], r["errors"]
    assert r["verified_tasks"] == ["invsqrt", "dfthcsos"]
    assert r["components"]["dqi"]["source"] == "reference" and r["components"]["dqi"]["ratio"] == 1.0
    assert abs(r["components"]["invsqrt"]["ratio"] - 1) < 1e-3  # smoke: rotation eps from fewer inputs
    assert r["components"]["dfthcsos"]["ratio"] == pytest.approx(1.0, rel=1e-12)
    assert abs(r["score"] - 1) < 1e-3
    assert len(r["data_sha"]) == 64


@needs_comp
def test_full_dfthcsos_equals_reference_and_verifier(tmp_path):
    d = _sample_dir(tmp_path, ("dfthcsos",))
    r = Q.evaluate(d, ["dfthcsos"], mode="full", comp_dir=COMP, reference_costs=REF)
    assert r["valid"], r["errors"]
    c = r["components"]["dfthcsos"]
    assert c["cost"] == pytest.approx(3355599588.3155365, rel=1e-12)  # SCORING_README's baseline
    assert c["details"]["verified_shots"] == 3976 * 64
    # Same number as calling the verifier the way the metric does.
    m = Q._modules(Q.find_comp_dir(COMP))
    direct = m["dfthcsos"].verify(str(d / "dfthcsos"), salt=Q.DEFAULT_SALT)["score"]
    assert c["cost"] == direct


@needs_comp
def test_fallback_scores_one_task_as_overall(tmp_path):
    d = _sample_dir(tmp_path, ("invsqrt",))
    fb = {"dqi": {"cost": REF["dqi"] / 4, "source": "e0007"}}
    r = Q.evaluate(d, mode="smoke", comp_dir=COMP, fallback=fb, reference_costs=REF)
    assert r["valid"], r["errors"]
    comps = r["components"]
    assert comps["dqi"]["source"] == "fallback:e0007" and comps["dqi"]["ratio"] == pytest.approx(4)
    assert comps["dfthcsos"]["source"] == "reference" and not comps["dfthcsos"]["verified"]
    assert r["score"] == pytest.approx((comps["invsqrt"]["ratio"] * 4 * 1) ** (1 / 3))


@needs_comp
def test_rejections(tmp_path):
    base = pathlib.Path(COMP) / "sample_submission"
    # both formats of one circuit
    d = tmp_path / "both"
    d.mkdir()
    shutil.copyfile(base / "invsqrt.kmb", d / "invsqrt.kmb")
    (d / "invsqrt.kmx").write_text("junk")
    r = Q.evaluate(d, comp_dir=COMP, mode="smoke", reference_costs=REF)
    assert not r["valid"] and "exactly one" in " ".join(r["errors"])
    # a link
    d = tmp_path / "link"
    d.mkdir()
    os.symlink(base / "invsqrt.kmb", d / "invsqrt.kmb")
    r = Q.evaluate(d, comp_dir=COMP, mode="smoke", reference_costs=REF)
    assert not r["valid"] and "regular file" in " ".join(r["errors"])
    # a truncated circuit
    d = tmp_path / "trunc"
    d.mkdir()
    (d / "invsqrt.kmb").write_bytes((base / "invsqrt.kmb").read_bytes()[:5000])
    r = Q.evaluate(d, comp_dir=COMP, mode="smoke", reference_costs=REF)
    assert not r["valid"] and r["errors"][0].startswith("invsqrt failed verification"), r["errors"]
    # a gap in the angle_k numbering
    d = _sample_dir(tmp_path / "gap", ("dfthcsos",))
    (d / "dfthcsos" / "angle_k_3.kmb").unlink()
    r = Q.evaluate(d, comp_dir=COMP, mode="smoke", reference_costs=REF)
    assert not r["valid"] and "angle_k_0 ... angle_k_<n-1>" in " ".join(r["errors"])
    # a wrong circuit for the task: a dfthcsos ANGLE circuit as invsqrt
    d = tmp_path / "wrong"
    d.mkdir()
    shutil.copyfile(base / "dfthcsos" / "angle_k_0.kmb", d / "invsqrt.kmb")
    r = Q.evaluate(d, comp_dir=COMP, mode="smoke", reference_costs=REF)
    assert not r["valid"] and "registers" in " ".join(r["errors"]), r["errors"]


@needs_comp
@pytest.mark.skipif(os.environ.get("HK_SLOW") != "1", reason="HK_SLOW=1 runs invsqrt at full shots")
def test_full_invsqrt_equals_reference(tmp_path):
    d = _sample_dir(tmp_path, ("invsqrt",))
    r = Q.evaluate(d, ["invsqrt"], mode="full", comp_dir=COMP, reference_costs=REF)
    assert r["valid"], r["errors"]
    c = r["components"]["invsqrt"]
    assert c["details"]["verified_shots"] == 200_540_928
    assert c["cost"] == Q.REFERENCE_COSTS["invsqrt"] and c["ratio"] == 1.0


@needs_comp
@pytest.mark.skipif(not METRIC, reason="HK_QUANTUM_METRIC not set")
def test_parity_with_official_metric(tmp_path):
    """The metric's own file readers accept/reject the same files, and its score() gives our score."""
    import pandas as pd
    ns = {"__name__": "metric"}
    exec(compile(pathlib.Path(METRIC).read_text(), METRIC, "exec"), ns)
    m = Q._modules(Q.find_comp_dir(COMP))
    base = pathlib.Path(COMP) / "sample_submission"
    a = ns["read_circuit"](base / "invsqrt.kmb", 1)
    b = Q.read_circuit(m["km"], base / "invsqrt.kmb", 1)
    assert (a.num_qubits, len(a)) == (b.num_qubits, len(b))
    bad = tmp_path / "invsqrt.kmb"
    bad.write_bytes((base / "invsqrt.kmb").read_bytes()[:5000])
    with pytest.raises(Exception):
        ns["read_circuit"](bad, 1)
    with pytest.raises(Exception):
        Q.read_circuit(m["km"], bad, 1)
    # score(): baseline costs per benchmark, our evaluator's costs as the submission.
    d = _sample_dir(tmp_path / "s")
    r = Q.evaluate(d, mode="smoke", comp_dir=COMP, reference_costs=REF,
                   fallback={"dqi": {"cost": REF["dqi"] / 3, "source": "x"}})
    ref = dict(Q.REFERENCE_COSTS, **REF)
    sol = pd.DataFrame({"row_id": [0, 1, 2], "benchmark": list(Q.TASKS), "baseline_cost": [ref[t] for t in Q.TASKS],
                        "seed_salt": [Q.DEFAULT_SALT] * 3, "Usage": ["Public"] * 3})
    sub = pd.DataFrame({"row_id": [0, 1, 2], "cost": [r["components"][t]["cost"] for t in Q.TASKS],
                        "seconds": [0.0] * 3})
    official, details = ns["score"](sol, sub, "row_id")
    assert official == pytest.approx(r["score"], rel=1e-12)
    assert math.isclose(details["dqi"]["improvement_over_baseline"], 3.0)
