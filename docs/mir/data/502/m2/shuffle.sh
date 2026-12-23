#!/bin/bash
# shuffle.sh <policy> <program file from build.sh> <seeds> <runs per seed> lib ... : one program in many random function orders (shuffle-clang.sh.txt)
# M = work dir with bin/, lib-*.a, shuf/bin/clang; BORK = compiler; RAW = file for every run. The first lib is the reference.
pol=$1; b=$2; s=$3; n=$4; shift 4; export LD_LIBRARY_PATH=$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu; export pol b
for l in "$@"; do for i in $(seq $s); do echo $l $i; done; done | xargs -P 4 -L1 sh -c 'f=$M/shuf/$b-$0-$1; [ -x $f ] || { cp $M/bin/$0/$b.bork $f.bork; cd $M/shuf && SEED=$1 PATH=$M/shuf/bin:$PATH BORK_RUNTIME_LIB=$M/lib-$0.a $BORK build $f.bork -o $f >$f.log 2>&1 || echo "BUILD FAIL $f"; }'
for r in $(seq $n); do for i in $(seq $s); do for l in "$@"; do echo "$pol $b $l $i $(BORK_ADAPTIVE_GC=$pol taskset -c ${CORE:-2} perf stat -x, -e instructions:u,cycles:u,L1-icache-load-misses:u $M/shuf/$b-$l-$i 2>&1 >/dev/null | awk -F, '{printf "%s ", $1}')"; done; done; done | tee -a ${RAW:-/dev/null} |
python3 -c "
import sys,random,statistics as s
d={}
for x in sys.stdin:
    _,_,l,i,*v=x.split(); d.setdefault(l,{}).setdefault(int(i),[]).append([int(y) for y in v])
m={l:[[s.median(c) for c in zip(*r)] for r in v.values()] for l,v in d.items()}; f=list(m)[0]; rng=random.Random(1)
mean=lambda v,k: s.mean(x[k] for x in v); B=s.mean(x[1] for x in m[f])
for l,v in m.items():
    boot=sorted(mean(rng.choices(v,k=len(v)),1)/mean(rng.choices(m[f],k=len(m[f])),1) for _ in range(4000)); q=sorted(x[1]/B for x in v)
    print(f'$pol $b {l:9} instr {mean(v,0)/mean(m[f],0):.5f} cycles, mean over {len(v)} orders {mean(v,1)/B:.4f} [95% {boot[100]:.4f}-{boot[3899]:.4f}] median {q[len(q)//2]:.4f} range {q[0]:.3f}-{q[-1]:.3f} icache misses {mean(v,2)/1e6:.1f}M')"
