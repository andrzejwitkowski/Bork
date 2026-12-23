#!/bin/bash
# run.sh <lib label> <variant[:M0_X=1...]> <program> <N> <REP> <EVERY> <CACHES> <policy> <K> <WORK> : one process, memory capped, one raw row on stdout
M=${M:?}; f=$3-$4-$5-$6-$7; e=$(mktemp -p $M/out)
avail=$(awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo); need=$([ $(($4 * $7)) -ge 50000 ] && echo 6144 || echo 2048)
row="prog=$3 n=$4 rep=$5 every=$6 caches=$7 policy=$8 k=$9 work=${10} lib=$1 variant=$2"
[ $avail -lt $need ] && { echo "$row status=BLOCKED(mem_available=${avail}M)"; rm $e; exit; }
t0=$(date +%s%N)
o=$(systemd-run --user --scope -q -p MemoryMax=${MEM:-4G} -p MemorySwapMax=0 env BORK_ARENA_STATS=1 BORK_ARENA_SNAPSHOT_ON=1001,1002 BORK_ADAPTIVE_GC=$8 BORK_ADAPTIVE_GC_K=$9 \
 BORK_ADAPTIVE_GC_WORK=${10} M0_VARIANT=${2%%:*} $(echo "$2" | tr ":" "\n" | tail -n +2) timeout ${T:-60} $M/bin/$1/$f 2>$e | md5sum | cut -c1-8; echo ${PIPESTATUS[0]})
ms=$((($(date +%s%N) - t0) / 1000000))
exec 9>$M/out/lock; flock 9
echo "$row stdout=${o%%$'\n'*} exit=${o##*$'\n'} ms=$ms | $(grep -E '^bork gc|^m0 ' $e | tr '\n' '|')"
[ "${o##*$'\n'}" = 0 ] || { echo "EXIT ${o##*$'\n'}: $row" >&2; tail -3 $e >&2; }; rm -f $e
