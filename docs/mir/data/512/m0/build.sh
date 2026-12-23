#!/bin/bash
# build.sh N [debug]: every program of prog/ against the experimental runtime
S=${S:?work directory: x/rt = patched crates/bork_runtime, prog = programs/, out}; N=$1; D=$2; B=$S/bin$D; mkdir -p $B
export LD_LIBRARY_PATH=$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu
export BORK_RUNTIME_LIB=$S/x/rt/target/release/libbork_runtime.a BORK_RUNTIME_DEBUG_LIB=$S/x/rt/target/dbg/release/libbork_runtime.a
BORK=${BORK:-bork}
for t in $S/prog/*.t; do n=$(basename $t .t); sed "s/@N@/$N/g" $t > $B/$n-$N.bork; (cd $B && nice $BORK build ${D:+-g} $n-$N.bork -o $n-$N) >$B/$n.log 2>&1 || { echo "FAIL $n"; head -5 $B/$n.log; }; done
