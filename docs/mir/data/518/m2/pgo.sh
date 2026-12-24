#!/bin/bash
# pgo.sh profiles|link|run : the limited PGO control of #518: bb07167 (A), M1 (91805a0) and M2 (HEAD), each as `none` and as `pgo` with a temporary profile of its own, which is not committed.
# Fixed before its first run: five programs under rc, 21 placements x 3 runs. None of them is in the training set of tools/pgo_runtime.sh. M = work dir of ../m0, LLVM_PROFDATA of rustc's LLVM.
set -e; export LC_ALL=C; D=docs/mir/data/518; m() { python3 $D/m0/m518.py "$@"; }; L=A,M1,M2,Apgo,M1pgo,M2pgo; C=upd/rc,pop/rc,churn/rc,hcycle/rc,vec/rc; B=$PWD/target/release/bork
case $1 in
profiles) for x in A:bb07167 M1:91805a0 M2:HEAD; do n=${x%:*}; t=$M/pgo/$n; rm -rf $t; mkdir -p $t $M/lib/${n}pgo; git archive ${x#*:} crates/bork_runtime tools build build.rs | tar x -C $t
    (cd $t && tools/pgo_runtime.sh $B $t/out > $t/log 2>&1 && rustc --crate-name bork_runtime --crate-type staticlib --edition 2021 -C opt-level=2 -C codegen-units=1 -C profile-use=$t/out/runtime.profdata -o $M/lib/${n}pgo/libbork_runtime.a crates/bork_runtime/src/lib.rs 2> $M/lib/${n}pgo/log
      [ ! -s $M/lib/${n}pgo/log ] && echo "${n}pgo archive $(sha256sum < $M/lib/${n}pgo/libbork_runtime.a | cut -d' ' -f1) $(grep profile_sha3 $t/out/manifest.txt)" || echo "$n FAILED") & done; wait ;;
link) rm -f $M/x/*; m orders /dev/null $C $L 1-21 -1 ;;
run) rm -f $M/p-orders.jsonl; m orders $M/p-orders.jsonl $C $L 1-21 3; m table $M/p-orders.jsonl unpaired M1:A,M2:M1,M2:A,M1pgo:Apgo,M2pgo:M1pgo,M2pgo:Apgo,Apgo:A,M1pgo:M1,M2pgo:M2 > $M/p-orders.md ;;
esac
