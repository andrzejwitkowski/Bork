#!/bin/bash
# counters.sh <policy> <program file from ../m0/build.sh> <rounds> lib ... : medians of hardware counters of the program as linked, two groups, rounds interleaved
pol=$1; b=$2; n=$3; shift 3
for ev in instructions:u,cycles:u,L1-icache-load-misses:u,branch-misses:u iTLB-load-misses:u,stalled-cycles-frontend:u,L1-dcache-load-misses:u; do for r in $(seq $n); do for l in "$@"; do BORK_ADAPTIVE_GC=$pol taskset -c ${CORE:-2} perf stat -x, -e $ev $M/bin/$l/$b 2>&1 >/dev/null | awk -F, -v l=$l '{print l, $3, $1}'; done; done; done | python3 -c "
import sys,statistics as s
d={}
for x in sys.stdin:
    l,e,v=x.split(maxsplit=2); d.setdefault(e.replace(':u',''),{}).setdefault(l,[]).append(int(v) if v.strip().isdigit() else None)
for e,m in d.items():
    if any(None in v for v in m.values()): print('$pol $b',e,'UNAVAILABLE'); continue
    b=s.median(next(iter(m.values()))); print('$pol $b',f'{e:26}',*(f'{l}={s.median(v):.0f} ({s.median(v)/max(b,1):.4f}; {min(v)/max(b,1):.3f}-{max(v)/max(b,1):.3f})' for l,v in m.items()))"
