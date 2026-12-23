"""series.py <ab.jsonl> <campaign id> : cells with several series. The unit is the series, not the pair: `ab` links the program anew for each one, and
where it lands in memory moves a whole series by several percent, which the interval of one series cannot show. Prints the mean of the series
medians with a 95% bootstrap over series, and the verdict of the 3% gate on that interval."""
import collections, json, random, statistics as s, sys
d = collections.defaultdict(list)
for line in open(sys.argv[1]):
    r = json.loads(line)
    if r['campaign_id'] == sys.argv[2]:
        d[r['workload'].replace('.bork.in', ''), r['policy']] += [x['median_ratio'] for x in r.get('series') or [] if x.get('median_ratio')]
rng = random.Random(502)
for (w, p), v in sorted(d.items()):
    if len(v) >= int(sys.argv[3] if len(sys.argv) > 3 else 4):
        b = sorted(s.mean(rng.choices(v, k=len(v))) for _ in range(10000)); lo, hi = b[250], b[9749]
        print(f"{w:26}{p:10} series {len(v):3}  mean {s.mean(v):.4f}  95% {lo:.4f}-{hi:.4f}  median {s.median(v):.4f}  range {min(v):.3f}-{max(v):.3f}  {'PASS' if hi <= 1.03 else 'REGRESSION' if lo > 1.03 else 'UNRESOLVED'}")
