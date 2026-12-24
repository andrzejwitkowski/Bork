"""mix.py LIBS NS SHARES RESTS RUNS : mix.c on every archive, in random order; medians. The gate is that of ../m0/GATES.md: the peak at most max(1 MiB, 5%) over the first archive."""
import sys; sys.path.insert(0, 'docs/mir/data/518/m0'); from m518 import *
libs, ns, shares, runs = sys.argv[1].split(','), *(list(map(int, sys.argv[k].split(','))) for k in (2, 3)), int(sys.argv[5]); rests = sys.argv[4].split(','); m0.sh(['clang', '-O2', '-c', 'docs/mir/data/518/m1c/mix.c', '-o', M/'o/mix.base.o']); [x.unlink() for x in (M/'x').glob('mix-*')]; link('gnu', ['mix'], libs, [0]); rng = random.Random(6); d = collections.defaultdict(list)
for n in ns:
    for p, w in [(p, w) for w in rests for p in shares if p < 100 or w == rests[0]]:
        for _ in range(runs):
            for l in rng.sample(libs, len(libs)):
                memory(); q = subprocess.run(['taskset', '-c', '2', 'prlimit', f'--as={6 << 30}', 'timeout', '60', exe('gnu', 'mix', l, 0), str(n), str(p), w], capture_output=True, text=True, env={**os.environ, 'BORK_ADAPTIVE_GC': 'rc'}); assert q.returncode == 0, q.stderr[-300:]; d[n, p, w, l].append(list(map(float, q.stdout.split())))
print('| controls | in D | the rest | archive | opening ms, median (min-max) | resident before KB | peak of the opening over it | peak over the first archive | gate | stays |\n|'+'---|'*10)
for (n, p, w, l), v in d.items():
    z = [s.median(x) for x in zip(*v)]; b = [s.median(x) for x in zip(*d[n, p, w, libs[0]])]; over = z[5]-b[5]; t = [x[3] for x in v]
    print(f"| {n:,} | {p}%, {z[2]:,.0f} | {'-' if p == 100 else dict(l='lexical', d='dead', b='both')[w]} | {l} | {z[3]:.3f} ({min(t):.3f}-{max(t):.3f}) | {z[4]:.0f} | {z[5]-z[4]:+.0f} | {over:+.0f} | {'PASS' if over <= max(1024, .05*b[5]) else 'FAIL'} | {z[6]-z[4]:+.0f} |")
