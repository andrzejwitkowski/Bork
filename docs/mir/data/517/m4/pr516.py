"""pr516.py OUT : #516 again. ac843e5 (`none`) against de6f979 (`prev`), each in the ordinary and in the PGO build, 30 copies x 3 runs. Gate 1.03; the unit is the file. Decided before measuring: these two cells, this size."""
import os, shutil, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '../m2')); import files
from files import M, exe
with open(sys.argv[1], 'w') as o:
    for c in ('upd/rc', 'upd/rc-hybrid'):
        jobs = []
        for l in ('A-prev', 'A-none', 'P-prev', 'P-none'):
            for k in range(30): g = M/f'x/p5-{l}-{k}'; shutil.copy(exe('gnu', 'upd', l, 0), g); jobs.append(((c, l, k), g))
        files.measure(o, jobs, 3)
