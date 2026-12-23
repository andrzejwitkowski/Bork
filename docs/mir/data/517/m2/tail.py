"""tail.py COPIES : files of P against the median file of A: mean with a 95% bootstrap over files, p95, worst, and how many are slower than A."""
import collections, json, math, os, random, statistics as s, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__))); from files import wilson
d = collections.defaultdict(lambda: collections.defaultdict(list)); r = random.Random(1); n = [0, 0, 0]
for l in open(sys.argv[1]): c, a, k, v = json.loads(l); d[c, a][k].append(v[0])
base, others = sys.argv[2] if sys.argv[2:] else 'A', sorted({a for _, a in d})
print(f'| cell | archive | mean / {base}, 95% over files | p95 / median of {base} | worst / median of {base} | files over 1.03 |\n|---|---|---|---|---|---|'); tot = collections.defaultdict(lambda: [0, 0])
for (c, a), g in d.items():
    if a == base: continue
    A, P = [s.median(v) for v in d[c, base].values()], [s.median(v) for v in g.values()]; m = s.median(A)
    b = sorted(s.fmean(r.choices(P, k=len(P)))/s.fmean(r.choices(A, k=len(A))) for _ in range(4000)); k = sum(x > 1.03*m for x in P); tot[a][0] += k; tot[a][1] += len(P)
    print(f'| {c} | {a} | {s.fmean(P)/s.fmean(A):.3f} ({b[100]:.3f}-{b[3899]:.3f}) | {sorted(P)[math.ceil(.95*len(P))-1]/m:.3f} | {max(P)/m:.3f} | {k} of {len(P)} |')
for a, (k, t) in tot.items(): w = wilson(k, t); print(f'\n{a}: {k} of {t} files more than 3% slower than the median file of {base}: {100*k/t:.1f}% (95% {100*w[0]:.1f}-{100*w[1]:.1f}%)')
