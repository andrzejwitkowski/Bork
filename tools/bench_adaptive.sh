#!/usr/bin/env bash
# Reproducible benchmark harness for RFC 0008 §12.1 / §13 (issue #394).
# Workload headers `scalable` and `mem-gib` are informational only and ignored by this runner.
#
#   tools/bench_adaptive.sh \
#       --mode smoke|calib|accept \
#       --bork BIN \
#       --runtime-lib LIB \
#       --runs N \
#       [--workloads RE] \
#       [--allocs paged,small] \
#       [--policies off,rc,rc-hybrid,tracing] \
#       [--k K --work W] \
#       [--expect-k K --expect-work W] \
#       [--out FILE]
set -euo pipefail
export LC_ALL=C

mode=""
bork=""
runtime_lib=""
runs=1
workloads_re=""
allocs="paged,small"
policies="off,rc,rc-hybrid,tracing"
override_k=""
override_work=""
expect_k=""
expect_work=""
out_file=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --mode) mode=$2; shift 2 ;;
        --bork) bork=$2; shift 2 ;;
        --runtime-lib) runtime_lib=$2; shift 2 ;;
        --runs) runs=$2; shift 2 ;;
        --workloads) workloads_re=$2; shift 2 ;;
        --allocs) allocs=$2; shift 2 ;;
        --policies) policies=$2; shift 2 ;;
        --k) override_k=$2; shift 2 ;;
        --work) override_work=$2; shift 2 ;;
        --expect-k) expect_k=$2; shift 2 ;;
        --expect-work) expect_work=$2; shift 2 ;;
        --out) out_file=$2; shift 2 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done

case "$mode" in
    smoke|calib|accept) ;;
    *) echo "invalid --mode: $mode (expected smoke|calib|accept)" >&2; exit 2 ;;
esac
[[ -x "$bork" ]] || { echo "compiler not executable: $bork" >&2; exit 2; }
[[ -f "$runtime_lib" ]] || { echo "runtime lib not found: $runtime_lib" >&2; exit 2; }
[[ "$runs" =~ ^[1-9][0-9]*$ ]] || { echo "invalid --runs: $runs" >&2; exit 2; }

if [[ "$mode" == "accept" ]]; then
    if [[ -n "$workloads_re" || "$allocs" != "paged,small" || "$policies" != "off,rc,rc-hybrid,tracing" ]]; then
        echo "accept mode forbids filters" >&2
        exit 2
    fi
    if [[ -n "$override_k" || -n "$override_work" ]]; then
        echo "accept mode forbids --k/--work overrides" >&2
        exit 2
    fi
    if (( runs < 5 )); then
        echo "accept mode requires --runs >= 5" >&2
        exit 2
    fi
    if [[ ! -x /usr/bin/time ]]; then
        echo "accept mode requires /usr/bin/time for peak RSS" >&2
        exit 2
    fi
fi

root=$(cd "$(dirname "$0")/.." && pwd)
wdir="$root/tools/bench_adaptive"
helper="$root/tools/bench_adaptive_helper.py"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

IFS=',' read -r -a alloc_list <<< "$allocs"
IFS=',' read -r -a policy_list <<< "$policies"

# Default scales (REP, L). Smoke uses smaller scales for fast functional checks.
workload_rep() {
    local name=$1 mode=$2
    if [[ "$mode" == "smoke" ]]; then
        case "$name" in
            adaptive_cycles) echo 1 ;;
            last_root_then_idle_loop|adaptive_large_group_retention|survivors_*) echo 20000 ;;
            *) echo 20 ;;
        esac
        return
    fi
    case "$name" in
        adaptive_cycles) echo 5 ;;
        arena_baseline) echo 300 ;;
        adaptive_churn) echo 10000 ;;
        adaptive_churn_noalloc) echo 200000 ;;
        repeat_decrement_big_live_graph) echo 5000 ;;
        weak_observation_heavy) echo 200000 ;;
        last_root_then_idle_loop|adaptive_large_group_retention|survivors_*) echo 1000000000 ;;
        *) echo 100 ;;
    esac
}

if [[ "$mode" == "smoke" ]]; then
    l_default=1000
else
    l_default=50000
fi

# Collect workloads in deterministic order.
mapfile -t all_files < <(find "$wdir" -maxdepth 1 -name '*.bork.in' | sort)
if [[ ${#all_files[@]} -eq 0 ]]; then
    echo "no workloads found in $wdir" >&2
    exit 1
fi

bork_hash_pre=$(sha256sum "$bork" | awk '{print $1}')
lib_hash_pre=$(sha256sum "$runtime_lib" | awk '{print $1}')
echo "# bench_adaptive mode=$mode runs=$runs bork_sha256=$bork_hash_pre lib_sha256=$lib_hash_pre"

if [[ -n "$out_file" ]]; then
    : > "$out_file"
fi

results_tmp="$work/results.jsonl"
: > "$results_tmp"
emit() {
    echo "$1"
    echo "$1" >> "$results_tmp"
    if [[ -n "$out_file" ]]; then
        echo "$1" >> "$out_file"
    fi
}

header_val() {
    local file=$1 key=$2
    awk -v k="// ${key}:" 'index($0, k) == 1 { sub(k, ""); sub(/^ +/, ""); print; exit }' "$file"
}

failures=0
cells=0

subst_scales() {
    local expr=${1//\\n/$'\n'} rep=$2 l=$3
    expr=${expr//@REP@/$rep}
    expr=${expr//@L@/$l}
    printf '%s\n' "$expr"
}

for f in "${all_files[@]}"; do
    name=$(basename "$f" .bork.in)
    if [[ -n "$workloads_re" ]] && ! [[ "$name" =~ $workloads_re ]]; then
        continue
    fi
    steady=$(header_val "$f" steady)
    rlat=$(header_val "$f" rlat)
    check=$(header_val "$f" check)
    expect_exit=$(header_val "$f" expect-exit)
    expect_exit=${expect_exit:-0}
    ops_raw=$(header_val "$f" ops)
    rep=$(workload_rep "$name" "$mode")
    ops_expr=$(subst_scales "$ops_raw" "$rep" "$l_default")
    [[ "$ops_expr" =~ ^[0-9]+([*+][0-9]+)*$ ]] || { echo "invalid ops expr for $name: $ops_expr" >&2; exit 2; }
    ops=$(( ops_expr ))
    check_eff=$(subst_scales "$check" "$rep" "$l_default")
    if [[ "$check_eff" =~ ^([a-zA-Z0-9_]+(>=|<=|==|>|<|=))([0-9]+([*+][0-9]+)+)$ ]]; then
        check_eff="${BASH_REMATCH[1]}$(( BASH_REMATCH[3] ))"
    fi
    expect_off=$(subst_scales "$(header_val "$f" expect-off-stdout)" "$rep" "$l_default")
    expect_gc=$(subst_scales "$(header_val "$f" expect-gc-stdout)" "$rep" "$l_default")
    if [[ "$expect_off" =~ ^[0-9]+([*+][0-9]+)+$ ]]; then expect_off=$(( expect_off )); fi
    if [[ "$expect_gc" =~ ^[0-9]+([*+][0-9]+)+$ ]]; then expect_gc=$(( expect_gc )); fi

    src="$work/${name}.bork"
    bin="$work/${name}"
    sed -e "s/@REP@/$rep/g" -e "s/@L@/$l_default/g" "$f" > "$src"
    BORK_RUNTIME_LIB="$runtime_lib" "$bork" build -o "$bin" "$src"

    args_base=(--mode "$mode" --workload "$name" --binary "$bin" --runs "$runs" --ops "$ops" --expect-exit "$expect_exit" --check "$check_eff")
    [[ -n "$expect_off" ]] && args_base+=(--expect-off-stdout "$expect_off")
    [[ -n "$expect_gc" ]] && args_base+=(--expect-gc-stdout "$expect_gc")
    [[ "$steady" == "1" ]] && args_base+=(--steady)
    [[ "$rlat" == "1" ]] && args_base+=(--rlat)
    [[ -n "$override_k" ]] && args_base+=(--k "$override_k")
    [[ -n "$override_work" ]] && args_base+=(--work "$override_work")
    [[ -n "$expect_k" ]] && args_base+=(--expect-k "$expect_k")
    [[ -n "$expect_work" ]] && args_base+=(--expect-work "$expect_work")

    for alloc in "${alloc_list[@]}"; do
        for policy in "${policy_list[@]}"; do
            cells=$((cells + 1))
            if res=$(python3 "$helper" run-cell "${args_base[@]}" --alloc "$alloc" --policy "$policy"); then
                emit "$res"
            else
                emit "$res"
                failures=$((failures + 1))
            fi
        done
    done
done

if ! python3 "$helper" validate-survivors --mode "$mode" --jsonl "$results_tmp"; then
    failures=$((failures + 1))
fi

bork_hash_post=$(sha256sum "$bork" | awk '{print $1}')
lib_hash_post=$(sha256sum "$runtime_lib" | awk '{print $1}')
if [[ "$bork_hash_pre" != "$bork_hash_post" || "$lib_hash_pre" != "$lib_hash_post" ]]; then
    echo "ERROR: artifact hash changed during benchmark run!" >&2
    exit 1
fi
echo "# done cells=$cells failures=$failures hash_ok=1"
if (( cells == 0 )); then
    echo "ERROR: no benchmark cells matched" >&2
    exit 1
fi
(( failures == 0 ))
