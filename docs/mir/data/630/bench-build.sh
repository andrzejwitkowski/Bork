#!/usr/bin/env bash
# bench-build.sh HEAD_WORKTREE [head] : every binary the measurements need, one after another, into HEAD_WORKTREE/target/630/bench.
# `head`: only those of head again, the others kept. One job of scripts/guarded.sh. Beside the head worktree, detached worktrees of the versions compared:
#   git worktree add --detach ../630-d11base 09077342   # D11 base
#   git worktree add --detach ../630-base 0b2de200      # D11 r3, M1 base, corpus and E0 base
#   git worktree add --detach ../630-ref 7872b524       # runtime reference (R1-R4)
set -euo pipefail
H=$(realpath "$1"); W=$(dirname "$H"); B=$H/target/630/bench; mkdir -p "$B"
export DATA=$H/docs/mir/data/569
cost() {  # NAME WORKTREE
    (cd "$2" && cp "$H/docs/mir/data/569/cost.rs" tests/ && RUSTFLAGS="--cfg e0_plain" CARGO_TARGET_DIR=$PWD/target/plain cargo test --release --no-run --test cost && cp "$(ls -t target/plain/release/deps/cost-* | grep -v '\.d$' | head -n 1)" "$B/cost-$1" && rm tests/cost.rs)
}
only=${2:-all}
if [ "$only" = all ]; then
    cost base "$W/630-d11base"; cp "$B/cost-base" "$B/cost-again"
    cost r3 "$W/630-base"
fi
cost k "$H"
m1() {  # NAME WORKTREE
    (cd "$2" && cp "$H/docs/mir/data/630/m1.rs" tests/ && cargo test --release --no-run --test m1 2> "$B/m1-$1.log" && cp "$(grep -oE 'target/release/deps/m1-[0-9a-f]+' "$B/m1-$1.log" | head -n 1)" "$B/m1-$1" && rm tests/m1.rs)
}
if [ "$only" = all ]; then m1 base "$W/630-base"; cp "$B/m1-base" "$B/m1-again"; fi
m1 head "$H"
# Runtime: both compilers with the release profile.
if [ "$only" = all ]; then (cd "$W/630-ref" && cargo build --release --features codegen --bin bork && cp target/release/bork "$B/bork-ref"); fi
(cd "$H" && cargo build --release --features codegen --bin bork && cp target/release/bork "$B/bork-head")
sha256sum "$B"/cost-* "$B"/m1-base "$B"/m1-head "$B"/bork-ref "$B"/bork-head
