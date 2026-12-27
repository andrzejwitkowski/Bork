#!/usr/bin/env bash
# cost.sh OUT NAME=BINARY.. : the built `cost` tests of the versions in turns, five rounds, each input in a process of its own. Under `scripts/guarded.sh bench`.
# Give the baseline twice (base=.. again=..): the difference of the two is the noise.
set -euo pipefail
out=$1; shift; : > "$out"
for input in corpus0 chain4000 self1000 shared41 shared41-chain captures; do
    for round in 1 2 3 4 5; do
        for v in "$@"; do
            INPUT=$input "${v#*=}" --nocapture 2>/dev/null | grep '^COST' | sed "s/^COST/${v%%=*}\t$round/" >> "$out"
        done
    done
done
