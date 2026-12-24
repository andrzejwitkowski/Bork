#!/bin/bash
# variants.sh : every archive of M0 with its switches. SRC = a copy of crates/ with variants.patch applied (default $M/v/exp), M = work dir.
# The tests (tests.sh) also need a line `[workspace]` at the end of the copy's crates/bork_runtime/Cargo.toml.
a=$(dirname "$0")/archives.sh; M1='--cfg m1a --cfg m1b --cfg m1c --cfg m1c="x4"'; X='--cfg xentry --cfg xoff'; H='--cfg cheap --cfg cheap="split"'
printf '%s\n' A T "B1 --cfg m1a" "B2 --cfg m1b" "B3 --cfg m1c --cfg m1c=\"x4\"" "B $M1" "BX $M1 $X" "C $H --cfg mapseed" "D $M1 $H --cfg mapseed" "DX $M1 $X $H --cfg mapseed" \
  "Ares --cfg gateres" "Csplit $H" "Csplitres $H --cfg gateres" "Csplitmap $H --cfg mapseed" \
  "count-A --cfg count" "count-B1 --cfg count --cfg m1a" "count-B2 --cfg count --cfg m1b" "count-B3x4 --cfg count --cfg m1c --cfg m1c=\"x4\"" "count-B3fix28 --cfg count --cfg m1c --cfg m1c=\"fix28\"" \
  "count-B3last --cfg count --cfg m1c --cfg m1c=\"last\"" "count-B --cfg count $M1" "count-X --cfg count $X" "count-BX --cfg count $M1 $X" "count-Ares --cfg count --cfg gateres" | xargs -d '\n' -P 4 -n 1 sh -c "$a \$0"
