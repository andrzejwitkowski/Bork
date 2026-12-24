"""share.py LIBS CELLS N: share of user cycles in SipHash and in map functions that are not inlined, medians of N perf records. Repo root, M = work dir; programs linked by m518.py rounds."""
import os, re, statistics as s, subprocess, sys
sys.path.insert(0, 'docs/mir/data/518/m0'); import m518
from m518 import M, exe
libs, cells, n = sys.argv[1].split(','), sys.argv[2].split(','), int(sys.argv[3])
print('| cell | archive | `hash_one` | other map functions not inlined | range of `hash_one` |\n|'+'---|'*5)
for c in cells:
    p, pol = c.split('/')
    for l in libs:
        h, o = [], []
        for _ in range(n):
            subprocess.run(['taskset', '-c', '2', 'perf', 'record', '-q', '-F', '4000', '-e', 'cycles:u', '-o', M/'share.data', exe('gnu', p, l, 0)], check=True, stdout=subprocess.DEVNULL, env={**os.environ, 'BORK_ADAPTIVE_GC': pol})
            r = re.findall(r'^\s*([\d.]+)%\s+\[.\] (.*)$', subprocess.run(['perf', 'report', '-i', M/'share.data', '--stdio', '-F', 'overhead,sym', '--percent-limit', '0'], capture_output=True, text=True, check=True).stdout, re.M)
            assert sum(float(x) for x, _ in r) > 98, 'report not read'
            h.append(sum(float(x) for x, f in r if 'hash_one' in f)); o.append(sum(float(x) for x, f in r if 'hashbrown' in f and 'hash_one' not in f))
        print(f'| {c} | {l} | {s.median(h):.1f}% | {s.median(o):.1f}% | {min(h):.1f}-{max(h):.1f}% |', flush=True)
