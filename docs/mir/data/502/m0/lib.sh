#!/bin/bash
# lib.sh : builds lib-m0.a and lib-dbg.a from $M/x/rt (crates/bork_runtime with experiment.patch); drops stale programs only if an archive changed
set -e; cd ${M:?}/x/rt; q() { grep -E '^(error|warning: unused)|-->|Finished' | head -20; }
nice cargo build --release -j1 2>&1 | q; [ ${PIPESTATUS[0]} = 0 ]
nice cargo build --release -j1 --features debug-runtime --target-dir target/dbg 2>&1 | q; [ ${PIPESTATUS[0]} = 0 ]
for l in m0:target dbg:target/dbg; do a=${l#*:}/release/libbork_runtime.a; cmp -s $a $M/lib-${l%%:*}.a || { rm -rf $M/bin/${l%%:*}; cp $a $M/lib-${l%%:*}.a; }; done
