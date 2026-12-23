"""time.py : alternating rounds, one process at a time. usage: time.py <rounds> <K> <WORK> <policy> <program N REP EVERY CACHES> <lib:variant> ...  (first = reference)"""
import os, re, statistics as st, subprocess, sys, time
rounds, k, work, pol, prog = int(sys.argv[1]), *sys.argv[2:5], sys.argv[5].split()
M = os.environ['M']; runs = [a.split(':', 1) for a in sys.argv[6:]]
def one(lib, var, timing):
    v, *extra = var.split(':')
    env = dict(os.environ, BORK_ADAPTIVE_GC=pol, BORK_ADAPTIVE_GC_K=k, BORK_ADAPTIVE_GC_WORK=work, M0_VARIANT=v, **dict(x.split('=') for x in extra))
    if timing: env |= dict(BORK_ADAPTIVE_GC_TIMING='1', BORK_ARENA_STATS='1', BORK_ARENA_SNAPSHOT_ON='1001,1002')
    t = time.perf_counter(); p = subprocess.run([f"{M}/bin/{lib}/{'-'.join(prog)}"], env=env, capture_output=True, text=True, timeout=60); t = time.perf_counter() - t
    assert p.returncode == 0, p.stderr[-300:]
    return t * 1e3, p.stderr
for lib, _ in runs: subprocess.run([os.path.dirname(os.path.abspath(__file__)) + '/build.sh', lib, *prog], check=True)
res = [[] for _ in runs]
for r in range(rounds):
    for i in (range(len(runs)) if r % 2 == 0 else reversed(range(len(runs)))): res[i].append(one(*runs[i], False)[0])
for (lib, var), t in zip(runs, res):
    q = sorted(a / b for a, b in zip(t, res[0])); err = one(lib, var, True)[1]
    g = lambda n: (re.findall(rf'\b{n}=(\S+)', err) or ['-'])[-1]
    print(f"{' '.join(prog)} {pol} {k}/{work} {lib}:{var} ms={st.median(t):.1f} ratio={st.median(q):.3f} [{q[len(q)//4]:.3f}-{q[-len(q)//4 or -1]:.3f}] pause_us p50/95/99/max={'/'.join('-' if g(f'pause_{x}_ns') == '-' else str(round(int(g(f'pause_{x}_ns')) / 1e3, 1)) for x in ('p50', 'p95', 'p99', 'max'))} attempt_max_us={g('max_attempt_ns') if g('max_attempt_ns') == '-' else round(int(g('max_attempt_ns')) / 1e3, 1)}", flush=True)
