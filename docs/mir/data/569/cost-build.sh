#!/usr/bin/env bash
# cost-build.sh NAME DIR : in the root of a worktree with the version to measure (see run.sh), builds its `cost` test without the instruments of common.patch and puts it into DIR/cost-NAME.
# The unmodified compiler is built the same way. DATA as for run.sh. Then, with nothing else running:
#   E0=<this directory> scripts/guarded.sh bench cost.sh cost.tsv base=DIR/cost-base r3=DIR/cost-r3 k=DIR/cost-k again=DIR/cost-again     (again: a copy of cost-base)
set -euo pipefail
D=$(realpath "${DATA:-$(dirname "$0")}"); mkdir -p "$2"; cp "$D/cost.rs" tests/
RUSTFLAGS="--cfg e0_plain" CARGO_TARGET_DIR=$PWD/target/plain scripts/guarded.sh cargo test --release --no-run --test cost
cp "$(ls -t target/plain/release/deps/cost-* | grep -v '\.d$' | head -n 1)" "$2/cost-$1"; rm tests/cost.rs
