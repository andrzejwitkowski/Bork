#!/bin/bash
# matrix.sh <lib> <cells> <variants> [policies] [K,WORK ...] : counts only, so small cells run ${P:-4} at a time; use P=1 for time
# a line of <cells>: program N REP EVERY CACHES
d=$(dirname "$0"); export M BORK D=$d MEM=${MEM:-1G}
sort -u $2 | xargs -P ${P:-4} -L1 $d/build.sh $1 || exit 1
while read -r p; do for v in $3; do for pol in ${4:-rc rc-hybrid}; do for k in ${5:-1,0 256,64}; do echo "$1 $v $p $pol ${k/,/ }"; done; done; done; done < $2 | xargs -P ${P:-4} -L1 $d/run.sh
