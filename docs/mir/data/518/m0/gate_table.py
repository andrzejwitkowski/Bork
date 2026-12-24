import json, os, sys, collections, statistics as s
d=collections.defaultdict(list)
for f in sys.argv[1:]:
    for l in open(f):
        r=json.loads(l); d[r['lib'],int(r['v'][1]),int(r['v'][0])].append(r['v'])
print('| archive | one of | arenas | gate opening ms (min-max) | ns per arena | peak RSS over before KB |\n|---|---|---|---|---|---|')
for (l,k,n),v in sorted(d.items(), key=lambda x:(x[0][1],x[0][0],x[0][2])):
    g=[x[3]-x[4] for x in v]; print(f"| {l} | {k} | {n} | {s.median(g):.3f} ({min(g):.3f}-{max(g):.3f}) | {s.median(g)*1e6/n:.1f} | {s.median(x[6]-x[5] for x in v):.0f} |")
