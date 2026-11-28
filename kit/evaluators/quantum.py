"""hk evaluator for Google "Verifiable Quantum Circuit Compilation" (exact_objective scorer).

Derived from the official metric (kaggle.com/code/metric/google-quantum-ai-metric): the same file
checks (read_circuit, read_npz, the dfthcsos stem rule, regular files only) and the same verifier
calls from the competition data's verifiers/, with kickmix from its kickmix/. The score is the
metric's: the geometric mean over the three benchmarks of reference_cost / cost (higher is better).

Differences from the leaderboard, by design:
- One harness salt (or several, worst cost kept) instead of Kaggle's secret per-split salts, so a
  fixed artifact always gets the same cost and cached costs of unchanged artifacts stay exact.
- Tasks not given in `out_dir` are not re-verified: their cost comes from `fallback` (the current
  champion's artifact for that task, verified earlier under the same salts) or else the reference
  cost, so a one-task experiment is scored as an overall score.
- Smoke mode cuts the shots (strided inputs for invsqrt, fewer shots for dqi and dfthcsos): a
  validity check whose costs are approximate (dqi's is inflated by the repetition factor).

Interface every hk evaluator provides (the objective score cell relies only on this):
    TASKS, DIRECTION, REFERENCE_COSTS, EVAL_SECONDS
    find_comp_dir(root=None) -> str
    prepare(comp_dir) (optional)                         import dependencies before agent code runs
    task_artifacts(root, task) -> [relative paths]      files of `task` present under root
    reference_artifacts(comp_dir, task) -> (base_dir, [relative paths])
    evaluate(out_dir, tasks=None, *, mode="full", salts=None, fallback=None,
             reference_costs=None, comp_dir=None, workers=None) -> {"score", "components", "valid", "errors", ...}
    LAYOUT, describe(), check_files(root, tasks), unpack_submission(zip, dest), validate_zip(zip),
    sha_files(root, rels)                               (used by the harness's objective tools)

Requires Python 3.13 (kickmix.so is built for the Kaggle image's CPython 3.13), numpy and scipy.
CLI: python quantum.py OUT_DIR [--tasks invsqrt,dfthcsos] [--mode smoke|full] [--comp-dir D] [--salt S] [--workers N]
     python quantum.py --describe
"""
import hashlib
import json
import math
import os
import pathlib
import stat
import sys
import time
import tokenize
import traceback
import zipfile
import zlib

TASKS = ("invsqrt", "dqi", "dfthcsos")
DIRECTION = "max"
# The harness salt. Kaggle's salts are secret; costs here are under this one (>= 32 chars, as the metric requires).
DEFAULT_SALT = "hk-quantum-objective-salt-v1-7f3a9c2e5b1d4086"
# Reference (sample submission) costs under DEFAULT_SALT at full shots; the sample submission scores 1.0.
# Measured by the onboarding run on Kaggle CPU (hk-gq-objective-full, 2026-11-28; docs/quantum-onboarding.md).
# invsqrt and dfthcsos have no salt dependence (static gate counts); locally dfthcsos is ...3155365 (float noise).
REFERENCE_COSTS = {
    "invsqrt": 2076774.233715282,
    "dqi": 24439477001569.883,
    "dfthcsos": 3355599588.3155375,
}
# Full-mode verification seconds on a 4-core Kaggle CPU kernel, reference circuits: 842 / 235 / 83, with margin.
EVAL_SECONDS = {"invsqrt": 1100, "dqi": 600, "dfthcsos": 200}

# From the metric: every kickmix instruction a submission may use, and the size limits.
ALLOWED_INSTRUCTIONS = {
    'X', 'CX', 'CCX', 'Z', 'CZ', 'CCZ', 'Z_POW', 'NEG', 'SWAP', 'CSWAP', 'R', 'HMR', 'BIT_INVERT', 'BIT_STORE0', 'BIT_STORE1',
    'PUSH_CONDITION', 'POP_CONDITION', 'INFO_TAG', 'DEBUG_PRINT',
}
MAX_QUBIT_OR_BIT_ID = 2**30 // 1536
MAX_NPZ_BYTES = 2**26

# Smoke-mode shot counts.
SMOKE_INVSQRT_SHOTS = 8 * 64 * 256  # 131,072 of 200,540,928, inputs strided across [1, max_x]
SMOKE_INVSQRT_STRIDE = 1_000_003  # prime, coprime with max_x = 3,133,452
SMOKE_DQI_SHOTS = 16 * 256  # 4,096 of 102,400 (fewer than ~1,400 cannot pass eps_plus < 1/16 at delta = 2^-128)
SMOKE_DFTHCSOS_SHOTS_PER_ADDRESS = 4  # of 64

_ERRORS = (AssertionError, ValueError, RuntimeError, KeyError, OSError, EOFError,
           zipfile.BadZipFile, zlib.error, tokenize.TokenError)


# ---------------------------------------------------------------- locating the competition data

def _kickmix_installed():
    import importlib.util
    try:
        return importlib.util.find_spec("kickmix") is not None
    except (ImportError, ValueError):
        return False


def find_comp_dir(root=None):
    """The competition data directory (holding verifiers/, and kickmix/ unless kickmix is installed).

    Two layouts: the original one (kickmix/kickmix.so next to verifiers/) and the one announced for
    when kickmix moves to PyPI (verifiers/ only, kickmix importable from site-packages).
    """
    cands = [root, os.environ.get("HK_COMP_DIR"), os.environ.get("HK_INPUT_DIR"), "/kaggle/input"]
    pypi = None
    for base in [c for c in cands if c]:
        base = pathlib.Path(base)
        if (base / "verifiers" / "invsqrt").is_dir() and (base / "kickmix").is_dir():
            return str(base)
        if not base.is_dir():
            continue
        for d, dirs, _files in os.walk(base):
            depth = len(pathlib.Path(d).relative_to(base).parts)
            if "verifiers" in dirs and (pathlib.Path(d) / "verifiers" / "invsqrt").is_dir():
                if "kickmix" in dirs:
                    return d
                pypi = pypi or d
            if depth >= 4:
                dirs[:] = []
    if pypi and _kickmix_installed():
        return pypi
    raise FileNotFoundError("competition data (verifiers/, with kickmix/ or an installed kickmix) not found under %s"
                            % [c for c in cands if c])


_MODS = {}


def _modules(comp_dir):
    if comp_dir in _MODS:
        return _MODS[comp_dir]
    for sub in ("verifiers", "kickmix"):
        p = os.path.join(comp_dir, sub)
        if os.path.isdir(p) and p not in sys.path:
            sys.path.insert(0, p)
    try:
        import kickmix
    except ImportError as e:
        raise RuntimeError("cannot import kickmix from %s/kickmix (%s); kickmix.so needs CPython 3.13 on "
                           "Linux x86-64, this is %s" % (comp_dir, e, sys.version.split()[0])) from e
    from dfthcsos import verify as dfthcsos_verify
    from dfthcsos.scoreinfra.reference import FACTORIZATION_KEYS, ORBITALS
    from dqi import verify_submission_dqi
    from invsqrt import verify_submission_invsqrt
    m = dict(km=kickmix, dfthcsos=dfthcsos_verify, keys=FACTORIZATION_KEYS, orbitals=ORBITALS,
             dqi=verify_submission_dqi, invsqrt=verify_submission_invsqrt)
    _MODS[comp_dir] = m
    return m


def prepare(comp_dir=None):
    """Import kickmix, the verifiers and their dependencies (called before agent code runs)."""
    comp_dir = find_comp_dir(comp_dir)
    _modules(comp_dir)
    import numpy  # noqa: F401
    import scipy.optimize  # noqa: F401
    return comp_dir


def data_sha(comp_dir):
    """SHA-256 over the verifier sources, their small inputs and kickmix.so: pins what scored a run."""
    h = hashlib.sha256()
    base = pathlib.Path(comp_dir)
    files = sorted(p for p in (base / "verifiers").rglob("*") if p.is_file() and p.suffix in (".py", ".npz", ".md"))
    so = base / "kickmix" / "kickmix.so"
    if so.is_file():
        files.append(so)
    for p in files:
        h.update(str(p.relative_to(base)).encode() + b"\0")
        h.update(hashlib.sha256(p.read_bytes()).digest())
    if not so.is_file():
        # PyPI layout: the installed kickmix module's own file pins the simulator.
        import kickmix
        f = pathlib.Path(kickmix.__file__)
        h.update(b"kickmix:" + f.name.encode() + b"\0")
        h.update(hashlib.sha256(f.read_bytes()).digest())
    return h.hexdigest()


# ---------------------------------------------------------------- artifact layout

# Every task's files in the submission layout, as globs relative to the submission root (the
# build kernel stages candidates with these, without importing anything else from here).
LAYOUT = {
    "invsqrt": ["invsqrt.kmb", "invsqrt.kmx"],
    "dqi": ["dqi.kmb", "dqi.kmx"],
    "dfthcsos": ["dfthcsos/angle_k_*.kmb", "dfthcsos/angle_k_*.kmx", "dfthcsos/submission.npz"],
}
# Most registers per circuit (the metric's limits): invsqrt's x, dqi's S_i and E_j, dfthcsos QUBIT_CAP.
REGISTER_LIMITS = {"invsqrt": 1, "dqi": 4165, "dfthcsos": 128}
# Directories the competition data root holds (the build kernel finds the data by these).
COMP_MARKERS = ("verifiers", "sample_submission")


def describe():
    """The evaluator's static facts, for onboarding (no competition data or kickmix needed)."""
    return {"tasks": list(TASKS), "direction": DIRECTION, "reference_costs": dict(REFERENCE_COSTS),
            "default_salt": DEFAULT_SALT, "eval_seconds": dict(EVAL_SECONDS), "layout": LAYOUT,
            "register_limits": REGISTER_LIMITS, "comp_markers": list(COMP_MARKERS)}


def task_artifacts(root, task):
    """Relative paths of `task`'s files directly under `root` (the submission layout); [] if none."""
    root = pathlib.Path(root)
    if task in ("invsqrt", "dqi"):
        return [n for n in (task + ".kmb", task + ".kmx") if (root / n).exists() or (root / n).is_symlink()]
    if task == "dfthcsos":
        d = root / "dfthcsos"
        if not d.is_dir():
            return []
        names = sorted(p.name for p in d.iterdir()
                       if (p.name.startswith("angle_k_") and p.suffix in (".kmb", ".kmx")) or p.name == "submission.npz")
        return ["dfthcsos/" + n for n in names]
    raise ValueError("unknown task %r" % task)


def reference_artifacts(comp_dir, task):
    base = os.path.join(comp_dir, "sample_submission")
    return base, task_artifacts(base, task)


# ---------------------------------------------------------------- file checks (from the metric)

def _regular(root, rel):
    p = pathlib.Path(root) / rel
    st = p.lstat()
    if not stat.S_ISREG(st.st_mode) or st.st_nlink > 1 or not p.resolve().is_relative_to(pathlib.Path(root).resolve()):
        raise ValueError("%s must be a regular file, not a link or a special file" % rel)
    return p


def read_circuit(km, path, max_registers):
    circuit = km.Circuit.from_file(path, format=path.suffix.removeprefix("."))
    unsupported = set(circuit.operation_statistics()) - ALLOWED_INSTRUCTIONS
    if unsupported:
        raise ValueError("unsupported instructions %s" % sorted(unsupported))
    largest_id = max(circuit.num_qubits, circuit.num_bits) - 1
    if largest_id >= MAX_QUBIT_OR_BIT_ID:
        raise ValueError("qubit or bit id %d is above the limit of %d" % (largest_id, MAX_QUBIT_OR_BIT_ID - 1))
    if circuit.num_registers > max_registers:
        raise ValueError("%d registers, above the limit of %d for this benchmark" % (circuit.num_registers, max_registers))
    if not all(isinstance(name, str) for name in circuit.register_data):
        raise ValueError("every register needs a name, given by its REGISTER line")
    return circuit


def read_npz(path, spec):
    import numpy as np
    dimensions, total = {}, 0
    with zipfile.ZipFile(path) as archive:
        members = {name.removesuffix(".npy"): name for name in archive.namelist()}
        missing = [k for k in spec if k not in members]
        if missing:
            raise ValueError("%s has no %s" % (path.name, missing))
        for key, (kinds, expected_shape) in spec.items():
            with archive.open(members[key]) as member:
                if np.lib.format.read_magic(member) != (1, 0):
                    raise ValueError("%s in %s is not in .npy format 1.0" % (key, path.name))
                shape, _, dtype = np.lib.format.read_array_header_1_0(member)
            if dtype.kind not in kinds or dtype.names is not None or dtype.subdtype is not None or dtype.byteorder == ">":
                raise ValueError("%s in %s has dtype %s, not a plain number type of kind %r" % (key, path.name, dtype, kinds))
            ok = len(shape) == len(expected_shape) and all(
                size > 0 and size == (dimensions.setdefault(e, size) if isinstance(e, str) else e)
                for size, e in zip(shape, expected_shape))
            if not ok:
                raise ValueError("%s in %s has shape %s, not %s (%s)" % (key, path.name, shape, expected_shape, dimensions))
            total += math.prod(shape) * dtype.itemsize
    if total > MAX_NPZ_BYTES:
        raise ValueError("the arrays in %s take %d bytes, above the limit of %d" % (path.name, total, MAX_NPZ_BYTES))
    with np.load(path, allow_pickle=False) as npz:
        return {k: np.array(npz[k]) for k in spec}


def _one(root, task):
    files = task_artifacts(root, task)
    if len(files) != 1:
        raise ValueError("expected exactly one %s.kmb or %s.kmx, found %s" % (task, task, files))
    return _regular(root, files[0])


# ---------------------------------------------------------------- per-task verification

def _load_invsqrt(m, root):
    return read_circuit(m["km"], _one(root, "invsqrt"), 1)


def _verify_invsqrt(m, root, salt, smoke, workers=None):
    v = m["invsqrt"]
    circuit = _load_invsqrt(m, root)
    spec = v.ProblemSpecInvSqrt.for_n_p(10)
    if not smoke:
        return v.verify(circuit, spec, salt=salt, max_workers=workers)
    import dataclasses
    import numpy as np

    class _SmokeSpec(type(spec)):
        @property
        def num_shots(self):
            return SMOKE_INVSQRT_SHOTS

    def strided(spec_, start, stop):
        i = np.arange(start, stop, dtype=np.uint64)
        return (i * np.uint64(SMOKE_INVSQRT_STRIDE)) % np.uint64(spec_.max_x) + np.uint64(1)

    orig = v.sample_shots
    v.sample_shots = strided
    try:
        return v.verify(circuit, _SmokeSpec(**dataclasses.asdict(spec)), salt=salt, max_workers=workers)
    finally:
        v.sample_shots = orig


def _dqi_spec(m, smoke):
    v = m["dqi"]
    return v.ProblemSpecDQI.benchmark_instance(num_shots=SMOKE_DQI_SHOTS if smoke else v.DEFAULT_NUM_SHOTS)


def _load_dqi(m, root):
    spec = _dqi_spec(m, False)
    return read_circuit(m["km"], _one(root, "dqi"), spec.n + spec.m)


def _verify_dqi(m, root, salt, smoke, workers=None):
    v = m["dqi"]
    spec = _dqi_spec(m, smoke)
    circuit = read_circuit(m["km"], _one(root, "dqi"), spec.n + spec.m)
    return v.verify(circuit, spec, salt=salt, max_workers=workers)


def _load_dfthcsos(m, root):
    v = m["dfthcsos"]
    rels = task_artifacts(root, "dfthcsos")
    angle = {pathlib.PurePath(r).stem: r for r in rels if not r.endswith("submission.npz")}
    n_files = len([r for r in rels if not r.endswith("submission.npz")])
    stems = ["angle_k_%d" % k for k in range(n_files)]
    if not stems or sorted(angle) != sorted(stems):
        raise ValueError("dfthcsos/ must hold the circuits angle_k_0 ... angle_k_<n-1>, each once, as .kmx or .kmb")
    if "dfthcsos/submission.npz" not in rels:
        raise ValueError("dfthcsos/submission.npz is missing")
    circuits = [read_circuit(m["km"], _regular(root, angle[s]), v.QUBIT_CAP) for s in stems]
    N = m["orbitals"]
    npz_spec = {
        "U": ("f", ("R", "B", N)), "W": ("f", ("R", "B", "C")), "H2_I": ("f", ("R", "C")),
        "H1_I": ("f", ()), "Hsym_lower": ("f", (N * (N + 1) // 2,)), "tree_edges": ("iu", (N - 1, 2)),
    }
    if set(npz_spec) != {*m["keys"], "tree_edges"}:
        raise ValueError("the dfthcsos verifier reads %s, which npz_spec must cover exactly" % (m["keys"],))
    npz = read_npz(_regular(root, "dfthcsos/submission.npz"), npz_spec)
    edges = npz.pop("tree_edges")
    return circuits, npz, edges


def _verify_dfthcsos(m, root, salt, smoke, workers=None):
    v = m["dfthcsos"]
    circuits, npz, edges = _load_dfthcsos(m, root)
    spa = SMOKE_DFTHCSOS_SHOTS_PER_ADDRESS if smoke else v.SHOTS_PER_ADDRESS
    return v.verify(circuits, npz, edges, salt=salt, shots_per_address=spa)


_VERIFY = {"invsqrt": _verify_invsqrt, "dqi": _verify_dqi, "dfthcsos": _verify_dfthcsos}
_LOAD = {"invsqrt": _load_invsqrt, "dqi": _load_dqi, "dfthcsos": _load_dfthcsos}


def check_files(root, tasks=None, comp_dir=None):
    """The metric's file-level checks (no simulation) for `tasks` laid out under `root`.

    Regular files only, the allowed instruction set, qubit/bit id and register limits, named
    registers, the dfthcsos stem rule and npz headers. Returns a list of error strings.
    """
    tasks = [t for t in TASKS if task_artifacts(root, t)] if tasks is None else list(tasks)
    errors = []
    try:
        m = _modules(find_comp_dir(comp_dir))
    except Exception as e:
        return ["evaluator setup failed: %s" % e]
    for t in tasks:
        if not task_artifacts(root, t):
            errors.append("%s: no files" % t)
            continue
        try:
            _LOAD[t](m, root)
        except _ERRORS as e:
            errors.append("%s is invalid: %s" % (t, str(e)[:800]))
    return errors


# ---------------------------------------------------------------- submission archives

_SUBMISSION_NAMES = {"invsqrt": "invsqrt.km[xb]", "dqi": "dqi.km[xb]"}


def unpack_submission(zip_path, dest):
    """Unpack a submission zip like the metric reads it and lay it out canonically under dest.

    The metric finds every file by glob anywhere in the archive (exactly one invsqrt.km[xb],
    dqi.km[xb] and dfthcsos/ directory, ignoring __MACOSX/), so this does the same and copies what
    it finds into dest in the submission layout. Links, special files, absolute or parent paths
    and duplicate names are errors. Returns (errors, {task: [relative paths under dest]}).
    """
    import fnmatch
    import shutil
    import tempfile
    errors, found = [], {}
    raw = tempfile.mkdtemp(prefix="hk_unpack_")
    try:
        with zipfile.ZipFile(zip_path) as z:
            for info in z.infolist():
                n = info.filename
                if n.startswith("/") or ".." in pathlib.PurePosixPath(n).parts or "\\" in n:
                    errors.append("unsafe path %r in the archive" % n)
                    continue
                mode = (info.external_attr >> 16) & 0o170000
                if mode and not info.is_dir() and mode != stat.S_IFREG:
                    errors.append("%s is a link or a special file in the archive" % n)
                    continue
            if errors:
                return errors, found
            z.extractall(raw)
        root = pathlib.Path(raw)

        def keep(p):
            return "__MACOSX" not in p.relative_to(root).parts

        for t, pat in _SUBMISSION_NAMES.items():
            ps = [p for p in root.rglob(pat) if not p.is_dir() and keep(p)]
            if len(ps) != 1:
                errors.append("the submission must contain exactly one %s, found %d" % (pat, len(ps)))
                continue
            _regular(root, ps[0].relative_to(root))
            shutil.copyfile(ps[0], os.path.join(dest, ps[0].name))
            found[t] = [ps[0].name]
        ds = [p for p in root.rglob("dfthcsos") if p.is_dir() and keep(p)]
        if len(ds) != 1:
            errors.append("the submission must contain exactly one dfthcsos directory, found %d" % len(ds))
        else:
            os.makedirs(os.path.join(dest, "dfthcsos"), exist_ok=True)
            names = sorted(p.name for p in ds[0].iterdir() if p.is_file() and (
                fnmatch.fnmatch(p.name, "angle_k_*.km[xb]") or p.name == "submission.npz"))
            for n in names:
                _regular(root, (ds[0] / n).relative_to(root))
                shutil.copyfile(ds[0] / n, os.path.join(dest, "dfthcsos", n))
            found["dfthcsos"] = ["dfthcsos/" + n for n in names]
    except _ERRORS as e:
        errors.append("cannot read the archive: %s" % str(e)[:500])
    finally:
        shutil.rmtree(raw, ignore_errors=True)
    return errors, found


def validate_zip(zip_path, comp_dir=None):
    """The metric's rules on the exact zip bytes: glob uniqueness, regular files, then every file's
    checks (instructions, id and register limits, npz headers, dfthcsos stems).
    Returns {"valid", "errors", "tasks": {task: sha256 of its canonical files}, "zip_sha256", "bytes"}."""
    import shutil
    import tempfile
    dest = tempfile.mkdtemp(prefix="hk_validate_")
    out = {"valid": False, "errors": [], "tasks": {}, "bytes": os.path.getsize(zip_path)}
    h = hashlib.sha256()
    with open(zip_path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    out["zip_sha256"] = h.hexdigest()
    try:
        errors, found = unpack_submission(zip_path, dest)
        out["errors"] += errors
        if not errors:
            out["errors"] += check_files(dest, list(TASKS), comp_dir)
        for t, rels in found.items():
            out["tasks"][t] = sha_files(dest, rels)
        out["valid"] = not out["errors"]
    finally:
        shutil.rmtree(dest, ignore_errors=True)
    return out


def sha_files(root, rels):
    """SHA-256 identity of one task's artifact: relative paths and bytes, in sorted order (the same
    hash the objective cells and the harness tools use)."""
    h = hashlib.sha256()
    for r in sorted(rels):
        h.update(r.encode() + b"\0")
        with open(os.path.join(root, r), "rb") as f:
            for block in iter(lambda: f.read(1 << 20), b""):
                h.update(block)
        h.update(b"\0")
    return h.hexdigest()
_KEEP = {
    "invsqrt": ("num_qubits", "toffoli_equivalent", "toffoli_count", "t_count", "rotation_count",
                "worst_error_over_tolerance", "verified_shots"),
    "dqi": ("num_qubits", "toffoli_count", "value_errors", "phase_errors", "effective_error_rate",
            "repetition_factor", "verified_shots"),
    "dfthcsos": ("num_qubits", "toffoli_count", "lambda_eff", "brot", "batch_size", "num_circuits", "verified_shots"),
}


def _summary(task, r):
    out = {k: r.get(k) for k in _KEEP[task] if k in r}
    if task == "dfthcsos":
        mt = r.get("metrics") or {}
        for k in ("error_1", "error_2", "Lambda", "E_gap"):
            if k in mt:
                out[k] = mt[k]
    return out


def _f(x):
    try:
        return float(x)
    except (TypeError, ValueError):
        return None


# ---------------------------------------------------------------- evaluate

def evaluate(out_dir, tasks=None, *, mode="full", salts=None, fallback=None, reference_costs=None, comp_dir=None,
             workers=None):
    """Verify the tasks given in `out_dir` and score the whole submission.

    tasks: tasks to verify (default: every task with artifacts in out_dir). Every other task is
    scored from `fallback[task]` = {"cost": float, "source": str, ...} when given (e.g. the current
    champion's artifact, verified earlier under the same salts and full shots), else from the
    reference cost. Returns {"score", "components", "valid", "errors", "mode", "verified_tasks",
    "data_sha"}; `score` is None unless every verified task passed. `workers` caps the verifiers'
    worker processes (None = their default: all cores for invsqrt, 4 for dqi).
    """
    t0 = time.time()
    smoke = mode == "smoke"
    salts = list(salts or [DEFAULT_SALT])
    fallback = dict(fallback or {})
    ref = dict(REFERENCE_COSTS)
    ref.update({k: v for k, v in (reference_costs or {}).items() if v is not None})
    present = [t for t in TASKS if task_artifacts(out_dir, t)]
    tasks = present if tasks is None else list(tasks)
    res = {"score": None, "components": {}, "valid": False, "errors": [], "mode": mode,
           "verified_tasks": tasks, "data_sha": None, "seconds": None}
    unknown = [t for t in tasks if t not in TASKS]
    if unknown:
        res["errors"].append("unknown tasks %s (known: %s)" % (unknown, list(TASKS)))
        return res
    missing = [t for t in tasks if t not in present]
    if missing:
        res["errors"].append("no artifacts for %s in %s" % (missing, out_dir))
        return res
    try:
        comp_dir = find_comp_dir(comp_dir)
        m = _modules(comp_dir)
        res["data_sha"] = data_sha(comp_dir)
    except Exception as e:
        res["errors"].append("evaluator setup failed: %s" % e)
        return res

    for t in TASKS:
        if t in tasks:
            comp = {"source": "built", "verified": True, "cost": None, "ratio": None, "seconds": None}
            costs, started = [], time.time()
            try:
                for s in salts:
                    r = _VERIFY[t](m, out_dir, s, smoke, workers)
                    c = _f(r.get("score"))
                    if c is None or not c > 0 or not math.isfinite(c):
                        raise ValueError("non-positive or non-finite cost %r" % r.get("score"))
                    costs.append(c)
                    comp["details"] = _summary(t, r)
                comp["cost"] = max(costs)  # worst salt
                if len(costs) > 1:
                    comp["costs_by_salt"] = costs
            except _ERRORS as e:
                res["errors"].append("%s failed verification: %s" % (t, str(e)[:1500]))
            except Exception:
                res["errors"].append("%s verifier crashed: %s" % (t, traceback.format_exc()[-1500:]))
            comp["seconds"] = round(time.time() - started, 1)
        else:
            fb = fallback.get(t) or {}
            c = _f(fb.get("cost"))
            comp = {"source": "fallback:%s" % fb.get("source", "?") if c is not None else "reference",
                    "verified": False, "cost": c if c is not None else _f(ref.get(t))}
        if _f(ref.get(t)) is None:
            res["errors"].append("no reference cost for %s (set REFERENCE_COSTS or pass reference_costs)" % t)
        elif comp.get("cost"):
            comp["ratio"] = ref[t] / comp["cost"]
        res["components"][t] = comp

    ratios = [c.get("ratio") for c in res["components"].values()]
    if not res["errors"] and all(r is not None and r > 0 for r in ratios):
        res["score"] = math.prod(ratios) ** (1 / len(ratios))
        res["valid"] = True
    res["seconds"] = round(time.time() - t0, 1)
    return res


def main(argv=None):
    import argparse
    if argv is None:
        argv = sys.argv[1:]
    if argv and argv[0] == "--describe":
        print(json.dumps(describe()))
        return 0
    ap = argparse.ArgumentParser(description="hk Quantum evaluator")
    ap.add_argument("out_dir")
    ap.add_argument("--tasks", default=None, help="comma-separated (default: all present)")
    ap.add_argument("--mode", default="smoke", choices=("smoke", "full"))
    ap.add_argument("--comp-dir", default=None)
    ap.add_argument("--salt", action="append", default=None)
    ap.add_argument("--workers", type=int, default=None)
    a = ap.parse_args(argv)
    tasks = a.tasks.split(",") if a.tasks else None
    r = evaluate(a.out_dir, tasks, mode=a.mode, salts=a.salt, comp_dir=a.comp_dir, workers=a.workers)
    print(json.dumps(r, indent=2, default=str))
    return 0 if r["valid"] else 1


if __name__ == "__main__":
    sys.exit(main())
