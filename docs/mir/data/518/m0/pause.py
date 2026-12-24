"""pause.py LIBS N [PROGRAM] : the longest pause on N fresh copies per archive, random order. Default: phased, whose one pause is a Full over 30,000 arenas."""
import sys; sys.path.insert(0, 'docs/mir/data/518/m0'); from m518 import *
libs, n = sys.argv[1].split(','), int(sys.argv[2]); prog = sys.argv[3] if sys.argv[3:] else 'phased'; link('gnu', [prog], libs, [0]); rng = random.Random(4); d = collections.defaultdict(list)
for _ in range(n):
    for l in rng.sample(libs, len(libs)):
        g = M/f'x/pause-{l}'; g.unlink(missing_ok=True); shutil.copy(exe('gnu', prog, l, 0), g)
        e = subprocess.run(['taskset', '-c', '2', g], capture_output=True, text=True, env={**os.environ, 'BORK_ADAPTIVE_GC': 'rc', 'BORK_ADAPTIVE_GC_TIMING': '1', 'BORK_ARENA_STATS': '1'}).stderr
        d[l].append(int(re.search(r'pause_max_ns=(\d+)', e)[1])/1e6)
print('| archive | median ms | q10-q90 | max |\n|---|---|---|---|')
for l in libs: v = sorted(d[l]); print(f'| {l} | {s.median(v):.2f} | {v[n//10]:.2f}-{v[-1-n//10]:.2f} | {v[-1]:.2f} |')
