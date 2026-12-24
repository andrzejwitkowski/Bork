"""million.py LIBS N : a million live arenas, then 2,000 requests that each leave a dead cycle of two (http_cycle_lexical). N fresh copies per archive, in turns."""
import sys; sys.path.insert(0, 'docs/mir/data/518/m0'); from m518 import *
libs, n = sys.argv[1].split(','), int(sys.argv[2]); link('gnu', ['million'], libs, [0]); d = collections.defaultdict(list)
for r in range(n):
    for l in (libs if r % 2 else libs[::-1]):
        memory(); g = M/f'x/million-{l}'; g.unlink(missing_ok=True); shutil.copy(exe('gnu', 'million', l, 0), g); t = time.time()
        q = subprocess.run(['taskset', '-c', '2', 'prlimit', f'--as={8 << 30}', 'timeout', '60', '/usr/bin/time', '-f', 'KB %M', g], capture_output=True, text=True, env={**os.environ, 'BORK_ADAPTIVE_GC': 'rc', 'BORK_ADAPTIVE_GC_TIMING': '1', 'BORK_ARENA_STATS': '1'})
        assert q.returncode == 0, q.stderr[-300:]; f = lambda k: int(re.search(k+r'[= ](\d+)', q.stderr)[1]); d[l].append((f('pause_max_ns')/1e6, f('pause_p50_ns')/1e3, time.time()-t, f('KB')/1024))
print('| archive | longest pause ms (a Full over a million), median, min-max | p50 us | whole program s, median, min-max | peak RSS MiB |\n|---|---|---|---|---|')
for l in libs: a, b, c, e = zip(*d[l]); print(f'| {l} | {s.median(a):.0f}, {min(a):.0f}-{max(a):.0f} | {s.median(b):.2f} | {s.median(c):.2f}, {min(c):.2f}-{max(c):.2f} | {s.median(e):.0f} |')
