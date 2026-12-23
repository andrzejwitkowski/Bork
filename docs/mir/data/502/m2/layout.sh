#!/bin/bash
# layout.sh <policy> <program file from build.sh, without the lib dir> <rounds> lib ... : cycles over 12 placements of the program's code (method of #501)
# M = work dir with bin/, lib-*.a and lay/bin/clang (layout-clang.sh.txt); RAW = file for every run
pol=$1; b=$2; n=$3; shift 3; P="0 16 32 48 64 80 96 112 128 144 160 176"
export LD_LIBRARY_PATH=$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu
for l in "$@"; do for p in $P; do f=$M/lay/$b-$l-$p; [ -x $f ] || (cd $M/lay && cp $M/bin/$l/$b.bork $b-$l-$p.bork && PAD=$p PATH=$M/lay/bin:$PATH BORK_RUNTIME_LIB=$M/lib-$l.a $BORK build $b-$l-$p.bork -o $f >/dev/null 2>&1) || exit 1; done; done
for r in $(seq $n); do for p in $P; do for l in "$@"; do echo "$pol $b $l $p $(BORK_ADAPTIVE_GC=$pol taskset -c ${CORE:-2} perf stat -x, -e instructions:u,cycles:u $M/lay/$b-$l-$p 2>&1 >/dev/null | awk -F, '{printf "%s ", $1}')"; done; done; done | tee -a ${RAW:-/dev/null} |
python3 -c "
import sys,statistics as s
d={}
for x in sys.stdin:
    pol,b,l,p,i,c=x.split(); d.setdefault(l,{}).setdefault(int(p),[]).append((int(i),int(c)))
base=None
for l,v in d.items():
    m=[s.median(y[1] for y in v[p]) for p in sorted(v)]; i=s.median(y[0] for p in v for y in v[p]); base=base or (i,m)
    print(f'$pol $b {l:5} instructions {i/base[0]:.4f}  cycles over 12 placements: median {s.median(m)/s.median(base[1]):.4f} mean {s.mean(m)/s.mean(base[1]):.4f} min {min(m)/min(base[1]):.4f}  spread of itself {max(m)/min(m):.3f}')"
