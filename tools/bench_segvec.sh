#!/usr/bin/env bash
# `Vec` vs `SegVec` (#364): median run time and peak RSS (a proxy for arena bytes; the runtime has no byte counter) of each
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

# "median_seconds peak_rss_kb" of `"$@"` over $runs runs.
measure() {
    local times=() rss=0 i out
    for ((i = 0; i < runs; i++)); do
        /usr/bin/time -o "$work/time" -f '%e %M' "$@" >/dev/null 2>&1 || true
        out=$(tail -1 "$work/time")
        times+=("${out% *}"); rss=${out#* }
    done
    echo "$(printf '%s\n' "${times[@]}" | sort -g | sed -n "$((runs / 2 + 1))p") $rss"
}

printf '%-14s %-8s %9s %12s\n' workload type seconds peak_rss_kb
for src in "$root"/tools/bench_segvec/*.bork.in; do
    name=$(basename "$src" .bork.in)
    for type in Vec SegVec; do
        sed "s/VEC::</$type::</g" "$src" > "$work/$name.$type.bork"
        "$bork" build -o "$work/$name.$type" "$work/$name.$type.bork"
        read -r secs rss < <(measure "$work/$name.$type")
        printf '%-14s %-8s %9s %12s\n' "$name" "$type" "$secs" "$rss"
    done
done
