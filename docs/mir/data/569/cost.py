"""cost.py COST.tsv: the median over the rounds of the median of a round, per version and input, and the gates of section 9 of the plan. Exit 1 if one is not held, 75 (BLOCKED) if the two
runs of the baseline differ by more than 2.5 %.
`kmin`, if it is there, is K that never takes a reader up again: wrong, and as fast as K could get with a perfect knowledge of who reads what."""
import collections, statistics, sys
t, peak = collections.defaultdict(list), {}
for l in open(sys.argv[1]):
    v, _, i, _, m, *_, p = l.rstrip('\n').split('\t'); t[i, v].append(float(m)); peak[i, v] = max(peak.get((i, v), 0), float(p))
m = {k: statistics.median(x) for k, x in t.items()}; blocked = bad = False
print(f'{"input":16}{"base ms":>10}{"A/A":>8}{"r3":>9}{"k":>9}{"k/r3":>9}   peak MB base, r3, k')
for i in dict.fromkeys(k[0] for k in m):
    rel = lambda a, b: 100 * (m[i, a] / m[i, b] - 1)
    old = i in ('corpus0', 'chain4000', 'self1000'); noisy = abs(rel('again', 'base')) > 2.5
    fail = rel('k', 'r3') > 5 or old and (rel('r3', 'base') > 5 or rel('k', 'base') > 5)
    blocked |= noisy; bad |= fail
    extra = f'  kmin/r3 {rel("kmin", "r3"):+.1f}%' if (i, 'kmin') in m else ''
    print(f'{i:16}{m[i, "base"]:10.3f}{rel("again", "base"):+7.1f}%{rel("r3", "base"):+8.1f}%{rel("k", "base"):+8.1f}%{rel("k", "r3"):+8.1f}%   {peak[i, "base"]:.0f}, {peak[i, "r3"]:.0f}, {peak[i, "k"]:.0f}  {"BLOCKED: noise" if noisy else "FAIL" if fail else "held"}{"" if old else " (base: reported only)"}{extra}')
sys.exit(75 if blocked else bad)
