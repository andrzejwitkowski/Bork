#!/usr/bin/env bash
# m1.sh OUT NAME=BINARY.. : the built `m1` tests of the versions in turns, nine rounds, each input in a process of its own.
# Under `scripts/guarded.sh bench`, E0=<docs/mir/data/569>. Give the baseline twice (base=.. again=..): the difference is the noise.
set -euo pipefail
out=$1; shift; : > "$out"
for input in corpus0 shared41 shared41-chain captures; do
    for round in 1 2 3 4 5 6 7 8 9; do
        order=("$@")
        if (( round % 2 == 0 )); then order=(); for v in "$@"; do order=("$v" "${order[@]}"); done; fi
        for v in "${order[@]}"; do
            INPUT=$input "${v#*=}" --nocapture 2>/dev/null | grep '^M1' | sed "s/^M1/${v%%=*}\t$round/" >> "$out"
        done
    done
done
