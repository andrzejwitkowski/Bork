"""audit.py OUT CELL... : sources of noise (6.4 of the plan). One archive (A). Rows: source, cell, group, run, values of m0.EV"""
import json, os, random, shutil, subprocess, sys, hashlib
sys.path.insert(0, os.path.dirname(__file__)); import m0
from m0 import M, exe, link, run
G, R = 8, 6
def main(out, cells):
    o = open(out, 'a'); rng = random.Random(1)
    for c in cells:
        p, pol = c.split('/'); link('gnu', [p], ['A'], [0]); link('shuf', [p], ['A'], range(1, G+1)); link('pad', [p], ['A'], range(0, 128, 16))
        std = exe('gnu', p, 'A', 0); jobs = []
        for i in range(G):
            f = M/f'x/{p}-copy-{i}'; shutil.copy(std, f); assert hashlib.sha256(f.read_bytes()).digest() == hashlib.sha256(std.read_bytes()).digest()
            jobs += [('one file', i, std, []), ('copy', i, f, []), ('function order', i, exe('shuf', p, 'A', i+1), []), ('program offset', i, exe('pad', p, 'A', i*16), [])]
            jobs += [('one file, no ASLR', i, std, ['setarch', '-R'])]
        for r in range(R):
            rng.shuffle(jobs)
            for s, i, f, pre in jobs: put(o, s, c, i, r, f, pol, pre)
        for s, cpu in (('load on another core', 4), ('load on the sibling', m0.SIB)):
            b = subprocess.Popen(['taskset', '-c', str(cpu), 'sh', '-c', 'while :; do :; done'])
            try:
                for r in range(R): put(o, s, c, 0, r, std, pol, [], check=False)
            finally: b.kill(); b.wait()
def put(o, s, c, i, r, f, pol, pre, check=True):
    if check and not pre: v = run(f, c, pol)
    else:
        x = subprocess.run([*pre, 'taskset', '-c', str(m0.CPU), 'perf', 'stat', '-x,', '-e', m0.EV, str(f)], capture_output=True, text=True, env={**os.environ, 'BORK_ADAPTIVE_GC': pol})
        v = [int(l.split(',')[0]) for l in x.stderr.splitlines() if l.count(',') > 3]
    if v: o.write(json.dumps([s, c, i, r, v])+'\n')
main(sys.argv[1], sys.argv[2:])
