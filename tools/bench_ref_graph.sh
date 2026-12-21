#!/usr/bin/env bash
# Benchmark SmallArena vs Paged on a linked object graph (#393 / RFC 0008 A6).
#
#   tools/bench_ref_graph.sh BORK RUNS NODES
set -euo pipefail
export LC_ALL=C

bork=${1:?usage: $0 BORK RUNS NODES}
runs=${2:?usage: $0 BORK RUNS NODES}
nodes=${3:?usage: $0 BORK RUNS NODES}

if ! [[ "$runs" =~ ^[1-9][0-9]*$ ]]; then
    echo "invalid runs: $runs" >&2
    exit 2
fi
if ! [[ "$nodes" =~ ^[1-9][0-9]*$ ]]; then
    echo "invalid nodes: $nodes" >&2
    exit 2
fi
if [[ ! -x "$bork" ]]; then
    echo "compiler not executable: $bork" >&2
    exit 2
fi

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

sed "s/NODES/$nodes/g" "$root/tools/bench/ref_graph.bork.in" > "$work/ref_graph.bork"
"$bork" build -o "$work/ref_graph" "$work/ref_graph.bork"

mode_env() {
    local mode=$1 stats=$2
    if [[ "$mode" == "paged" ]]; then
        MODE_ENV=(BORK_ADAPTIVE_GC=off BORK_ADAPTIVE_GC_EAGER=0 BORK_ARENA_PAGED=1)
    else
        MODE_ENV=(-u BORK_ARENA_PAGED BORK_ADAPTIVE_GC=off BORK_ADAPTIVE_GC_EAGER=0)
    fi
    if [[ "$stats" == "1" ]]; then
        MODE_ENV+=(BORK_ARENA_STATS=1)
    else
        MODE_ENV=(-u BORK_ARENA_STATS "${MODE_ENV[@]}")
    fi
}

sample() {
    local mode=$1
    mode_env "$mode" 0
    env "${MODE_ENV[@]}" /usr/bin/time -o "$work/time" -f '%e %M' "$work/ref_graph" >/dev/null 2>&1 || {
        echo "FAILED ($mode run)" >&2
        exit 1
    }
    tail -1 "$work/time"
}

median() {
    printf '%s\n' "$@" | sort -g | awk '
        { a[NR] = $1 }
        END {
            if (NR == 0) exit 1
            if (NR % 2 == 1) printf "%s\n", a[(NR + 1) / 2]
            else printf "%.2f\n", (a[NR / 2] + a[NR / 2 + 1]) / 2
        }'
}
max_val() { printf '%s\n' "$@" | sort -n | tail -1; }

extract_kv() {
    local line=$1 key=$2
    printf '%s\n' "$line" | tr ' ' '\n' | awk -F= -v k="$key" '$1 == k { print $2; exit }'
}

secs_paged=(); rss_paged=()
secs_small=(); rss_small=()
raw=()

for ((i = 0; i < runs; i++)); do
    order=(paged small)
    ((i % 2)) && order=(small paged)
    for mode in "${order[@]}"; do
        read -r secs rss < <(sample "$mode")
        if [[ "$mode" == "paged" ]]; then
            secs_paged+=("$secs"); rss_paged+=("$rss")
        else
            secs_small+=("$secs"); rss_small+=("$rss")
        fi
        pos=second
        [[ "${order[0]}" == "$mode" ]] && pos=first
        raw+=("$(printf 'round %d  %-5s  %ss  peak_rss=%sKB  (%s ran %s)' "$i" "$mode" "$secs" "$rss" "$mode" "$pos")")
    done
done

stats_report() {
    local mode=$1 out stats_line meta_line
    mode_env "$mode" 1
    out=$(env "${MODE_ENV[@]}" "$work/ref_graph" 2>&1 >/dev/null) || {
        echo "FAILED ($mode stats run): $out" >&2
        exit 1
    }
    stats_line=$(printf '%s\n' "$out" | grep '^bork arena stats:' || true)
    meta_line=$(printf '%s\n' "$out" | grep '^bork arena meta:' || true)
    if [[ -z "$stats_line" || -z "$meta_line" ]]; then
        echo "missing stats lines for $mode: $out" >&2
        exit 1
    fi
    local dyn_small dyn_paged alloc peak_live reserved class_res class_live peak_ctrl peak_ctrl_cap peak_payloads peak_drop meta
    alloc=$(extract_kv "$stats_line" allocated_bytes)
    peak_live=$(extract_kv "$stats_line" peak_live_bytes)
    reserved=$(extract_kv "$stats_line" peak_footprint_bytes)
    class_res=$(extract_kv "$meta_line" class_reserved_bytes)
    class_live=$(extract_kv "$meta_line" class_live_bytes)
    peak_ctrl=$(extract_kv "$meta_line" peak_controls)
    peak_ctrl_cap=$(extract_kv "$meta_line" peak_controls_capacity)
    peak_payloads=$(extract_kv "$meta_line" peak_payloads)
    peak_drop=$(extract_kv "$meta_line" peak_drop_capacity_bytes)
    meta=$(extract_kv "$meta_line" meta_bytes)
    dyn_small=$(extract_kv "$meta_line" dynamic_small)
    dyn_paged=$(extract_kv "$meta_line" dynamic_paged)
    for v in "$alloc" "$peak_live" "$reserved" "$class_res" "$class_live" "$peak_ctrl" "$peak_ctrl_cap" "$peak_payloads" "$peak_drop" "$meta" "$dyn_small" "$dyn_paged"; do
        if [[ -z "$v" ]]; then
            echo "incomplete stats output for $mode: $out" >&2
            exit 1
        fi
    done
    if [[ "$mode" == "paged" ]]; then
        if [[ "$class_res" -ne 0 || "$dyn_small" -ne 0 || "$dyn_paged" -lt "$nodes" ]]; then
            echo "invalid paged counters: class_res=$class_res dynamic_small=$dyn_small dynamic_paged=$dyn_paged (expected 0, 0, >= $nodes)" >&2
            exit 1
        fi
    else
        if [[ "$class_res" -eq 0 || "$dyn_small" -lt "$nodes" || "$dyn_paged" -ne 0 ]]; then
            echo "invalid small counters: class_res=$class_res dynamic_small=$dyn_small dynamic_paged=$dyn_paged (expected >0, >= $nodes, 0)" >&2
            exit 1
        fi
    fi
    if [[ "$peak_ctrl" -lt "$nodes" ]]; then
        echo "heuristic check failed: expected peak_controls >= $nodes for $mode, got $peak_ctrl" >&2
        exit 1
    fi
    printf '%s %s %s %s %s %s %s %s %s %s' \
        "$alloc" "$peak_live" "$reserved" "$class_res" "$class_live" \
        "$peak_ctrl" "$peak_ctrl_cap" "$peak_payloads" "$peak_drop" "$meta"
}

echo "nodes=$nodes runs=$runs"
printf '%-6s %8s %10s %14s %12s %14s %12s %10s %12s %14s %12s %12s %16s\n' \
    mode med_s max_rss_kb allocated peak_live reserved class_res class_live peak_ctrl peak_ctrl_cap peak_payload peak_drop meta_at_teardown

for mode in paged small; do
    stats_out=$(stats_report "$mode")
    read -r alloc peak_live reserved class_res class_live peak_ctrl peak_ctrl_cap peak_payloads peak_drop meta <<< "$stats_out"
    if [[ "$mode" == "paged" ]]; then
        med=$(median "${secs_paged[@]}")
        rss=$(max_val "${rss_paged[@]}")
    else
        med=$(median "${secs_small[@]}")
        rss=$(max_val "${rss_small[@]}")
    fi
    printf '%-6s %8s %10s %14s %12s %14s %12s %10s %12s %14s %12s %12s %16s\n' \
        "$mode" "$med" "$rss" "$alloc" "$peak_live" "$reserved" "$class_res" "$class_live" \
        "$peak_ctrl" "$peak_ctrl_cap" "$peak_payloads" "$peak_drop" "$meta"
done

printf '\nraw samples:\n'
printf '%s\n' "${raw[@]}"
