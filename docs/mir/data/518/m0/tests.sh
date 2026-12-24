#!/bin/bash
# tests.sh NAME [cfg...] : the runtime's own tests on a variant, the ordinary and the debug runtime side by side, each compiled with -j1.
n=$1; shift; f=""; for c in "$@"; do f="$f --cfg $c"; done; cd $M/v/exp
one() { RUSTFLAGS="$f" CARGO_TARGET_DIR=$M/v/t$1 nice -n 10 timeout 500 cargo test -j1 --offline --manifest-path crates/bork_runtime/Cargo.toml $2 $3 --no-fail-fast -- --test-threads=10 > $M/v/$n$1.log 2>&1; echo "== $n${1:- normal}: exit $?" >> $M/v/$n$1.log; }
one "" & one -debug --features debug-runtime & wait
for m in "" -debug; do tail -1 $M/v/$n$m.log; grep -E "^test result|^test .*FAILED|^error" $M/v/$n$m.log | grep -v " 0 passed" | sort | uniq -c; done
