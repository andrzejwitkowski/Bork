#!/bin/bash
# perf.sh <K> <WORK> <binary name> <rounds> lib ... : median user instructions, cycles and cache misses of whole runs, rounds interleaved, one process at a time; RAW = file for the single rounds
k=$1; w=$2; b=$3; n=$4; shift 4
for r in $(seq $n); do for l in "$@"; do BORK_ADAPTIVE_GC=${POL:-rc} BORK_ADAPTIVE_GC_K=$k BORK_ADAPTIVE_GC_WORK=$w perf stat -x, -e instructions:u,cycles:u,cache-misses:u,duration_time $M/bin/$l/$b 2>&1 >/dev/null | awk -F, -v l=$l '{v[NR]=$1} END{print l, v[1], v[2], v[3], v[4]}'; done; done | tee -a ${RAW:-/dev/null} |
python3 -c "
import sys,statistics as s
d={}
for x in sys.stdin:
    l,*v=x.split(); d.setdefault(l,[]).append([float(y) for y in v])
f=list(d); b=[s.median(c) for c in zip(*d[f[0]])]
for l in f:
    m=[s.median(c) for c in zip(*d[l])]; print(f'$b $k/$w {l:5} instr={m[0]/b[0]:.4f} cycles={m[1]/b[1]:.3f} misses={m[2]/b[2]:.3f} time={m[3]/b[3]:.3f} (instr {m[0]:.0f})')"
