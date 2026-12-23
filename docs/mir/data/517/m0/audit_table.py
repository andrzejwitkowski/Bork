import json, sys, statistics as s, collections
d = collections.defaultdict(lambda: collections.defaultdict(list))
for l in open(sys.argv[1]): x = json.loads(l); d[x[1], x[0]][x[2]].append(x[4])
print('cell | source | time ms | between groups: max/min-1 | within a group: median of (max/min-1) | cycles between | instructions between | L1I misses M, min-max of groups')
for (c, src), g in d.items():
    m = [[s.median(z) for z in zip(*v)] for v in g.values()]; sp = lambda k: f'{100*(max(x[k] for x in m)/min(x[k] for x in m)-1):.1f}%'
    w = s.median(max(y[0] for y in v)/min(y[0] for y in v)-1 for v in g.values())
    print(f'{c} | {src} | {s.median(x[0] for x in m)/1e6:.1f} | {sp(0)} | {100*w:.1f}% | {sp(1)} | {sp(2)} | {min(x[3] for x in m)/1e6:.2f}-{max(x[3] for x in m)/1e6:.2f}')
