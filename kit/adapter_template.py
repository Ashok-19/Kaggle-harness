"""hk competition adapter (docs/adaptive-validation.md): the competition-specific code.

The researcher writes one per competition at kickoff, from the data listing, the evaluation
page and the sample submission. You approve it at the `adapter` gate, and it is pinned by
sha256. A change goes through a `cv_change` gate and starts a new split epoch.

Where each function runs:
- harness kernels (split, data, self-test), with the competition attached: `units`,
  `test_units`, `labels`, `save_labels`, `prepare`;
- experiment kernels, with no competition and no labels: `load_fit`, `load_holdout`,
  `load_test`, `check_preds`, `save_preds`, `to_submission`;
- the harness's metric step, never next to worker code: `load_labels`, `load_preds`,
  `unit_scores`, `aggregate`, `score`.

Code competitions: the submission notebook (kit/adapter_package.py) runs `prepare` (every fit
unit, no holdout), `load_fit`, `load_test`, the solution's fit/predict, `check_preds` and
`to_submission` on Kaggle's rerun, where the hidden test replaces the visible one. `prepare`,
`load_test` and `to_submission` must therefore work on whatever test the competition directory
holds, with an empty `holdout_uids`.

Keep it plain: pandas, numpy, pyarrow and the standard library. No network, no writes outside the
directories given.
"""
import json
import os

import numpy as np
import pandas as pd

# ---------------------------------------------------------------- declarations

NAME = "example"                # metric name, as on the evaluation page
DIRECTION = "max"               # "max" or "min"
HAS_LABELS = True               # False: no labels anywhere, the competition runs LB-only
DECOMPOSABLE = True             # the metric is the aggregate of per-unit scores
EXTERNAL = []                   # external data sources the solutions may use (for overlap reports)
EVALUATION_QUOTE = ""           # the evaluation page's sentence defining the metric, verbatim
SUBMISSION_FILE = "submission.csv"  # optional: the file `to_submission` writes, as the competition names it


# ---------------------------------------------------------------- units and keys (harness kernels)

def units(root):
    """Train units: a DataFrame with `uid` (str, unique) and optional keys.

    - group: units that must stay together (scaffold, prompt, patient, site, ...);
    - time: an orderable value for time schemes;
    - strata: a label summary to balance on;
    - dedup: near-duplicate identity (e.g. InChIKey first block, a normalised text hash); no
      value may appear on both sides of the holdout line;
    - novelty: the class a test unit would fall in (e.g. "known-structure", "novel").
    """
    raise NotImplementedError


def test_units(root):
    """Test units with the same optional keys (no labels). Return None when test is hidden."""
    return None


def labels(root, uids):
    """The labels of these train units, in any structure the metric functions understand."""
    raise NotImplementedError


def save_labels(lab, path):
    with open(path, "w") as f:
        json.dump(lab, f)


def load_labels(path):
    with open(path) as f:
        return json.load(f)


def prepare(root, out, fit_uids, holdout_uids):
    """Write label-free inputs for experiment kernels into `out`: the fit side WITH labels, the
    holdout WITHOUT labels, and test. Copy the sample submission too. Nothing written here may
    reveal a holdout label."""
    raise NotImplementedError


# ---------------------------------------------------------------- experiment kernels

def load_fit(data_dir):
    """What `solution.fit(train, unlabeled)` gets as `train` (labelled fit side)."""
    raise NotImplementedError


def load_holdout(data_dir):
    """(uids, inputs) of the holdout, without labels; inputs go to `solution.predict`."""
    raise NotImplementedError


def load_test(data_dir):
    """(ids, inputs) of the test set."""
    raise NotImplementedError


def check_preds(preds, uids):
    """Raise ValueError when predictions are malformed for these units."""


def save_preds(preds, uids, path):
    pd.DataFrame({"uid": list(uids), "pred": [json.dumps(p) for p in preds]}).to_csv(path, index=False)


def load_preds(path):
    df = pd.read_csv(path)
    return list(df["uid"].astype(str)), [json.loads(p) for p in df["pred"]]


def to_submission(preds, ids, data_dir, out_dir):
    """Write the submission file(s) the competition expects into `out_dir`."""
    raise NotImplementedError


# Optional: `merge_inputs` lets the kit predict the holdout and the test in ONE call, so the
# holdout score describes the submission (a solution can't spend its budget on one set and fall
# back on the other). Without it the kit merges only when the inputs are DataFrames with a unit
# column whose sorted unique values are the units, and predict returns units in sorted order;
# otherwise it predicts in two calls, test first. `subset_holdout` lets the kit probe a merge.
#
# def merge_inputs(a, a_uids, b, b_uids):
#     """One input holding the units of `a` and of `b`, mixed. Returns (inputs, order): order is
#     [(uid, "a" | "b")], one per prediction `solution.predict(model, inputs)` returns, in order."""
#
# def subset_holdout(inputs, uids):
#     """The inputs of these units only."""

# Optional: define `combine` to let the harness blend banked candidates (kit/adapter_blend.py,
# a harness CPU kernel). Without it, blending stays off for this competition.
#
# def combine(preds_list, weights):
#     """One prediction per unit from several members' predictions for the same units
#     (`preds_list[j][i]`: member j, unit i), weighted (`weights` sum to 1)."""
#     return [sum(w * p[i] for w, p in zip(weights, preds_list)) for i in range(len(preds_list[0]))]


# ---------------------------------------------------------------- the metric (harness only)

def unit_scores(lab, uids, preds):
    """One score per unit, aligned with `uids` (None if not DECOMPOSABLE)."""
    raise NotImplementedError


def aggregate(scores):
    return float(np.mean(scores))


def score(lab, uids, preds):
    """The competition metric on these units."""
    return aggregate(unit_scores(lab, uids, preds))


# ---------------------------------------------------------------- self-test helpers

def perfect_preds(lab, uids):
    """Predictions that score the metric's best value on these units."""
    raise NotImplementedError


def baseline_preds(lab, uids):
    """A constant or trivial prediction (what a model that learned nothing scores)."""
    raise NotImplementedError
