"""outliers.py ROWS LIB : what the slow layouts have in common. Rank correlation of time with each counter over layouts, and the worst layout against the median one."""
import collections, json, statistics as s, sys
d = collections.defaultdict(lambda: collections.defaultdict(list))
for l in open(sys.argv[1]):
    r = json.loads(l)
    if r['lib'] == sys.argv[2]: d[r['cell']][r['id']].append(r['v'])
def rank(v): o = sorted(range(len(v)), key=v.__getitem__); r = [0]*len(v); [r.__setitem__(j, i) for i, j in enumerate(o)]; return r
print('cell | worst seed | time worst/median | rank corr. of time with L1I misses, branch misses | L1I misses M median, worst | branch misses M median, worst')
for c, g in d.items():
    m = {i: [s.median(z) for z in zip(*v)] for i, v in g.items()}; ids = list(m); T = [m[i][0] for i in ids]; w = ids[T.index(max(T))]; me = [s.median(x[k] for x in m.values()) for k in range(6)]
    co = lambda k: s.correlation(rank(T), rank([m[i][k] for i in ids]))
    print(f'{c} | {w} | {m[w][0]/me[0]:.3f} | {co(3):.2f}, {co(5):.2f} | {me[3]/1e6:.2f}, {m[w][3]/1e6:.2f} | {me[5]/1e6:.2f}, {m[w][5]/1e6:.2f}')
