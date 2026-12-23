#!/bin/bash
# build.sh <lib label> <program> <N> <REP> [EVERY] [CACHES] : M = work directory with lib-<label>.a, BORK = compiler (sha256 in MANIFEST.txt)
M=${M:?}; BORK=${BORK:?}; T=$(dirname "$0")/../../../../../tools/bench_adaptive/extra; [ "$1" = dbg ] && G=-g
f=$2-$3-$4-${5:-100}-${6:-1}; b=$M/bin/$1; mkdir -p $b; [ -x $b/$f ] && exit 0
s=$T/$2.bork.in; [ -f $s ] || s=$T/../$2.bork.in
sed "s/100001/$(($3 + 1))/g; s/100000/$3/g; s/@N@/$3/g; s/@REP@/$4/g; s/@L@/$4/g; s/@EVERY@/${5:-100}/g; s/@CACHES@/${6:-1}/g" $s > $b/$f.bork
export LD_LIBRARY_PATH=$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu BORK_RUNTIME_LIB=$M/lib-$1.a BORK_RUNTIME_DEBUG_LIB=$M/lib-$1.a
(cd $b && nice $BORK build $G $f.bork -o $f) > $b/$f.log 2>&1 || { echo "BUILD FAIL $f"; grep -v '^$' $b/$f.log | head -8; exit 1; }
