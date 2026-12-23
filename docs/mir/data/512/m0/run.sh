#!/bin/bash
# run.sh bindir prog N policy K WORK label  (WIT* come from the environment)
S=${S:?work directory: x/rt = patched crates/bork_runtime, prog = programs/, out}
o=$(env BORK_ARENA_STATS=1 BORK_ADAPTIVE_GC=$4 BORK_ADAPTIVE_GC_K=$5 BORK_ADAPTIVE_GC_WORK=$6 timeout ${T:-300} $S/$1/$2-$3 2>$S/out/err.$$ | md5sum | cut -c1-6; echo "${PIPESTATUS[0]}")
echo "prog=$2 n=$3 bin=$1 policy=$4 k=$5 work=$6 label=$7 stdout=${o%%$'\n'*} exit=${o##*$'\n'} $(grep -E 'gc stats|gc prune:|gc witness|gc work:|gc memo:' $S/out/err.$$ | tr '\n' ' ')"
[ "${o##*$'\n'}" = 0 ] || tail -3 $S/out/err.$$ >&2; rm -f $S/out/err.$$
