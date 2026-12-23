"""m0.py: programs, training, links and measurements of #517 M0 (definitions: GATES.md). Run from the repo root, M = work dir.
  objects                      the program objects, once, from `bork build` (and the IR for the alignment variants)
  aligned                      objects of the programs with other alignments, through opt/llc of LLVM 23
  train NAME                   run the training set on lib/NAMEgen, merge into prof/NAME.profdata
  link KIND PROGS LIBS IDS     KIND: gnu (as `bork build`), lld, shuf (seed), pad (bytes); LIBS may be lib or lib:object-variant
  measure OUT KIND CELLS LIBS IDS RUNS    rows to OUT; CELLS program/policy
"""
import collections, concurrent.futures as cf, json, os, pathlib, random, re, subprocess, sys, time
M = pathlib.Path(os.environ['M']); LL = pathlib.Path(os.environ.get('LLVM23', os.path.expanduser('~/llvm23-prefix/usr/lib/llvm-23/bin')))
ENV = {**os.environ, 'LD_LIBRARY_PATH': os.path.expanduser('~/llvm23-prefix/usr/lib/x86_64-linux-gnu')}
CPU, SIB = 2, 14
PROFDATA = os.environ.get('PROFDATA', '/usr/lib/llvm-21/bin/llvm-profdata')  # must read the raw format of rustc's LLVM (10); LLVM 23 reads only 11
PROFILER = next(pathlib.Path(subprocess.check_output(['rustc', '--print', 'target-libdir'], text=True).strip()).glob('libprofiler_builtins-*.rlib'))
NATIVE = '-lgcc_s -lutil -lrt -lpthread -lm -ldl'.split()
W = 'tools/bench_adaptive/'
P = {  # name: template, substitutions
    'upd': (W+'op_ref_update.bork.in', {'L': 250000}), 'pop': (W+'extra/op_ref_pop.bork.in', {'L': 100000}),
    'churn': (W+'adaptive_churn.bork.in', {'REP': 100000}), 'noalloc': (W+'adaptive_churn_noalloc.bork.in', {'REP': 80000}),
    'fanout': (W+'adaptive_fanout.bork.in', {}), 'phased': (W+'extra/repeat_decrement_phased.bork.in', {'N': 30000, 'REP': 5000}),
    'scc': (W+'adaptive_scc.bork.in', {}), 'vec': (W+'extra/dynamic_vec_phased.bork.in', {'N': 3000, 'REP': 100}),
    'vect': (W+'extra/dynamic_vec_phased.bork.in', {'N': 1000, 'REP': 100}),  # tracing is quadratic
    'hread': (W+'extra/http_read_dynamic.bork.in', {'N': 3000, 'REP': 300}), 'hcycle': (W+'extra/http_cycle_dynamic.bork.in', {'N': 3000, 'REP': 300}),
    'hwrite': (W+'extra/http_write_dynamic.bork.in', {'N': 3000, 'REP': 300, 'EVERY': 1}),
    'arena': (W+'arena_baseline.bork.in', {'REP': 900}), 'sort': ('tools/bench/sort_loop.bork', {'ROUNDS': 1500}),
    'smallfns': (None, (250, 1, 6000)), 'bigcode': (None, (1500, 6, 5000)),
    't_cycles': (W+'adaptive_cycles.bork.in', {'REP': 5}), 't_mixed1': (W+'adaptive_mixed_1.bork.in', {}, 3000), 't_mixed50': (W+'adaptive_mixed_50.bork.in', {}, 3000),
    't_mixed100': (W+'adaptive_mixed_100.bork.in', {}, 3000), 't_weak': (W+'weak_observation_heavy.bork.in', {'REP': 200000}), 't_small': (W+'many_small_cycles.bork.in', {}),
}
POL = ('off', 'rc', 'rc-hybrid', 'tracing')

def generated(n, ops, rep):
    """n functions that call each other at random, so the inliner cannot fold them away. ops = arithmetic steps per function."""
    r = random.Random(517); out = []
    for i in range(n):
        body = ''.join(f'    val a{k} = {"x" if k == 0 else f"b{k-1}"} * {r.randrange(3, 60000)} + {r.randrange(1, 9999)}\n    val b{k} = a{k} - (a{k} / 30011) * 30011\n' for k in range(ops))
        a, b = r.randrange(n), r.randrange(n)
        out.append(f'fun f{i}(x: i32, d: i32): i32 {{\n    if (d < 1) {{\n        return x\n    }}\n{body}    if (b{ops-1} < {r.randrange(9000, 21000)}) {{\n        return f{a}(b{ops-1}, d - 1)\n    }}\n    return f{b}(b{ops-1}, d - 1)\n}}\n')
    return ''.join(out) + f'fun main(): i32 {{\n    var r = 0\n    var s = 1\n    while (r < {rep}) {{\n        s = f0(s + r - (r / 100) * 100, 200)\n        r = r + 1\n    }}\n    println(s)\n    return 0\n}}\n'

def sh(cmd, **k):
    r = subprocess.run([str(c) for c in cmd], capture_output=True, text=True, env={**ENV, **k})
    if r.returncode: sys.exit(f'{" ".join(map(str, cmd))}\n{r.stderr[-3000:]}')
    return r
def each(f, items, n=4):  # builds only, never measurements
    with cf.ThreadPoolExecutor(n) as ex: return list(ex.map(f, items))

def objects(names=None):
    (M/'o').mkdir(exist_ok=True)
    def one(n):
        t, s, *size = P[n]; text = generated(*s) if t is None else open(t).read()
        if size: assert 'val n = 100000' in text; text = text.replace('val n = 100000', f'val n = {size[0]}')
        text = text.replace('round < 300', 'round < @ROUNDS@')
        for k, v in (s.items() if t else ()): text = text.replace(f'@{k}@', str(v))
        left = [l for l in text.splitlines() if '@' in l and not l.startswith('//')]; assert not left, (n, left)
        (M/f'o/{n}.bork').write_text(text)
        sh(['target/release/bork', 'build', M/f'o/{n}.bork', '-o', M/f'o/{n}.exe'], KEEP=str(M/f'o/{n}.base.o'), BORK_DUMP_IR=str(M/f'o/{n}.ll'), PATH=f'{M}/shim:{os.environ["PATH"]}')
    each(one, names or P)

ALIGN = {'same': [], 'f32': ['-align-all-functions=5'], 'f64': ['-align-all-functions=6'], 'l32': ['-align-loops=32'], 'l64': ['-align-loops=64'],
         'fl32': ['-align-all-functions=5', '-align-loops=32'], 'fl64': ['-align-all-functions=6', '-align-loops=64']}
def aligned(names):
    def one(n):
        cpu = ['-mcpu=native']
        sh([LL/'opt', *cpu, '-passes=default<O3>,mergefunc,function-attrs,globaldce', M/f'o/{n}.ll', '-o', M/f'o/{n}.bc'])
        for v, f in ALIGN.items(): sh([LL/'llc', *cpu, '-O2', '-relocation-model=pic', '-filetype=obj', *f, M/f'o/{n}.bc', '-o', M/f'o/{n}.{v}.o'])
    each(one, names)

def exe(kind, prog, lib, i): return M/'x'/f'{prog}-{lib.replace(":", "_")}-{kind}-{i}'
def link(kind, progs, libs, ids):
    (M/'x').mkdir(exist_ok=True)
    def one(a):
        p, l, i = a; lib, _, var = l.partition(':'); o, out = M/f'o/{p}.{var or "base"}.o', exe(kind, p, l, i)
        if out.exists(): return
        ar = M/f'lib/{lib}/libbork_runtime.a'; pre, fl = [], []
        if kind in ('lld', 'shuf'): fl = ['-fuse-ld=lld', f'-B{M}/lld']
        if kind == 'shuf': fl += [f'-Wl,--shuffle-sections=.text*={i}']
        if kind == 'pad' and int(i):
            q = M/f'o/pad{i}.o'
            if not q.exists():
                s = M/f'o/pad{i}.s'; s.write_text(f'.section .text,"ax",@progbits\n.p2align 4\n.skip {i}, 0xcc\n.section .note.GNU-stack,"",@progbits\n'); sh(['clang', '-c', s, '-o', q])
            pre = [q]
        gen = ['-Wl,-u,__llvm_profile_runtime', PROFILER] if lib.endswith('gen') else []  # a staticlib does not carry the profiler runtime
        sh(['clang', *fl, '-o', out, *pre, o, ar, *gen, *NATIVE])
    if kind == 'pad':
        for i in ids: one((progs[0], libs[0], i))
    each(one, [(p, l, i) for p in progs for l in libs for i in ids])

def train(name):
    d = M/'prof'/name; out = M/f'prof/{name}.profdata'; d.mkdir(parents=True, exist_ok=True)
    for f in d.glob('*'): f.unlink()
    progs = [p for p in P if p.startswith('t_')]; link('gnu', progs, [name+'gen'], [0]); raw = {}
    for p in progs:
        for pol in POL:
            f = M/f'prof/{name}/{p}-{pol}.profraw'
            sh([exe('gnu', p, name+'gen', 0)], LLVM_PROFILE_FILE=str(f), BORK_ADAPTIVE_GC=pol)
            t = sh([PROFDATA, 'show', '--all-functions', '--counts', f]).stdout
            raw[f] = sum(int(x) for l in re.findall(r'(?:Function count: |Block counts: \[)([\d, ]*)', t) for x in l.replace(',', ' ').split())
    top = max(raw.values()); w = {f: max(1, min(100, round(top/max(c, 1)))) for f, c in raw.items()}
    sh([PROFDATA, 'merge', '-o', out, *[f'--weighted-input={w[f]},{f}' for f in raw]])
    for f in raw: print(f.stem, 'counts', raw[f], 'weight', w[f])
    print(sh([PROFDATA, 'show', out]).stdout)

EV = 'duration_time,cycles:u,instructions:u,L1-icache-load-misses:u,iTLB-load-misses:u,branch-misses:u'
def busy():
    f = next(l for l in open('/proc/stat') if l.startswith(f'cpu{SIB} ')).split()[1:]; v = list(map(int, f)); return sum(v)-v[3]-v[4], sum(v)
expected, rejected = {}, collections.Counter()
def run(f, prog, pol, ev=EV):
    for _ in range(4):
        b0, t0 = busy()
        r = subprocess.run(['taskset', '-c', str(CPU), 'perf', 'stat', '-x,', '-e', ev, str(f)], capture_output=True, text=True, env={**os.environ, 'BORK_ADAPTIVE_GC': pol})
        b1, t1 = busy(); assert r.returncode == 0, (f, r.returncode, r.stderr[-300:])
        assert expected.setdefault(prog, r.stdout) == r.stdout, (f, 'other output')
        rows = [l.split(',') for l in r.stderr.splitlines() if l.count(',') > 3]
        if any(not x[0].isdigit() or (x[4] and float(x[4]) < 99.9) for x in rows): rejected['multiplexed'] += 1; continue
        if t1-t0 >= 3 and (b1-b0)/(t1-t0) > .2: rejected['sibling'] += 1; continue
        return [int(x[0]) for x in rows]
    rejected['dropped after 4 tries'] += 1; return None

def measure(out, kind, cells, libs, ids, runs, ev=EV):
    link(kind, sorted({c.split('/')[0] for c in cells}), libs, ids); rng = random.Random(517); t = time.time()
    with open(out, 'a') as o:
        for c in cells:
            p, pol = c.split('/'); jobs = [(l, i) for l in libs for i in ids]
            for r in range(-1, runs):
                assert int(re.search(r'MemAvailable:\s+(\d+)', open('/proc/meminfo').read())[1]) > 3 << 20, 'BLOCKED: memory'
                rng.shuffle(jobs)
                for l, i in jobs:
                    v = run(exe(kind, p, l, i), c, pol, ev)
                    if r >= 0 and v: o.write(json.dumps({'kind': kind, 'cell': c, 'lib': l, 'id': str(i), 'run': r, 'v': v})+'\n')
            print(c, f'{time.time()-t:.0f}s', dict(rejected), flush=True)

if __name__ == '__main__':
    a = sys.argv; ids = lambda s: [x for q in s.split(',') for x in ([q] if '-' not in q else range(int(q.split('-')[0]), int(q.split('-')[1])+1))]
    if a[1] == 'objects': objects(a[2].split(',') if a[2:] else None)
    elif a[1] == 'aligned': aligned(a[2].split(','))
    elif a[1] == 'train': train(a[2])
    elif a[1] == 'link': link(a[2], a[3].split(','), a[4].split(','), ids(a[5]))
    elif a[1] == 'measure': measure(a[2], a[3], a[4].split(','), a[5].split(','), ids(a[6]), int(a[7]), *a[8:])
