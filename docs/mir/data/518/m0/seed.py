"""seed.py measure OUT [LIBS] | table OUT [LIBS] : does the speed depend on the random keys of the hash maps? One file per archive; 16 seeds x 3 runs, and as the noise 16 groups x 3 runs of one seed."""
import sys; sys.path.insert(0, 'docs/mir/data/518/m0'); from m518 import *
CELLS_, LIBS_, N = ['upd/rc', 'churn/rc', 'hcycle/rc', 'vec/rc'], (sys.argv[3] if sys.argv[3:] else 'A,B,D').split(','), 16
if sys.argv[1] == 'measure':
    rng = random.Random(518); link('gnu', sorted({c.split('/')[0] for c in CELLS_}), LIBS_, [0]); os.environ['LD_PRELOAD'] = str(M/'seed.so')
    with open(sys.argv[2], 'w') as o:
        for c in CELLS_:
            memory(); jobs = [(l, kind, g) for l in LIBS_ for kind in ('seeds', 'same') for g in range(N)]
            for r in range(-1, 3):
                rng.shuffle(jobs)
                for l, kind, g in jobs:
                    os.environ['M518_SEED'] = str(1000+g if kind == 'seeds' else 1); v = one(exe('gnu', c.split('/')[0], l, 0), c)
                    if v and r >= 0: o.write(json.dumps([c, l, kind, g, v])+'\n')
            print(c, dict(m0.rejected), flush=True)
else:
    d = collections.defaultdict(lambda: collections.defaultdict(list))
    for x in open(sys.argv[2]): c, l, kind, g, v = json.loads(x); d[c, l, kind][g].append(v)
    print('| cell | archive | time, spread over 16 seeds | the same seed, 16 groups | due to the seed | slowest seed / median | instructions, spread over seeds | same seed |\n|'+'---|'*8)
    for c in CELLS_:
        for l in LIBS_:
            f = lambda kind, k: [s.median(v[k] for v in g) for g in d[c, l, kind].values()]; cv = lambda x: s.stdev(x)/s.fmean(x); a, b = f('seeds', 0), f('same', 0)
            sd = max(0, cv(a)**2-cv(b)**2)**.5; print(f'| {c} | {l} | {100*cv(a):.2f}% | {100*cv(b):.2f}% | {100*sd:.2f}% | {max(a)/s.median(a):.3f} | {100*cv(f("seeds", 2)):.3f}% | {100*cv(f("same", 2)):.3f}% |')
    print('\nSpread: standard deviation of the group medians over their mean. "Due to the seed": what is left after taking the variance of the same seed off; 0 if nothing is.')
