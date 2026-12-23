"""table.py ROWS BASE [paired] : per cell and variant, time and cycles against BASE over layouts (unit = layout, 95% bootstrap), and the spread (GATES.md)."""
import collections, json, math, random, statistics as s, sys
d = collections.defaultdict(lambda: collections.defaultdict(list)); base = sys.argv[2]; paired = 'paired' in sys.argv
for l in open(sys.argv[1]): r = json.loads(l); d[r['cell'], r['lib']][r['id']].append(r['v'])
med = {k: {i: [s.median(z) for z in zip(*v)] for i, v in g.items()} for k, g in d.items()}
rng = random.Random(517); q = lambda v, p: sorted(v)[min(len(v)-1, int(p*len(v)))]
def quant(v, p): v = sorted(v); x = p*(len(v)-1); i = int(x); return v[i]+(v[min(i+1, len(v)-1)]-v[i])*(x-i)
spread = lambda v: (quant(v, .9)-quant(v, .1))/s.median(v)
def ratio(a, b, k):  # geometric mean of the layouts, a / b
    if paired: L = [math.log(a[i][k]/b[i][k]) for i in a]; boot = [s.fmean(rng.choices(L, k=len(L))) for _ in range(2000)]; m = s.fmean(L)
    else:
        A, B = [math.log(x[k]) for x in a.values()], [math.log(x[k]) for x in b.values()]; m = s.fmean(A)-s.fmean(B)
        boot = [s.fmean(rng.choices(A, k=len(A)))-s.fmean(rng.choices(B, k=len(B))) for _ in range(2000)]
    return math.exp(m), math.exp(q(boot, .025)), math.exp(q(boot, .975))
print('| cell | variant | layouts | time / base, 95% | 3% gate | cycles | instructions | spread | max/min-1 | noise in one file | L1I misses M |\n|---|---|---|---|---|---|---|---|---|---|---|')
agg = collections.defaultdict(dict)
for (c, l), m in med.items():
    b = med[c, base]; t, lo, hi = ratio(m, b, 0); agg[l][c] = t; T = [x[0] for x in m.values()]
    noise = s.median((max(y[0] for y in v)/min(y[0] for y in v)-1) for v in d[c, l].values())
    v = '-' if l == base else 'PASS' if hi <= 1.03 else 'FAIL' if lo > 1.03 else 'UNRESOLVED'
    print(f'| {c} | {l} | {len(m)} | {t:.3f} ({lo:.3f}-{hi:.3f}) | {v} | {ratio(m, b, 1)[0]:.3f} | {ratio(m, b, 2)[0]:.3f} | {100*spread(T):.1f}% | {100*(max(T)/min(T)-1):.1f}% | {100*noise:.1f}% | {s.median(x[3] for x in m.values())/1e6:.2f} |')
own = {'arena/off', 'sort/off', 'smallfns/off', 'bigcode/off'}
print('\naggregate (GATES.md), geometric mean of time:', {l: round(math.exp(s.fmean(math.log(t) for c, t in g.items() if c not in own)), 4) for l, g in agg.items() if set(g)-own})
