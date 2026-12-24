#!/bin/bash
# archives.sh NAME [--cfg ...] : one variant from the patched copy $M/v/exp, with the arguments of build.rs. M = work dir. `A` is the runtime of bb07167, from git.
set -e; n=$1; shift; mkdir -p $M/lib/$n; src=${SRC:-$M/v/exp}
if [ $n = A ]; then src=$M/v/base; rm -rf $src; mkdir -p $src; git archive bb07167 crates/bork_runtime | tar x -C $src; fi
(cd $src && rustc --crate-name bork_runtime --crate-type staticlib --edition 2021 -C opt-level=2 "$@" -o $M/lib/$n/libbork_runtime.a crates/bork_runtime/src/lib.rs 2> $M/lib/$n/log) || { grep -A8 "^error" $M/lib/$n/log | head -40; exit 1; }
echo "$n warnings $(grep -c ^warning $M/lib/$n/log || true) $(sha256sum < $M/lib/$n/libbork_runtime.a | cut -c1-16) : $*"
if [ $n = A ] && ! sha256sum < $M/lib/A/libbork_runtime.a | grep -q ^bccfb89c071f43be; then echo "A is not the measured archive (another rustc?)" >&2; exit 1; fi
