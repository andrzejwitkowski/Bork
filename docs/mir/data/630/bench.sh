#!/usr/bin/env bash
# bench.sh HEAD_WORKTREE : D11, M1/M4 and R1-R4 once, in turn, on the binaries of bench-build.sh. Writes beside this file.
# Under `scripts/guarded.sh bench` with nothing else building; M2/M3 are `pass_cost.sh`, run after it.
set -uo pipefail
H=$(realpath "$1"); B=$H/target/630/bench; D=$H/docs/mir/data/630; export E0=$H/docs/mir/data/569
cd "$H"
echo "== D11"; timeout 1800 bash docs/mir/data/569/cost.sh $D/cost.tsv base=$B/cost-base r3=$B/cost-r3 k=$B/cost-k again=$B/cost-again; python3 docs/mir/data/569/cost.py $D/cost.tsv > $D/cost.txt; echo "cost.py exit $?" >> $D/cost.txt; cat $D/cost.txt
echo "== M1"; timeout 1800 bash $D/m1.sh $D/m1.tsv base=$B/m1-base head=$B/m1-head again=$B/m1-again; python3 $D/m1.py $D/m1.tsv > $D/m1.txt; echo "m1.py exit $?" >> $D/m1.txt; cat $D/m1.txt
echo "== R"; timeout 2400 python3 $D/runtime.py $B/bork-ref $B/bork-head $H/target/630/runtime > $D/runtime.txt 2>&1; echo "runtime.py exit $?" >> $D/runtime.txt; cp target/630/runtime/runtime.tsv $D/runtime.tsv; tail -40 $D/runtime.txt
