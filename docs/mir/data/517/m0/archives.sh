#!/bin/bash
# archives.sh : the runtime variants of M0, from the repo root. M = work dir. Every variant uses the arguments of build.rs plus the listed ones.
# The file is always called libbork_runtime.a, because rustc puts the output name into the member names.
set -e
P=${LLVM23:-$HOME/llvm23-prefix/usr/lib/llvm-23/bin}; export LD_LIBRARY_PATH=$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu
rt() { local n=$1; shift; mkdir -p $M/lib/$n; local t=$(date +%s%N)
  rustc --crate-name bork_runtime --crate-type staticlib --edition 2021 -C opt-level=2 "$@" -o $M/lib/$n/libbork_runtime.a crates/bork_runtime/src/lib.rs 2> $M/lib/$n/log
  echo "$n $(( ($(date +%s%N)-t)/1000000 )) ms, warnings $(grep -c ^warning $M/lib/$n/log || true), $(sha256sum < $M/lib/$n/libbork_runtime.a | cut -c1-16) : $*"; }
case $1 in
plain) rt A; rt B -C codegen-units=1
  rt An -C lto=off                            # 16 units without the thin LTO rustc runs between them
  for v in A B; do c=; [ $v = B ] && c="-C codegen-units=1"
    rt ${v}f32 $c -C llvm-args=-align-all-functions=5; rt ${v}f64 $c -C llvm-args=-align-all-functions=6
    rt ${v}l32 $c -C llvm-args=-align-loops=32; rt ${v}l64 $c -C llvm-args=-align-loops=64
    rt ${v}fl64 $c -C llvm-args="-align-all-functions=6 -align-loops=64"; done ;;
gen) rt Cgen -C profile-generate=$M/prof/C; rt Dgen -C codegen-units=1 -C profile-generate=$M/prof/D ;;
use) rt C -C profile-use=$M/prof/C.profdata; rt D -C codegen-units=1 -C profile-use=$M/prof/D.profdata
  rt Dfl64 -C codegen-units=1 -C profile-use=$M/prof/D.profdata -C llvm-args="-align-all-functions=6 -align-loops=64" ;;
esac
