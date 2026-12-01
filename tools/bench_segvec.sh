#!/usr/bin/env bash
# `Vec` vs `SegVec` (#364): median run time (runs alternate Vec/SegVec), peak RSS and the runtime's arena byte counters
# (`BORK_ARENA_STATS=1`: bytes ever allocated, peak live bytes, peak bytes held from the system) of each
# workload in tools/bench_segvec/*.bork.in, with VEC replaced by the class and the factory.
#
#   tools/bench_segvec.sh BORK [runs]
set -euo pipefail
export LC_ALL=C
bork=${1:?usage: $0 BORK [runs]}
runs=${2:-5}
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# One sample of `"$@"`: "seconds peak_rss_kb". A workload that exits nonzero (a failed check, a crash, an abort) stops the run.
sample() {
    /usr/bin/time -o "$work/time" -f '%e %M' "$@" >/dev/null 2>&1 || { echo "FAILED: $*" >&2; exit 1; }
    tail -1 "$work/time"
}

median() { printf '%s\n' "$@" | sort -g | sed -n "$((($# + 1) / 2))p"; }

raw=()
printf '%-20s %-8s %9s %12s %14s %14s %14s\n' workload type seconds peak_rss_kb arena_alloc arena_peak_live arena_footprint
for src in "$root"/tools/bench_segvec/*.bork.in; do
    name=$(basename "$src" .bork.in)
    # Both executables are built before any run, and each round runs them in alternating order (Vec first on even rounds),
    # so cache, clock and thermal state do not favour one type.
    for type in Vec SegVec; do
        sed "s/VEC::</$type::</g" "$src" > "$work/$name.$type.bork"
        "$bork" build -o "$work/$name.$type" "$work/$name.$type.bork"
    done
    secs_Vec=(); secs_SegVec=(); rss_Vec=0; rss_SegVec=0
    for ((i = 0; i < runs; i++)); do
        order=(Vec SegVec); ((i % 2)) && order=(SegVec Vec)
        for type in "${order[@]}"; do
            read -r secs rss < <(sample "$work/$name.$type")
            eval "secs_$type+=(\"\$secs\")"; eval "rss_$type=\$rss"
            raw+=("$(printf '%-20s round %d  %-6s %ss  (%s ran %s)' "$name" "$i" "$type" "$secs" "$type" "$([[ ${order[0]} == "$type" ]] && echo first || echo second)")")
        done
    done
    for type in Vec SegVec; do
        # One extra, untimed run for the arena counters.
        stats=$(BORK_ARENA_STATS=1 "$work/$name.$type" 2>&1 >/dev/null | sed -n 's/.*allocated_bytes=\([0-9]*\) peak_live_bytes=\([0-9]*\) peak_footprint_bytes=\([0-9]*\).*/\1 \2 \3/p')
        eval "secs=(\"\${secs_$type[@]}\")"; eval "rss=\$rss_$type"
        printf '%-20s %-8s %9s %12s %14s %14s %14s\n' "$name" "$type" "$(median "${secs[@]}")" "$rss" $stats
    done
done

# Every sample with its round and whether the type ran first or second in it, so order effects can be read off.
printf '\nraw samples:\n'
printf '%s\n' "${raw[@]}"
