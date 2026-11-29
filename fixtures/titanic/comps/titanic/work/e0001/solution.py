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

def _mk():
    return GradientBoostingClassifier(n_estimators=150, max_depth=3, learning_rate=0.05,
                                      subsample=0.8, random_state=hk.SEED)

def fit(train, unlabeled):
    hk.seed_everything()
    ref = _ref(train)
    X = _feat(train, ref); y = train[hk.TARGET_COLS[0]].values
    try:
        f = hk.folds(train); accs = []
        for k in np.unique(f):
            m = _mk().fit(X[f!=k], y[f!=k])
            accs.append(((m.predict(X[f==k])==y[f==k]).mean()))
        hk.report(cv_mean=float(np.mean(accs)), cv_std=float(np.std(accs)))
    except Exception as e:
        hk.report(cv_error=str(e)[:100])
    return {'m': _mk().fit(X, y), 'ref': ref}

def predict(model, features):
    X = _feat(features, model['ref'])
    return model['m'].predict(X).astype(int)
