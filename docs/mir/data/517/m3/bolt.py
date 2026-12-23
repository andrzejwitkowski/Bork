"""bolt.py OUT : 30 copies of P, P+q and P+bolt (GATES.md). Built by LIBS=P ../m0/m3_look.sh build; function order 1. Tables: ../m2/tail.py OUT P+q."""
import os, random, shutil, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '../m2')); import files
from files import M, exe
with open(sys.argv[1], 'w') as o:
    for c in ('upd/rc', 'upd/tracing', 'churn/rc', 'noalloc/rc'):
        jobs = []
        for l in ('P', 'P+q', 'P+bolt'):
            for k in range(30): g = M/f'x/bo-{l}-{k}'; shutil.copy(exe('shuf', c.split('/')[0], l, 1), g); jobs.append(((c, l, k), g))
        files.measure(o, jobs, 3); print(c, flush=True)
