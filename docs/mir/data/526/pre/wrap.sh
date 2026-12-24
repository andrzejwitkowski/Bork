#!/bin/bash
# wrap.sh : calls of the program into the runtime, and what a program could gain at most (wrap.c). M = work dir of ../../518/m0 with lib/M2 = the runtime of cd74967. One link, 16 runs in random order: indicative, no verdict.
set -e; export LC_ALL=C; D=docs/mir/data/526/pre; T=$(mktemp -d); trap 'rm -rf $T' EXIT; W=-Wl; for f in rehome_adaptive_out drop_value_ptr store_take_adaptive_ptr clone_same_owner_out; do W=$W,--wrap=bork_ref_$f; done
l() { clang -O2 $2 -c $D/wrap.c -o $T/w.o; clang -o $T/$1-$3 $M/o/$1.base.o $T/w.o $W $M/lib/M2/libbork_runtime.a -lgcc_s -lutil -lrt -lpthread -lm -ldl; }
for p in upd pre churn fanout noalloc hcycle hlex vec phased pop; do l $p "" all; echo "$p $(BORK_ADAPTIVE_GC=rc W526=1 $T/$p-all 2>&1 >/dev/null)"; done
for p in upd pre churn fanout; do l $p -DSKIP skip; done
python3 - $T <<'P'
import os, random, statistics as s, subprocess, sys
print('time, cycles and instructions without the rehome / with it')
for p in 'upd', 'pre', 'churn', 'fanout':
    for pol in 'off', 'rc':
        d, out = {'all': [], 'skip': []}, {}
        for _ in range(16):
            for k in random.sample(list(d), 2):
                q = subprocess.run(['taskset', '-c', '2', 'perf', 'stat', '-x,', '-e', 'duration_time,cycles:u,instructions:u', f'{sys.argv[1]}/{p}-{k}'], capture_output=True, text=True, check=True, env={**os.environ, 'BORK_ADAPTIVE_GC': pol}); out[k] = q.stdout; d[k].append([int(x.split(',')[0]) for x in q.stderr.splitlines() if x.count(',') > 3])
        assert out['all'] == out['skip']; a, b = ([s.median(x) for x in zip(*d[k])] for k in ('all', 'skip')); print(p, pol, *(f'{y/x:.3f}' for x, y in zip(a, b)))
P
