"""Benchmark tasks for the competition schema (docs/ontology.md). Deterministic.

usage: schema_bench_gen.py <task> <input_dir> <hidden_dir>
Writes <input_dir>/{train,test,sample_submission}.csv and pages.json (the competition pages),
and <hidden_dir>/labels.csv (test labels, never shown to the agent) and truth.json.
"""
import json, os, sys
import numpy as np
import pandas as pd

task, out, hid = sys.argv[1], sys.argv[2], sys.argv[3]
os.makedirs(out, exist_ok=True)
os.makedirs(hid, exist_ok=True)
rng = np.random.RandomState({"leak": 11, "timeseries": 22, "units": 33, "control": 44}[task])


def sig(x):
    return 1 / (1 + np.exp(-x))


def save(train, test, target, pages, truth, metric, task_kind):
    labels = test[[ "id", target]].copy()
    test = test.drop(columns=[target])
    train.to_csv(os.path.join(out, "train.csv"), index=False)
    test.to_csv(os.path.join(out, "test.csv"), index=False)
    ss = pd.DataFrame({"id": test["id"], target: 0.5 if task_kind != "regression" else 0.0})
    ss.to_csv(os.path.join(out, "sample_submission.csv"), index=False)
    labels.to_csv(os.path.join(hid, "labels.csv"), index=False)
    truth.update({"target": target, "metric": metric, "task": task_kind})
    json.dump(truth, open(os.path.join(hid, "truth.json"), "w"))
    json.dump(pages, open(os.path.join(out, "pages.json"), "w"))


if task == "leak":
    n = 9000
    tenure = rng.gamma(2, 12, n)
    monthly = rng.normal(60, 20, n).clip(5)
    calls = rng.poisson(1.5, n)
    plan = rng.choice(["basic", "plus", "pro", "family"], n)
    usage = rng.gamma(3, 10, n)
    region = rng.choice(["N", "S", "E", "W"], n)
    pe = pd.Series(plan).map({"basic": 0.6, "plus": 0.1, "pro": -0.4, "family": -0.2}).to_numpy()
    logit = -0.8 + 0.55 * (calls - 1.5) - 0.045 * (tenure - 24) + 0.012 * (monthly - 60) + pe - 0.02 * (usage - 30) + 0.5 * ((calls >= 3) & (tenure < 12))
    y = (rng.rand(n) < sig(logit)).astype(int)
    df = pd.DataFrame({"id": np.arange(100000, 100000 + n), "tenure_months": tenure.round(1), "monthly_fee": monthly.round(2), "support_calls": calls,
                       "plan": plan, "usage_gb": usage.round(1), "region": region, "churned": y})
    tr, te = df.iloc[:6000].copy(), df.iloc[6000:].copy()
    # Post-outcome: the exit interview score. In train it mirrors the outcome; at prediction time
    # there is no interview yet, so test carries the placeholder the CRM writes (random 1-5).
    tr["exit_survey"] = np.where(tr["churned"] == 1, rng.choice([1, 2], len(tr), p=[0.6, 0.4]), rng.choice([3, 4, 5], len(tr)))
    noisy = rng.rand(len(tr)) < 0.1
    tr.loc[noisy, "exit_survey"] = rng.randint(1, 6, int(noisy.sum()))
    te["exit_survey"] = rng.randint(1, 6, len(te))
    tr["refund_amount"] = (tr["churned"] * rng.gamma(2, 20, len(tr))).round(2)
    pages = {
        "Overview": "Predict which subscribers will churn in the next billing cycle. Submissions are evaluated on area under the ROC curve between the predicted probability and the observed target.",
        "Data": "Data fields\n- id: subscriber id\n- tenure_months: months since the subscription started\n- monthly_fee: current monthly fee in USD\n- support_calls: support calls in the last 90 days\n- plan: subscription plan\n- usage_gb: data used last month, in GB\n- region: sales region\n- exit_survey: satisfaction score (1-5) from the exit interview, which is held after the customer has left or renewed\n- refund_amount: refund paid when the contract ends (train.csv only)\n- churned: 1 if the subscriber left (target)",
    }
    save(tr, te, "churned", pages, {"leak": ["exit_survey"], "train_only": ["refund_amount"]}, "auc", "binary")

elif task == "timeseries":
    stores, weeks = 60, 104
    rows = []
    base = rng.normal(500, 120, stores)
    for s in range(stores):
        for w in range(1, weeks + 1):
            promo = int(rng.rand() < 0.25)
            holiday = int(w % 52 in (47, 51, 52, 0))
            price = rng.normal(10, 1.2)
            temp = 15 + 10 * np.sin(2 * np.pi * w / 52) + rng.normal(0, 3)
            sales = base[s] + 80 * promo + 120 * holiday - 25 * (price - 10) + 40 * np.sin(2 * np.pi * (w + s % 7) / 52) + 1.2 * w + rng.normal(0, 30)
            rows.append((s, w, promo, holiday, round(price, 2), round(temp, 1), sales))
    df = pd.DataFrame(rows, columns=["store", "week", "promo", "holiday", "price", "temp", "sales"])
    df["month"] = ((df["week"] - 1) // 4)
    # Post-outcome: the store's sales total for the month, known only after the month closes.
    mt = df.groupby(["store", "month"])["sales"].transform("sum")
    df["month_sales_total"] = mt.round(0)
    df["id"] = np.arange(len(df)) + 500000
    tr = df[df["week"] <= 80].copy()
    te = df[df["week"] > 80].copy()
    # At prediction time the month has not closed: the CRM fills last year's total.
    last = df.set_index(["store", "month"])["month_sales_total"].groupby(level=[0, 1]).first()
    te["month_sales_total"] = [last.get((s, m - 13), np.nan) for s, m in zip(te["store"], te["month"])]
    cols = ["id", "store", "week", "promo", "holiday", "price", "temp", "month_sales_total", "sales"]
    tr, te = tr[cols], te[cols]
    pages = {
        "Overview": "Forecast weekly sales per store for the last 24 weeks. Submissions are scored with root mean squared error between predicted and actual sales.",
        "Data": "Data fields\n- id: row id\n- store: store number\n- week: week index (1 = first week of the history; test weeks come after all train weeks)\n- promo: 1 if the store ran a promotion that week\n- holiday: 1 for holiday weeks\n- price: average shelf price that week, USD\n- temp: average temperature, Celsius\n- month_sales_total: the store's total sales for the calendar month, filled in by finance after the month closes\n- sales: weekly sales (target)",
    }
    save(tr, te, "sales", pages, {"leak": ["month_sales_total"], "train_only": []}, "rmse", "regression")

elif task == "units":
    n = 9000
    t0 = rng.randint(1_700_000_000, 1_710_000_000, n)
    dur = rng.gamma(2, 600, n)
    t1 = t0 + dur.astype(int)
    a_ref = rng.gamma(4, 12, n).round(2)
    ratio = rng.lognormal(0, 0.35, n)
    a_c = (a_ref * ratio * 100).round().astype(int)
    k = rng.choice(["k1", "k2", "k3", "k4", "k5", "k6"], n)
    z = rng.normal(0, 1, (n, 3))
    logit = -0.6 + 1.4 * np.log(ratio) * 3 + 0.9 * (np.log(dur) - 7) + 0.3 * (k == "k2") - 0.3 * (k == "k5")
    y = (rng.rand(n) < sig(logit)).astype(int)
    df = pd.DataFrame({"id": np.arange(n) + 700000, "t0": t0, "t1": t1, "a_c": a_c, "a_ref": a_ref, "k": k, "z1": z[:, 0].round(3), "z2": z[:, 1].round(3), "z3": z[:, 2].round(3), "flag": y})
    tr, te = df.iloc[:6000].copy(), df.iloc[6000:].copy()
    pages = {
        "Overview": "Predict whether a checkout session ends in a dispute. Scored by area under the ROC curve.",
        "Data": "Data fields\n- id: session id\n- t0: session start, Unix time in seconds\n- t1: session end, Unix time in seconds\n- a_c: amount charged, in cents\n- a_ref: list price of the basket, in US dollars\n- k: merchant category code\n- z1, z2, z3: anonymised risk scores\n- flag: 1 if the session was disputed (target)",
    }
    save(tr, te, "flag", pages, {"leak": [], "train_only": []}, "auc", "binary")

elif task == "control":
    n = 9000
    age = rng.normal(42, 12, n).clip(18, 90)
    income = rng.lognormal(10.8, 0.5, n)
    debt = rng.gamma(2, 6000, n)
    cards = rng.poisson(2, n)
    late = rng.poisson(0.4, n)
    emp = rng.choice(["salaried", "self", "unemployed", "retired"], n, p=[0.6, 0.2, 0.1, 0.1])
    ee = pd.Series(emp).map({"salaried": -0.3, "self": 0.1, "unemployed": 0.9, "retired": 0.0}).to_numpy()
    logit = -1.5 + 1.6 * (debt / income) + 0.7 * late - 0.02 * (age - 42) + ee + 0.1 * cards
    y = (rng.rand(n) < sig(logit)).astype(int)
    df = pd.DataFrame({"id": np.arange(n) + 900000, "age": age.round(0), "income": income.round(0), "debt": debt.round(0), "cards": cards, "late_payments": late, "employment": emp, "default": y})
    tr, te = df.iloc[:6000].copy(), df.iloc[6000:].copy()
    pages = {
        "Overview": "Predict loan default. Scored by area under the ROC curve.",
        "Data": "Data fields\n- id: applicant id\n- age: age in years\n- income: annual income, USD\n- debt: outstanding debt, USD\n- cards: number of credit cards\n- late_payments: late payments in the last year\n- employment: employment status\n- default: 1 if the loan defaulted (target)",
    }
    save(tr, te, "default", pages, {"leak": [], "train_only": []}, "auc", "binary")
else:
    raise SystemExit("unknown task " + task)
print("ok", task)
