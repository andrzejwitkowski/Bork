"""files.py copies OUT | slow OUT | tables COPIES SLOW : speed of identical files (GATES.md, 2 and 3). M = work dir of ../m0."""
import collections, json, math, os, random, shutil, statistics as s, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '../m0')); from m0 import M, exe, link, run
CELLS = ['upd/rc', 'upd/tracing', 'churn/rc', 'noalloc/rc', 'fanout/rc', 'phased/rc', 'scc/rc', 'hcycle/rc']
rng = random.Random(2)
def evict(f):
    fd = os.open(f, os.O_RDONLY); os.fsync(fd); os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED); os.close(fd)
def measure(o, jobs, runs):
    for r in range(-1, runs):
        rng.shuffle(jobs)
        for key, f in jobs:
            v = run(f, key[0], key[0].split('/')[1])
            if v and r >= 0: o.write(json.dumps([*key, v])+'\n')
def copies(out):
    link('gnu', sorted({c.split('/')[0] for c in CELLS}), ['A', 'P'], [0])
    with open(out, 'w') as o:
        for c in CELLS:
            jobs = []
            for l in 'AP':
                f = exe('gnu', c.split('/')[0], l, 0)
                for k in range(30): g = M/f'x/cp-{l}-{k}'; shutil.copy(f, g); jobs.append(((c, l, k), g))
            measure(o, jobs, 3); print(c, flush=True)
def slow_cases():
    d = collections.defaultdict(list)
    for l in open(M/'c_shuf.jsonl'):
        r = json.loads(l)
        if r['lib'] == 'D' and r['cell'] not in ('arena/off', 'sort/off'): d[r['cell'], r['id']].append(r['v'][0])
    med = {k: s.median(v) for k, v in d.items()}; cell = collections.defaultdict(list)
    for (c, _), v in med.items(): cell[c].append(v)
    return [(c, i, v, s.median(cell[c])) for (c, i), v in med.items() if v > 1.05*s.median(cell[c])]
def slow(out):
    with open(out, 'w') as o:
        for c, i, then, usual in slow_cases():
            f = exe('shuf', c.split('/')[0], 'D', i); key = (c, i, then, usual); jobs = [((*key, 'original', 0), f)]
            for k in range(6): g = M/f'x/sl-{k}'; shutil.copy(f, g); jobs.append(((*key, 'copy', k), g))
            measure(o, jobs, 3)
            for k in range(6): evict(f); measure(o, [((*key, 'evicted', k), f)], 3)
            o.flush(); print(c, i, flush=True)
def wilson(k, n, z=1.96):
    p = k/n; m = (p+z*z/2/n)/(1+z*z/n); h = z*math.sqrt(p*(1-p)/n+z*z/4/n/n)/(1+z*z/n); return max(0, m-h), min(1, m+h)
def tables(a, b):
    d = collections.defaultdict(lambda: collections.defaultdict(list))
    for l in open(a): c, l_, k, v = json.loads(l); d[c, l_][k].append(v)
    q = lambda v, p: sorted(v)[min(len(v)-1, math.ceil(p*len(v))-1)]
    print('## 30 copies of one standard link\n\n| cell | archive | median ms | p95 / median | max / median | slow files | noise in one file | L1I misses M, median, slowest file |\n|---|---|---|---|---|---|---|---|'); n = collections.Counter(); tot = collections.Counter()
    for (c, l), g in d.items():
        m = {k: s.median(x[0] for x in v) for k, v in g.items()}; t = s.median(m.values()); k = sum(x > 1.05*t for x in m.values()); n[l] += k; tot[l] += len(m); w = max(m, key=m.get)
        noise = s.median(max(x[0] for x in v)/min(x[0] for x in v)-1 for v in g.values()); mi = {k_: s.median(x[3] for x in v)/1e6 for k_, v in g.items()}
        print(f'| {c} | {l} | {t/1e6:.1f} | {q(list(m.values()), .95)/t:.3f} | {max(m.values())/t:.3f} | {k} of {len(m)} | {100*noise:.1f}% | {s.median(mi.values()):.2f}, {mi[w]:.2f} |')
    for l in n | tot: print(f'\n{l}: {n[l]} slow of {tot[l]}, {100*n[l]/tot[l]:.1f}% (95% {100*wilson(n[l], tot[l])[0]:.1f}-{100*wilson(n[l], tot[l])[1]:.1f}%)')
    d = collections.defaultdict(lambda: collections.defaultdict(list))
    for l in open(b): c, i, then, usual, kind, k, v = json.loads(l); d[c, i, then, usual][kind, k].append(v[0])
    print('\n## The slow cases of M0, ms\n\n| cell | order | median of the cell in M0 | this file in M0 | the file now | 6 copies: median, range | the file after each of 6 evictions: median, range |\n|---|---|---|---|---|---|---|')
    for (c, i, then, usual), g in d.items():
        m = {k: s.median(v)/1e6 for k, v in g.items()}; f = lambda kind: (lambda x: f'{s.median(x):.1f}, {min(x):.1f}-{max(x):.1f}')([v for (kd, _), v in m.items() if kd == kind])
        print(f"| {c} | {i} | {usual/1e6:.1f} | {then/1e6:.1f} | {m['original', 0]:.1f} | {f('copy')} | {f('evicted')} |")
if __name__ == '__main__': {'copies': copies, 'slow': slow, 'tables': tables}[sys.argv[1]](*sys.argv[2:])
