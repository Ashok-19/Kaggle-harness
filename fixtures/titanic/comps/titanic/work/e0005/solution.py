import pandas as pd
import hk


def _prep(df):
    d = pd.DataFrame({"id": df[hk.ID_COL].values})
    d["sur"] = df["Name"].str.split(",").str[0].str.strip().values
    title = df["Name"].str.extract(r",\s*([^\.]+)\.")[0].str.strip()
    d["boy"] = (title == "Master").values
    d["wom"] = (df["Sex"] == "female").values
    d["wc"] = d["boy"] | d["wom"]
    t = df["Ticket"].astype(str)
    d["g"] = (d["sur"] + "|" + df["Pclass"].astype(str).values + "|" + t.str[:-1].values + "|"
              + df["Fare"].astype(str).values + "|" + df["Embarked"].astype(str).values)
    return d


def _build(train, unlabeled):
    allf = pd.concat([train.drop(columns=hk.TARGET_COLS, errors="ignore"), unlabeled], ignore_index=True)
    allf = allf.drop_duplicates(hk.ID_COL)
    a = _prep(allf)
    size = a[a.wc].groupby("g").size().to_dict()
    t = _prep(train)
    t["y"] = train[hk.TARGET_COLS[0]].values
    lab = t[t.wc]
    fate = {}
    for g, i, y in zip(lab.g, lab.id, lab.y):
        fate.setdefault(g, {})[i] = y
    return {"size": size, "fate": fate}


def predict(model, features):
    d = _prep(features)
    out = []
    for g, i, wom, boy in zip(d.g, d.id, d.wom, d.boy):
        p = 1 if wom else 0
        if (wom or boy) and model["size"].get(g, 0) >= 2:
            ys = [y for k, y in model["fate"].get(g, {}).items() if k != i]
            if ys:
                if wom and max(ys) == 0:
                    p = 0
                elif boy and min(ys) == 1:
                    p = 1
        out.append(p)
    return pd.Series(out, index=features.index).astype(int)


def fit(train, unlabeled):
    import numpy as np
    model = _build(train, unlabeled)
    try:
        tr = train.reset_index(drop=True)
        f = np.asarray(hk.folds(tr))
        y = tr[hk.TARGET_COLS[0]].values
        w, g = [], []
        for k in np.unique(f):
            m = _build(tr[f != k], unlabeled)
            te = tr[f == k]
            pw = predict(m, te).values
            pg = (te["Sex"] == "female").astype(int).values
            w.append((pw == y[f == k])); g.append((pg == y[f == k]))
        w = np.concatenate(w).astype(float); g = np.concatenate(g).astype(float)
        d = w - g
        rng = np.random.default_rng(hk.SEED)
        bs = np.array([d[rng.integers(0, len(d), len(d))].mean() for _ in range(2000)])
        hk.report(cv_wcg=w.mean(), cv_gender=g.mean(), cv_diff=d.mean(),
                  p_better=float((bs > 0.01).mean()), p_pos=float((bs > 0).mean()))
        hk.report(cv_mean=w.mean(), cv_std=float(w.std() / np.sqrt(len(w))))
    except Exception as e:
        hk.report(cv_error=str(e)[:200])
    return model
