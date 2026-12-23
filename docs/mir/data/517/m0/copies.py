"""copies.py OUT : is a slow layout of the PGO runtime slow because of the order of its functions or because of the file? Bad and median seed, the original and 8 fresh copies, 5 runs."""
import json, os, random, shutil, statistics as s, sys
sys.path.insert(0, os.path.dirname(__file__)); from m0 import M, exe, run
rng = random.Random(3); d = {}; jobs = []
rows = {}
for l in open(M/'c_shuf.jsonl'):
    r = json.loads(l)
    if r['lib'] == 'D': rows.setdefault(r['cell'], {}).setdefault(r['id'], []).append(r['v'][0])
for c, bad in (('phased/rc', '3'), ('churn/rc', '17'), ('upd/rc', '10'), ('noalloc/rc', '9')):
    m = {i: s.median(v) for i, v in rows[c].items()}; mid = sorted(m, key=m.get)[10]
    for kind, i in (('bad', bad), ('median', mid)):
        f = exe('shuf', c.split('/')[0], 'D', i); jobs.append((c, kind, i, 'original', f))
        for k in range(8): g = M/f'x/cp-{f.name}-{k}'; shutil.copy(f, g); jobs.append((c, kind, i, k, g))
for _ in range(5):
    rng.shuffle(jobs)
    for c, kind, i, k, f in jobs:
        v = run(f, c, c.split('/')[1])
        if v: d.setdefault((c, kind, i), {}).setdefault(k, []).append(v)
json.dump([[*k, g] for k, g in d.items()], open(sys.argv[1], 'w'))
print('cell | seed | campaign ms | original now | copies: median, min-max | L1I misses M of copies, min-max')
for (c, kind, i), g in sorted(d.items()):
    t = {k: s.median(x[0] for x in v)/1e6 for k, v in g.items()}; cp = [t[k] for k in t if k != 'original']; mi = [s.median(x[3] for x in g[k])/1e6 for k in g if k != 'original']
    print(f"{c} | {kind} {i} | {s.median(rows[c][i])/1e6:.1f} | {t['original']:.1f} | {s.median(cp):.1f}, {min(cp):.1f}-{max(cp):.1f} | {min(mi):.1f}-{max(mi):.1f}")
