#!/usr/bin/env bash
# pass_cost.sh OUT : M2 and M3 in the root of a clean head worktree, as one guarded job with nothing else building.
set -euo pipefail
out=$(realpath -m "$1"); D=$(dirname "$0"); test -z "$(git status --porcelain src)"
trap 'git checkout -q src/mir/plan/together.rs; rm -f src/mir/plan/together/pass_cost.rs' EXIT
cp "$D/pass_cost.rs" src/mir/plan/together/pass_cost.rs
printf '#[cfg(test)]\nmod pass_cost;\n' >> src/mir/plan/together.rs
E0=$PWD/docs/mir/data/569 cargo test --release --features codegen --lib together::pass_cost -- --nocapture | tee "$out" | grep '^PASS'
