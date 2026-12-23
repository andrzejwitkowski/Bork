#!/bin/bash
# matrix.sh <out> <N> <exact 0|1> <variants file>  : all programs, both policies, both K/WORK; 8 at a time
S=${S:?work directory: x/rt = patched crates/bork_runtime, prog = programs/, out}; export WIT_EXACT=$3
for t in $S/prog/*.t; do p=$(basename $t .t); for pol in rc rc-hybrid; do for k in ${KS:-1,0 256,64}; do while read -r label env; do
 echo "env $env $S/run.sh bin $p $2 $pol ${k/,/ } $label"; done < $4; done; done; done | nice xargs -P 8 -I{} sh -c '{}' > $1
