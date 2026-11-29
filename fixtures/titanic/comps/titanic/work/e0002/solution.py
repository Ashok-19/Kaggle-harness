import numpy as np, pandas as pd, hk
from sklearn.ensemble import GradientBoostingClassifier

def _feat(df, ref):
    d = pd.DataFrame(index=df.index)
    t = df.Name.str.extract(r',\s*([^\.]+)\.')[0].str.strip()
    t = t.replace({'Mlle':'Miss','Ms':'Miss','Mme':'Mrs'})
    t = t.where(t.isin(['Mr','Mrs','Miss','Master']), 'Rare')
    d['title'] = t.map({'Mr':0,'Mrs':1,'Miss':2,'Master':3,'Rare':4})
    d['sex'] = (df.Sex=='female').astype(int)
    d['pclass'] = df.Pclass
    d['fam'] = df.SibSp + df.Parch + 1
    d['sib'] = df.SibSp; d['par'] = df.Parch
    d['alone'] = (d.fam==1).astype(int)
    deck = df.Cabin.fillna('U').str[0]
    d['deck'] = deck.map({c:i for i,c in enumerate('UABCDEFGT')}).fillna(0)
    d['hascabin'] = df.Cabin.notna().astype(int)
    d['emb'] = df.Embarked.map({'S':0,'C':1,'Q':2}).fillna(0)
    g = ref['g']
    key = list(zip(df.Pclass, d.title))
    d['age'] = [a if pd.notna(a) else g['age'].get(k, g['age_all']) for a,k in zip(df.Age, key)]
    d['fare'] = [f if pd.notna(f) else g['fare'].get(p, g['fare_all']) for f,p in zip(df.Fare, df.Pclass)]
    d['fpp'] = d.fare / d.fam
    return d

def _ref(df):
    t = _feat_title(df)
    tmp = pd.DataFrame({'p':df.Pclass,'t':t,'a':df.Age,'f':df.Fare})
    return {'g': {'age': tmp.groupby(['p','t']).a.median().dropna().to_dict(),
                  'age_all': float(df.Age.median()),
                  'fare': tmp.groupby('p').f.median().dropna().to_dict(),
                  'fare_all': float(df.Fare.median())}}

def _feat_title(df):
    t = df.Name.str.extract(r',\s*([^\.]+)\.')[0].str.strip()
    t = t.replace({'Mlle':'Miss','Ms':'Miss','Mme':'Mrs'})
    t = t.where(t.isin(['Mr','Mrs','Miss','Master']), 'Rare')
    return t.map({'Mr':0,'Mrs':1,'Miss':2,'Master':3,'Rare':4})


def _sur(df):
    return df.Name.str.split(',').str[0].str.strip() + '_' + df.Pclass.astype(str)

def _enc(tr, ytr, ap, prior, k=2.0):
    out = np.full((len(ap), 2), prior); out[:,1] = 0
    tmp = pd.DataFrame({'s': _sur(tr).values, 'y': ytr}).groupby('s').y.agg(['sum','count'])
    d = {a: (r['sum'], r['count']) for a, r in tmp.iterrows()}
    for i, a in enumerate(_sur(ap).values):
        if a in d:
            sm, c = d[a]
            out[i,0] = (sm + k*prior)/(c + k); out[i,1] = c
    return out

def _oof(tr, ytr, f):
    prior = ytr.mean(); out = np.zeros((len(tr), 2))
    for k in np.unique(f):
        m = f == k
        out[m] = _enc(tr[~m], ytr[~m], tr[m], prior)
    return out

def _addtk(X, df, ref):
    X = X.copy()
    X['tks'] = df.Ticket.map(ref['tk']).fillna(1).values
    X['tks_fam'] = np.maximum(X['tks'], X['fam'])
    return X

def _mk():
    return GradientBoostingClassifier(n_estimators=150, max_depth=3, learning_rate=0.05,
                                      subsample=0.8, random_state=hk.SEED)

def _folds(df):
    try:
        return np.asarray(hk.folds(df))
    except Exception:
        return np.arange(len(df)) % 5

def fit(train, unlabeled):
    hk.seed_everything()
    train = train.reset_index(drop=True)
    ref = _ref(train)
    allx = pd.concat([train[['Ticket']], unlabeled[['Ticket']]], ignore_index=True)
    ref['tk'] = allx.Ticket.value_counts().to_dict()
    X0 = _addtk(_feat(train, ref), train, ref); y = train[hk.TARGET_COLS[0]].values
    f = _folds(train)
    def mat(tr_idx, ap_idx):
        tr = train.iloc[tr_idx]; ytr = y[tr_idx]
        A = X0.iloc[tr_idx].copy(); A[['fs','fn']] = _oof(tr, ytr, f[tr_idx])
        B = X0.iloc[ap_idx].copy(); B[['fs','fn']] = _enc(tr, ytr, train.iloc[ap_idx], ytr.mean())
        return A, B
    try:
        accs = []
        for k in np.unique(f):
            tri = np.where(f!=k)[0]; vai = np.where(f==k)[0]
            A, B = mat(tri, vai)
            accs.append((_mk().fit(A, y[tri]).predict(B) == y[vai]).mean())
        hk.report(cv_mean=float(np.mean(accs)), cv_std=float(np.std(accs)))
    except Exception as e:
        hk.report(cv_error=str(e)[:100])
    idx = np.arange(len(train))
    A, _ = mat(idx, idx[:1])
    return {'m': _mk().fit(A, y), 'ref': ref, 'tr': train, 'y': y}

def predict(model, features):
    ref = model['ref']; features = features.reset_index(drop=True)
    X = _addtk(_feat(features, ref), features, ref)
    X[['fs','fn']] = _enc(model['tr'], model['y'], features, model['y'].mean())
    return model['m'].predict(X).astype(int)
