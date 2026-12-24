#!/bin/bash
# archives.sh NAME [--cfg ...] : one variant from the patched copy $M/v/exp, with the arguments of build.rs. M = work dir. `A` is the untouched source.
set -e; n=$1; shift; mkdir -p $M/lib/$n; src=${SRC:-$M/v/exp}; [ $n = A ] && src=$PWD
(cd $src && rustc --crate-name bork_runtime --crate-type staticlib --edition 2021 -C opt-level=2 "$@" -o $M/lib/$n/libbork_runtime.a crates/bork_runtime/src/lib.rs 2> $M/lib/$n/log) || { grep -A8 "^error" $M/lib/$n/log | head -40; exit 1; }
echo "$n warnings $(grep -c ^warning $M/lib/$n/log || true) $(sha256sum < $M/lib/$n/libbork_runtime.a | cut -c1-16) : $*"
