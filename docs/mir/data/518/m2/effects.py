"""effects.py LIB1 LIB2 : the measured programs, all policies, three K/WORK: the same output, and the same work of the collector? Compares stdout and every counter
of BORK_ARENA_STATS except the capacities of the tables, which depend on the seed of a map. `tracing` is quadratic in the arenas, so not with 30,000 (`phased`) and 100,000 (`fanout`) of them. Repo root, M = work dir."""
import concurrent.futures as cf, itertools, sys; sys.path.insert(0, 'docs/mir/data/518/m0'); from m518 import *
libs = sys.argv[1:3]; progs = [p+'.1' if len(Q[p]) > 2 and p != 'vect' else p for p in Q]; link('gnu', progs, libs, [0])
FREE = re.compile(r'\b(\w*(capacity|_ns)\w*|meta_bytes)=\S+')
def run(a):
    p, pol, (k, w), l = a; r = subprocess.run([exe('gnu', p, l, 0)], capture_output=True, text=True, timeout=30, env={**os.environ, 'BORK_ADAPTIVE_GC': pol, 'BORK_ADAPTIVE_GC_K': k, 'BORK_ADAPTIVE_GC_WORK': w, 'BORK_ARENA_STATS': '1'})
    assert r.returncode == 0, (a, r.stderr[-300:]); return r.stdout, FREE.sub('', r.stderr)
cells = list(itertools.product(progs, ('off', 'tracing', 'rc', 'rc-hybrid'), (('1', '0'), ('256', '64'), ('4096', '16384')))); cells = [c for c in cells if c[1] != 'tracing' or c[0][:6] not in ('phased', 'fanout')]; bad = 0; n = 0
with cf.ThreadPoolExecutor(4) as ex: got = list(ex.map(run, [(*c, l) for c in cells for l in libs]))
for i, c in enumerate(cells):
    a, b = got[2*i:2*i+2]; n += len(re.findall(r'=', b[1]))
    if a != b: bad += 1; print('DIFFERS', *c, *[(x, y) for x, y in zip(a[1].split(), b[1].split()) if x != y][:6])
print(f'{len(cells)} runs of each, {n} counters compared, {bad} runs differ')
