"""retain.py LIBS NS RUNS : retain.c on every archive, in random order; medians."""
import sys; sys.path.insert(0, 'docs/mir/data/518/m0'); from m518 import *
libs, ns, runs = sys.argv[1].split(','), list(map(int, sys.argv[2].split(','))), int(sys.argv[3]); m0.sh(['clang', '-O2', '-c', 'docs/mir/data/518/m1c/retain.c', '-o', M/'o/retain.base.o']); [x.unlink() for x in (M/'x').glob('retain-*')]; link('gnu', ['retain'], libs, [0]); rng = random.Random(5); d = collections.defaultdict(list)
for n in ns:
    for _ in range(runs):
        for l in rng.sample(libs, len(libs)):
            memory(); q = subprocess.run(['taskset', '-c', '2', 'prlimit', f'--as={6 << 30}', 'timeout', '60', exe('gnu', 'retain', l, 0), str(n)], capture_output=True, text=True, env={**os.environ, 'BORK_ADAPTIVE_GC': 'rc'}); assert q.returncode == 0, q.stderr[-300:]; d[n, l].append(list(map(float, q.stdout.split())))
print('| arenas in S | archive | resident before the analysis KB | its peak | over the first archive | gate, max(1 MiB, 5%) | left after it | after a small analysis | the analysis ms | a cycle of two us |\n|'+'---|'*10)
for n in ns:
    p = [s.median(x) for x in zip(*d[n, libs[0]])]
    for l in libs:
        z = [s.median(x) for x in zip(*d[n, l])]; over = z[2]-p[2]; print(f"| {n:,} | {l} | {z[1]:.0f} | {z[2]:.0f} | {over:+.0f} | {'PASS' if over <= max(1024, .05*p[2]) else 'FAIL'} | {z[3]:.0f} | {z[4]:.0f} | {z[5]:.3f} | {1e3*z[6]:.2f} |")
