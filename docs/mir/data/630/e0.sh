#!/usr/bin/env bash
# e0.sh WORKTREE OUT: ../569/e0.rs over cases p, m and b in that worktree; writes OUT-p.tsv, OUT-m.tsv, OUT-b.tsv. Run for the
# base and the head under scripts/guarded.sh, then compare with addresses masked (sed -E s/0x[0-9a-f]+/0x../g).
set -euo pipefail
cd "$1"; out=$2; D=$PWD/docs/mir/data/569
cp $D/e0.rs tests/zz_e0.rs
trap 'rm -f tests/zz_e0.rs' EXIT
for x in p m b; do E0=$D CASES=$D/cases-$x.tsv OUT=$out-$x.tsv cargo test --profile ci --features codegen --test zz_e0 e0 -- --exact; done
