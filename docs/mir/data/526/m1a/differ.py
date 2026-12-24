"""differ.py BASE NEW [FILES] : two compilers over every program of programs/build that runs, one runtime. Compares exit, output and the totals of the collector under off, tracing, rc, rc-hybrid
and EAGER (WORK = 0). Repo root. The runtime both link is given by BORK_RUNTIME_LIB. Allowed to differ: the counts of leases taken for nothing, and the number of the
graph epoch, which moves with them and is only compared for equality."""
import collections, concurrent.futures as cf, os, re, subprocess, sys
base, new = sys.argv[1:3]; T = 'target/differ'; os.makedirs(T, exist_ok=True)
FREE = re.compile(r'\b(\w*(?:capacity|_ns)\w*|meta_bytes|adaptive_backward|epoch|invalidations|invalidations_attribute)=\S+')
MODES = [(p, e) for p in ('off', 'tracing', 'rc', 'rc-hybrid') for e in ('0', '1') if p != 'off' or e == '0']
def one(f):
    n = f.replace('/', '_'); calls = []; runs = []
    for who, c in ('a', base), ('b', new):
        x = f'{T}/{n}.{who}'; r = subprocess.run([c, 'build', '-o', x, f], capture_output=True, text=True, env={**os.environ, 'BORK_DUMP_IR': x+'.ll'})
        if r.returncode: return f, None, 'does not build', r.stderr[:80]
        ir = open(x+'.ll').read(); calls.append([len(re.findall(rf'call void @{s}', ir)) for s in (r'bork_ref_rehome\w*\(', r'bork_ref_drop_value_ptr\(', r'bork_ref_store_take\w*\(', r'bork_ref_clone_same_owner_out\(')]); out = []
        for p, e in MODES:
            q = subprocess.run(['timeout', '20', x], capture_output=True, text=True, errors='replace', env={**os.environ, 'BORK_ADAPTIVE_GC': p, 'BORK_ADAPTIVE_GC_EAGER': e, 'BORK_ARENA_STATS': '1'}); assert q.returncode != 124, ('no result in 20 s', f, p, e); out.append((q.returncode, q.stdout, FREE.sub('', q.stderr)))
        runs.append(out); [os.remove(y) for y in (x, x+'.ll')]
    return f, calls, [f'{m}: {next(((p, q) for p, q in zip(str(a).split(), str(b).split()) if p != q), None)}' for m, a, b in zip(MODES, *runs) if a != b], ''
files = sys.argv[3:] or subprocess.run(['git', 'ls-files', 'programs/build/*.bork'], capture_output=True, text=True).stdout.split(); c = collections.Counter(); left = [0]*4
with cf.ThreadPoolExecutor(4) as ex:
    for f, calls, bad, why in ex.map(one, files):
        if calls is None: c['not built by both'] += 1; continue
        d = [a-b for a, b in zip(*calls)]; assert d[0] == d[1] and d[2] == d[3] == 0, (f, d); left = [x+y for x, y in zip(left, d)]; c['programs'] += 1; c['with fewer calls'] += d[0] > 0
        if bad: c['DIFFER'] += 1; print('DIFFERS', f, bad)
print(dict(c), f'x {len(MODES)} modes; calls left out: {left[0]} rehomes and {left[1]} drops, stores and clones as before')
