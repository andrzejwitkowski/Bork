"""rare.py link|run LIBS PAIRS N : rare.c over placements 1-21, N runs each, medians; ratios with their 95% intervals as `m518.py table ... unpaired`. PAIRS variant:base,..."""
import sys; sys.path.insert(0, 'docs/mir/data/518/m0'); from m518 import *
from math import exp, log
CASES = 'many 1000 40', 'many 100 400', 'seen 1000 10', 'seen 100 100', 'seen 14 700'; libs, ids = sys.argv[2].split(','), range(1, 22); rng = random.Random(518); d = collections.defaultdict(list)
if sys.argv[1] == 'link': m0.sh(['clang', '-O2', '-c', 'docs/mir/data/518/m2/rare.c', '-o', M/'o/rare.base.o']); [x.unlink() for x in (M/'x').glob('rare-*')]; link('shuf', ['rare'], libs, ids); sys.exit()
print('| case | '+' | '.join(f'{l}, ns per arena' for l in libs)+' | '+' | '.join(sys.argv[3].replace(':', ' / ').split(','))+' |\n|'+'---|'*(1+len(libs)+len(sys.argv[3].split(','))))
for c in CASES:
    jobs = [(l, i) for l in libs for i in ids]
    for r in range(int(sys.argv[4])):
        rng.shuffle(jobs)
        for l, i in jobs:
            q = subprocess.run(['taskset', '-c', str(m0.CPU), exe('shuf', 'rare', l, i), *c.split()], capture_output=True, text=True, env={**os.environ, 'BORK_ADAPTIVE_GC': 'rc'}); assert q.returncode == 0, q.stderr[-300:]; d[c, l, i].append(float(q.stdout))
    v = {l: [log(s.median(d[c, l, i])) for i in ids] for l in libs}; out = []
    for p in sys.argv[3].split(','):
        a, b = p.split(':'); lo, hi = interval(lambda r: s.fmean(r.choices(v[a], k=21))-s.fmean(r.choices(v[b], k=21))); out.append(f'{exp(s.fmean(v[a])-s.fmean(v[b])):.3f} ({exp(lo):.3f}-{exp(hi):.3f})')
    print(f'| {c} | '+' | '.join(f'{exp(s.fmean(v[l])):.1f}' for l in libs)+' | '+' | '.join(out)+' |', flush=True)
