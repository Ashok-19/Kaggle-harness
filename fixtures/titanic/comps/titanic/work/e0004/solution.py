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


def fit(train, unlabeled):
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
