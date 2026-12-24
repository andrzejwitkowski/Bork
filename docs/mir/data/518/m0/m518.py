"""m518.py: programs and measurements of #518 M0 (definitions: GATES.md). Run from the repo root, M = work dir. Reuses ../../517/m0/m0.py.
  objects                       program objects from `bork build`, once
  count LIBS [places]           operations per map (and place) and iteration, archives built with --cfg count
  rounds OUT CELLS LIBS N       N rounds of fresh copies, paired; CELLS program/policy[/K/WORK]
  orders OUT CELLS LIBS IDS N   random orders of the runtime's functions; pads OUT ... program offsets
  gate OUT LIBS NS STEP RUNS    opening of the gate (gate.c)
  rss CELLS LIBS                peak RSS and pauses, medians
  table OUT KIND PAIRS          tables; PAIRS variant:base
"""
import collections, json, os, pathlib, random, re, shutil, statistics as s, subprocess, sys, time
sys.path.insert(0, 'docs/mir/data/517/m0'); import m0
from m0 import M, W, P, exe, link, objects
E = W+'extra/'
# name: template, substitutions at the measured size, substitutions at the two counting sizes (their difference is one steady iteration)
Q = {
    'upd': (W+'op_ref_update.bork.in', 'L', 250000, 1000, 2000), 'pre': ('docs/mir/data/518/m0/op_ref_pregate.bork.in', 'L', 300000, 1000, 2000),
    'pop': (E+'op_ref_pop.bork.in', 'L', 100000, 1000, 2000), 'churn': (W+'adaptive_churn.bork.in', 'REP', 100000, 1000, 2000),
    'noalloc': (W+'adaptive_churn_noalloc.bork.in', 'REP', 80000, 1000, 2000), 'phased': (E+'repeat_decrement_phased.bork.in', 'REP', 5000, 100, 200, {'N': 30000}),
    'vec': (E+'dynamic_vec_phased.bork.in', 'REP', 100, 50, 100, {'N': 3000}), 'vect': (E+'dynamic_vec_phased.bork.in', 'REP', 100, 50, 100, {'N': 1000}),  # for tracing, which is quadratic in N
    'hcycle': (E+'http_cycle_dynamic.bork.in', 'REP', 300, 100, 200, {'N': 3000}),
    'hlex': (E+'http_cycle_lexical.bork.in', 'REP', 100000, 1000, 2000, {'N': 3000}), 'fanout': (W+'adaptive_fanout.bork.in',), 'arena': (W+'arena_baseline.bork.in', 'REP', 900, 1, 2),
}
P.clear()
for n, (t, *a) in Q.items():
    if not a: P[n] = (t, {}); continue
    key, big, c1, c2, *more = a; more = more[0] if more else {}
    P[n] = (t, {key: big, **more}); P[n+'.1'] = (t, {key: c1, **more}); P[n+'.2'] = (t, {key: c2, **more})
MAPS = ['controls', 'D', 'candidates', 'S', 'many', 'seen', 'RUNTIME']
def counted(prog, lib, pol, **env):
    """(map, op, place) -> calls, hits, hashes, capacity changes; and the size histogram."""
    link('gnu', [prog], [lib], [0]); d, z = {}, {}
    r = subprocess.run([exe('gnu', prog, lib, 0)], capture_output=True, text=True, timeout=300, env={**os.environ, 'BORK_ADAPTIVE_GC': pol, **env}); assert r.returncode == 0, r.stderr[-500:]
    for l in r.stderr.splitlines():
        w = l.split()
        if w[:1] == ['m518']: d[w[1], w[2], w[3]] = list(map(int, w[4:]))
        if w[:1] == ['m518size']: z[w[1], int(w[2])] = int(w[3])
    return d, z
def per_iteration(prog, lib, pol, **env):
    """Difference of the two counting sizes, per iteration; programs without a loop: the whole run per arena."""
    if len(Q[prog]) < 3: d, z = counted(prog, lib, pol, **env); return {k: [x/100001 for x in v] for k, v in d.items()}
    a, b = counted(prog+'.1', lib, pol, **env)[0], counted(prog+'.2', lib, pol, **env)[0]; n = Q[prog][4]-Q[prog][3]
    r = {k: [(y-x)/n for x, y in zip(a.get(k, [0]*4), v)] for k, v in b.items()}
    return {k: v for k, v in r.items() if any(v)}
CELLS = 'upd/off upd/rc upd/rc-hybrid upd/tracing pre/off pre/rc pop/off pop/rc churn/off churn/rc churn/rc-hybrid churn/tracing noalloc/off noalloc/rc noalloc/rc-hybrid phased/rc vec/rc hcycle/rc hlex/rc fanout/rc arena/rc'.split()
def table_counts(libs, places):
    """Hashes minus operations: what growing maps hash again, less the lookups in empty maps, which hash nothing (so it can be negative)."""
    tot = lambda d, m: [sum(v[i] for k, v in d.items() if m in ('', k[0]) and k[0] != 'RUNTIME') for i in range(4)]
    print('| cell | archive | operations | hashes | hashes minus operations | '+' | '.join(MAPS[:6])+' | borrows of RUNTIME |\n|'+'---|'*12)
    for c in CELLS:
        p, pol = c.split('/')
        for l in libs:
            d = per_iteration(p, l, pol); t = tot(d, ''); b = sum(v[0] for k, v in d.items() if k[0] == 'RUNTIME')
            print(f'| {c} | {l[6:]} | {t[0]:.1f} | {t[2]:.1f} | {t[2]-t[0]:.1f} | '+' | '.join(f'{tot(d, m)[2]:.1f}' for m in MAPS[:6])+f' | {b:.1f} |')
            if places:
                for k, v in sorted(d.items(), key=lambda x: -x[1][2]):
                    if v[0] >= .005: print('   ', *k, ' '.join(f'{x:.2f}' for x in v))
m0.EV = 'duration_time,cycles:u,instructions:u,L1-dcache-load-misses:u,cache-misses:u,branch-misses:u'
def one(f, cell):
    p, pol, *kw = cell.split('/')
    for k, v in zip(('BORK_ADAPTIVE_GC_K', 'BORK_ADAPTIVE_GC_WORK'), kw): os.environ[k] = v
    r = m0.run(f, p, pol, m0.EV)
    for k in ('BORK_ADAPTIVE_GC_K', 'BORK_ADAPTIVE_GC_WORK'): os.environ.pop(k, None)
    return r
def memory(): assert int(re.search(r'MemAvailable:\s+(\d+)', open('/proc/meminfo').read())[1]) > 3 << 20, 'BLOCKED: memory'
def rounds(out, cells, libs, n):
    rng, t = random.Random(518), time.time(); link('gnu', sorted({c.split('/')[0] for c in cells}), libs, [0])
    with open(out, 'a') as o:
        for c in cells:
            memory(); p = c.split('/')[0]
            for r in range(n):
                if r % len(libs) == 0: order = rng.sample(libs, len(libs))
                order = order[1:]+order[:1]  # every variant once in every place of a block
                for l in order:
                    g = M/f'x/copy-{l}'; g.unlink(missing_ok=True); shutil.copy(exe('gnu', p, l, 0), g)
                    subprocess.run(['taskset', '-c', str(m0.CPU), g], stdout=subprocess.DEVNULL, env={**os.environ, 'BORK_ADAPTIVE_GC': c.split('/')[1]}); v = one(g, c)
                    if v: o.write(json.dumps({'cell': c, 'lib': l, 'id': r, 'v': v})+'\n')
            o.flush(); print(c, f'{time.time()-t:.0f}s', dict(m0.rejected), flush=True)
def layouts(out, kind, cells, libs, ids, runs):
    rng, t = random.Random(518), time.time(); link(kind, sorted({c.split('/')[0] for c in cells}), libs, ids)
    with open(out, 'a') as o:
        for c in cells:
            memory(); jobs = [(l, i) for l in libs for i in ids]
            for r in range(-1, runs):
                rng.shuffle(jobs)
                for l, i in jobs:
                    v = one(exe(kind, c.split('/')[0], l, i), c)
                    if v and r >= 0: o.write(json.dumps({'cell': c, 'lib': l, 'id': i, 'v': v})+'\n')
            o.flush(); print(c, f'{time.time()-t:.0f}s', dict(m0.rejected), flush=True)
def gate(out, libs, ns, step, runs):
    link('gnu', ['gate'], libs, [0]); rng = random.Random(518)
    with open(out, 'a') as o:
        for n in ns:
            for r in range(runs):
                for l in rng.sample(libs, len(libs)):
                    memory(); q = subprocess.run(['taskset', '-c', str(m0.CPU), 'prlimit', f'--as={6 << 30}', 'timeout', '60', exe('gnu', 'gate', l, 0), str(n), str(step)], capture_output=True, text=True, env={**os.environ, 'BORK_ADAPTIVE_GC': 'rc'})
                    assert q.returncode == 0, q.stderr[-300:]; o.write(json.dumps({'lib': l, 'v': list(map(float, q.stdout.split()))})+'\n')
def rss(cells, libs, n=7):
    link('gnu', sorted({c.split('/')[0] for c in cells}), libs, [0]); print('| cell | archive | peak RSS KB | pauses | p50 us | p99 us | max us |\n|'+'---|'*7)
    for c in cells:
        for l in libs:
            v = []; z = []
            for _ in range(n):
                e = {**os.environ, 'BORK_ADAPTIVE_GC': c.split('/')[1]}; f = exe('gnu', c.split('/')[0], l, 0)
                r = subprocess.run(['taskset', '-c', '2', '/usr/bin/time', '-f', '%M', f], capture_output=True, text=True, env=e); v.append(int(r.stderr.split()[-1]))
                r = subprocess.run(['taskset', '-c', '2', f], capture_output=True, text=True, env={**e, 'BORK_ADAPTIVE_GC_TIMING': '1', 'BORK_ARENA_STATS': '1'})
                k = dict(re.findall(r'(\w+)=(\S+)', ' '.join(x for x in r.stderr.splitlines() if 'pause' in x))); z.append(k)
            q = lambda key: (lambda x: f'{s.median(x)/1e3:.2f}' if x else '-')([float(k[key]) for k in z if k.get(key, 'none') not in ('none', '')])
            print(f'| {c} | {l} | {s.median(v):.0f} | {next((k[x] for k in z[:1] for x in k if x in ("pause_n",)), "-")} | {q("pause_p50_ns")} | {q("pause_p99_ns")} | {q("pause_max_ns")} |', flush=True)
FAMILY = {'update': ['upd/off', 'upd/rc', 'upd/rc-hybrid'], 'pre-gate': ['pre/off', 'pre/rc'], 'pop': ['pop/off', 'pop/rc'], 'churn': ['churn/off', 'churn/rc', 'churn/rc-hybrid'], 'noalloc': ['noalloc/off', 'noalloc/rc'],
          'dynamic cache': ['hcycle/rc'], 'lexical cache': ['hlex/rc'], 'dynamic Vec': ['vec/rc'], 'phased': ['phased/rc'], 'fanout': ['fanout/rc']}
HYBRID = {k: [v[0].split('/')[0]+'/rc-hybrid'] for k, v in FAMILY.items()}
def interval(f, n=2000):
    rng = random.Random(1); b = sorted(f(rng) for _ in range(n)); return b[int(.025*n)], b[int(.975*n)-1]
def table(out, kind, pairs):
    from math import exp, log
    d = collections.defaultdict(lambda: collections.defaultdict(list))
    for l in open(out): r = json.loads(l); d[r['cell'], r['lib']][r['id']].append(r['v'])
    m = {k: {i: [s.median(z) for z in zip(*v)] for i, v in g.items()} for k, g in d.items()}; cells = list(dict.fromkeys(c for c, _ in m))
    verdict = lambda lo, hi: 'PASS' if hi <= 1.03 else 'FAIL' if lo > 1.03 else 'UNRESOLVED'
    for pair in pairs:
        a, b = pair.split(':'); logs = {}
        print(f'\n### {a} / {b}\n\n| cell | pairs | time, 95% | 3% gate | worst pair | cycles | instructions | IPC | L1D misses | branch misses | {b} ms, spread |\n|'+'---|'*11)
        for c in cells:
            if (c, a) not in m or (c, b) not in m: continue
            x, y = m[c, a], m[c, b]
            if kind == 'paired':
                ids = [i for i in x if i in y]; L = [[log(max(p, 1)/max(q, 1)) for p, q in zip(x[i], y[i])] for i in ids]; logs[c] = [v[0] for v in L]
                t = [s.fmean(v[k] for v in L) for k in range(6)]; lo, hi = interval(lambda r: s.fmean(r.choices(logs[c], k=len(ids)))); worst = max(logs[c])
            else:
                X, Y = [[log(max(v[k], 1)) for v in z.values()] for z in (x, y) for k in [0]]; ids = x; t = [s.fmean(log(max(v[k], 1)) for v in x.values())-s.fmean(log(max(v[k], 1)) for v in y.values()) for k in range(6)]
                lo, hi = interval(lambda r: s.fmean(r.choices(X, k=len(X)))-s.fmean(r.choices(Y, k=len(Y)))); worst = max(X)-s.median(Y)
            q = sorted(v[0] for v in y.values()); sp = (q[int(.9*(len(q)-1))]-q[int(.1*(len(q)-1))])/s.median(q); f = lambda k: f'{exp(t[k]):.3f}'
            print(f'| {c} | {len(ids)} | {exp(t[0]):.3f} ({exp(lo):.3f}-{exp(hi):.3f}) | {verdict(exp(lo), exp(hi))} | {exp(worst):.3f} | {f(1)} | {f(2)} | {exp(t[2]-t[1]):.3f} | {f(3)} | {f(5)} | {s.median(q)/1e6:.1f}, {100*sp:.1f}% |')
        for name, fam in ('Aggregate', FAMILY), ('Aggregate of rc-hybrid alone', HYBRID):
            if not all(c in logs for v in fam.values() for c in v): continue
            agg = lambda pick: exp(s.fmean(s.fmean(s.fmean(pick(logs[c])) for c in v) for v in fam.values()))
            lo, hi = interval(lambda r: agg(lambda x: r.choices(x, k=len(x)))); print(f'\n**{name} {a} / {b}: {agg(lambda x: x):.4f} ({lo:.4f}-{hi:.4f})**')
            print('by family: '+', '.join(f'{k} {exp(s.fmean(s.fmean(logs[c]) for c in v)):.3f}' for k, v in fam.items()))
if __name__ == '__main__':
    a = sys.argv
    if a[1] == 'objects':
        m0.each = lambda f, items, n=1: [f(x) for x in items]
        objects()
    elif a[1] == 'count': table_counts(a[2].split(','), 'places' in a)
    elif a[1] == 'rounds': rounds(a[2], a[3].split(','), a[4].split(','), int(a[5]))
    elif a[1] in ('orders', 'pads'): layouts(a[2], {'orders': 'shuf', 'pads': 'pad'}[a[1]], a[3].split(','), a[4].split(','), [x for q in a[5].split(',') for x in (range(int(q.split('-')[0]), int(q.split('-')[1])+1) if '-' in q else [int(q)])], int(a[6]))
    elif a[1] == 'gate': gate(a[2], a[3].split(','), list(map(int, a[4].split(','))), int(a[5]), int(a[6]))
    elif a[1] == 'rss': rss(a[2].split(','), a[3].split(','))
    elif a[1] == 'table': table(a[2], a[3], a[4].split(','))
