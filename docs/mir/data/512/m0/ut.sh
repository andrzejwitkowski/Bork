#!/bin/bash
# ut.sh label filter VAR=.. : unit tests of the experiment with the oracle
S=${S:?work directory: x/rt = patched crates/bork_runtime, prog = programs/, out}; l=$1 f=$2; shift 2
env WIT_EXACT=1 "$@" nice timeout 55 $S/rt_tests $f --test-threads=2 --nocapture > $S/out/ut-$l.txt 2>&1; echo "$l [$*] rc=$? $(grep -E '^test result' $S/out/ut-$l.txt | tail -1) $(grep -oE 'garbage oracle: [a-z ]*(live but garbage|differs)|garbage kept' $S/out/ut-$l.txt | sort | uniq -c | tr '\n' ';')"
