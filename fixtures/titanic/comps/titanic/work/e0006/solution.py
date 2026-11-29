import pandas as pd
import hk
try:
    from sklearn.tree import DecisionTreeClassifier
except Exception:
    DecisionTreeClassifier = None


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


def _feats(df, tk):
    t = df["Ticket"].astype(str)
    n = t.map(tk).fillna(1).clip(lower=1)
    fs = (df["SibSp"] + df["Parch"] + 1)
    age = df["Age"].fillna(df["Age"].median() if df["Age"].notna().any() else 28)
    return pd.DataFrame({"fs": fs.values, "emb": (df["Embarked"] == "S").astype(int).values,
                         "fpp": (df["Fare"].fillna(8) / n).values,
                         "age": pd.cut(age, [-1, 12, 30, 200], labels=False).values})


def _base(model, features):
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


def _fit(train, unlabeled):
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
    m = {"size": size, "fate": fate, "tk": allf["Ticket"].astype(str).value_counts().to_dict(),
         "tree": None, "flip": set()}
    if DecisionTreeClassifier is not None:
        b = _base(m, train)
        sel = ((train["Sex"] == "female") & (train["Pclass"] == 3) & (b == 1)).values
        if sel.sum() >= 20:
            X = _feats(train[sel], m["tk"])
            y = train[hk.TARGET_COLS[0]].values[sel]
            tr = DecisionTreeClassifier(max_depth=2, min_samples_leaf=8, random_state=hk.SEED).fit(X, y)
            leaf = tr.apply(X)
            for l in set(leaf):
                mk = leaf == l
                if mk.sum() >= 8 and (1 - y[mk].mean()) >= 0.6:
                    m["flip"].add(l)
            m["tree"] = tr
    return m


def fit(train, unlabeled):
    m = _fit(train, unlabeled)
    try:
        import numpy as np
        f = np.asarray(hk.folds(train))
        y = train[hk.TARGET_COLS[0]].values
        r = []
        for k in np.unique(f):
            tr, va = train[f != k], train[f == k]
            mm = _fit(tr, unlabeled)
            p1 = predict(mm, va).values
            mm["tree"] = None
            p0 = predict(mm, va).values
            r.append(((p1 == y[f == k]).sum(), (p0 == y[f == k]).sum(), len(va)))
        r = np.array(r)
        hk.report(cv_tree=r[:, 0].sum() / r[:, 2].sum(), cv_wcg=r[:, 1].sum() / r[:, 2].sum(),
                  cv_net_rows=int(r[:, 0].sum() - r[:, 1].sum()))
    except Exception as e:
        hk.report(cv_error=str(e)[:100])
    return m


def predict(model, features):
    p = _base(model, features)
    tr = model.get("tree")
    if tr is not None and model["flip"]:
        sel = ((features["Sex"] == "female") & (features["Pclass"] == 3) & (p == 1)).values
        if sel.any():
            leaf = tr.apply(_feats(features[sel], model["tk"]))
            fl = [l in model["flip"] for l in leaf]
            idx = p.index[sel][fl]
            p.loc[idx] = 0
    return p.astype(int)
