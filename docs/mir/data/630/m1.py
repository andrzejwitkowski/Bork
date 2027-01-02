"""m1.py M1.tsv: the median over the rounds per version and input, and the gates M1 (time) and M4 (peak RSS) of plan section 13.
Exit 1 if one is not held, 75 (BLOCKED) if the two runs of the baseline differ by more than 2.5 %."""
import collections, statistics, sys
t, peak = collections.defaultdict(list), collections.defaultdict(list)
for line in open(sys.argv[1]):
    v, _, i, ms, mb, _ = line.split('\t')
    t[i, v].append(float(ms)); peak[i, v].append(float(mb))
blocked = bad = False
print(f'{"input":16}{"base ms":>10}{"A/A":>8}{"head":>9}   peak MB base, head')
for i in dict.fromkeys(k[0] for k in t):
    m = lambda d, v: statistics.median(d[i, v])
    noise, change, rss = (100 * (m(t, 'again') / m(t, 'base') - 1), 100 * (m(t, 'head') / m(t, 'base') - 1), 100 * (m(peak, 'head') / m(peak, 'base') - 1))
    noisy, fail = abs(noise) > 2.5, change > 5 or rss > 5
    blocked |= noisy; bad |= fail
    print(f'{i:16}{m(t, "base"):10.3f}{noise:+7.1f}%{change:+8.1f}%   {m(peak, "base"):.1f}, {m(peak, "head"):.1f} ({rss:+.1f}%)  {"BLOCKED: noise" if noisy else "FAIL" if fail else "held"}')
sys.exit(75 if blocked else bad)
