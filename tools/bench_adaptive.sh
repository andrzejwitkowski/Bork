#!/usr/bin/env bash
# Reproducible benchmark harness for RFC 0008 §12.1 / §13 (issue #394).
# Workload headers `scalable` and `mem-gib` are informational only and ignored by this runner.
#
#   tools/bench_adaptive.sh \
#       --mode smoke|calib|accept \
#       --bork BIN \
#       [--runtime-lib LIB] \              (default: the archive of build.rs that BORK links; that is the one users get)
#       [--layout LIST] \                  (bork build --layout, always strict; pgo excludes --runtime-lib)
#       --runs N \
#       [--workloads RE] \
#       [--allocs paged,small] \
#       [--policies off,rc,rc-hybrid,tracing] \
#       [--k K --work W] \
#       [--expect-k K --expect-work W] \   (required in --mode accept)
#       [--out FILE]
set -euo pipefail
export LC_ALL=C

mode=""
bork=""
runtime_lib=""
layout=""
timeout_s=""
budget_s=""
resume=""
override_rep=""
override_l=""
campaign_id=""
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
        --layout) layout=$2; [[ -n "$layout" ]] || { echo "--layout needs a value" >&2; exit 2; }; shift 2 ;;
        --timeout-s) timeout_s=$2; shift 2 ;;
        --budget-s) budget_s=$2; shift 2 ;;
        --resume) resume=1; shift ;;
        --rep) override_rep=$2; shift 2 ;;
        --campaign-id) campaign_id=$2; shift 2 ;;
        --l) override_l=$2; shift 2 ;;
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
[[ -z "$runtime_lib" || -f "$runtime_lib" ]] || { echo "runtime lib not found: $runtime_lib" >&2; exit 2; }
[[ "$runs" =~ ^[1-9][0-9]*$ ]] || { echo "invalid --runs: $runs" >&2; exit 2; }

root=$(cd "$(dirname "$0")/.." && pwd)
wdir="$root/tools/bench_adaptive"
manifest="$wdir/manifest.txt"
helper="$root/tools/bench_adaptive_helper.py"

if [[ "$mode" == "accept" ]]; then
    if [[ -n "$workloads_re" || "$allocs" != "paged,small" || "$policies" != "off,rc,rc-hybrid,tracing" ]]; then
        echo "accept mode forbids filters" >&2
        exit 2
    fi
    if [[ -n "$override_k" || -n "$override_work" ]]; then
        echo "accept mode forbids --k/--work overrides" >&2
        exit 2
    fi
    if [[ -n "$override_rep" || -n "$override_l" ]]; then
        echo "accept mode forbids --rep/--l overrides" >&2
        exit 2
    fi
    if [[ -z "$expect_k" || -z "$expect_work" ]]; then
        echo "accept mode requires --expect-k and --expect-work" >&2
        exit 2
    fi
    python3 "$helper" validate-expect --expect-k "$expect_k" --expect-work "$expect_work"
    python3 "$helper" validate-manifest-dir --manifest "$manifest" --dir "$wdir"
    if (( runs < 5 )); then
        echo "accept mode requires --runs >= 5" >&2
        exit 2
    fi
    if [[ ! -x /usr/bin/time ]]; then
        echo "accept mode requires /usr/bin/time for peak RSS" >&2
        exit 2
    fi
elif [[ -n "$expect_k" || -n "$expect_work" ]]; then
    if [[ -z "$expect_k" || -z "$expect_work" ]]; then
        echo "--expect-k and --expect-work must be supplied together" >&2
        exit 2
    fi
    python3 "$helper" validate-expect --expect-k "$expect_k" --expect-work "$expect_work"
fi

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

# How the programs of this campaign are built. The first build shows whether the compiler can do it, and which runtime it links.
build_args=(--bork "$bork")
[[ -n "$runtime_lib" ]] && build_args+=(--runtime-lib "$runtime_lib")
[[ -n "$layout" ]] && build_args+=(--layout "$layout")
printf 'fun main() {}\n' > "$work/probe.bork"
probe_args=()
[[ -n "$out_file" ]] && probe_args=(--campaign "$out_file")
linked_lib=$(python3 "$helper" build-program "${build_args[@]}" "${probe_args[@]}" --src "$work/probe.bork" --out "$work/probe") || exit 2

bork_hash_pre=$(sha256sum "$bork" | awk '{print $1}')
lib_hash_pre=$(sha256sum "$linked_lib" | awk '{print $1}')
header_line="# bench_adaptive mode=$mode runs=$runs bork_sha256=$bork_hash_pre lib_sha256=$lib_hash_pre layout=${layout:-default}"
echo "$header_line"

results_tmp="$work/results.jsonl"
paired_tmp="$work/paired_diff.jsonl"
: > "$results_tmp"
: > "$paired_tmp"
if [[ -n "$resume" && -z "$out_file" ]]; then
    echo "--resume requires --out" >&2
    exit 2
fi
if [[ -n "$out_file" ]]; then
    if [[ -s "$out_file" ]]; then
        # Raw data is never overwritten; a truncated last record must not swallow the next one.
        [[ -n "$resume" ]] || { echo "refusing to overwrite $out_file (use --resume)" >&2; exit 2; }
        [[ -z "$(tail -c1 "$out_file")" ]] || echo >> "$out_file"
    fi
    printf '%s\n' "$header_line" >> "$out_file"
fi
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
    rep=${override_rep:-$rep}
    l_default=${override_l:-$l_default}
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
    # The compiler is not byte-reproducible and `cell_id` covers the binary, so a campaign keeps what it built:
    # resume measures the same executable. Built aside and renamed, so an interrupted build is never reused.
    if [[ -n "$out_file" ]]; then
        key=$(printf '%s' "$(sha256sum < "$src") $bork_hash_pre $lib_hash_pre ${layout:-default}" | sha256sum | cut -c1-16)
        mkdir -p "$out_file.bin"
        bin="$out_file.bin/$name-$key"
    fi
    # A program from before is measured again only if it is still what its record says.
    python3 "$helper" build-program "${build_args[@]}" --keep --src "$src" --out "$bin" > /dev/null

    args_base=(--mode "$mode" --workload "$name" --binary "$bin" --runs "$runs" --ops "$ops" --expect-exit "$expect_exit" --check "$check_eff" --bork-sha256 "$bork_hash_pre" --lib-sha256 "$lib_hash_pre")
    [[ -n "$expect_off" ]] && args_base+=(--expect-off-stdout "$expect_off")
    [[ -n "$expect_gc" ]] && args_base+=(--expect-gc-stdout "$expect_gc")
    [[ "$steady" == "1" ]] && args_base+=(--steady)
    [[ "$rlat" == "1" ]] && args_base+=(--rlat)
    args_base+=(--src "$src" --rep "$rep" --l "$l_default")
    [[ -n "$layout" ]] && args_base+=(--layout "$layout")
    [[ -n "$campaign_id" ]] && args_base+=(--campaign-id "$campaign_id")
    [[ -n "$timeout_s" ]] && args_base+=(--timeout-s "$timeout_s")
    [[ -n "$resume" ]] && args_base+=(--resume "$out_file")
    [[ -n "$override_k" ]] && args_base+=(--k "$override_k")
    [[ -n "$override_work" ]] && args_base+=(--work "$override_work")
    [[ -n "$expect_k" ]] && args_base+=(--expect-k "$expect_k")
    [[ -n "$expect_work" ]] && args_base+=(--expect-work "$expect_work")

    for alloc in "${alloc_list[@]}"; do
        for policy in "${policy_list[@]}"; do
            cells=$((cells + 1))
            # Checked between cells only. Past it nothing is measured, but a completed cell is still reused.
            spent=()
            if [[ -n "$budget_s" ]] && (( SECONDS >= budget_s )); then
                spent=(--budget-exhausted)
            fi
            if res=$(python3 "$helper" run-cell "${args_base[@]}" --alloc "$alloc" --policy "$policy" "${spent[@]}"); then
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
lib_hash_post=$(sha256sum "$linked_lib" | awk '{print $1}')
if [[ "$bork_hash_pre" != "$bork_hash_post" || "$lib_hash_pre" != "$lib_hash_post" ]]; then
    echo "ERROR: artifact hash changed during benchmark run!" >&2
    exit 1
fi

if [[ "$mode" == "accept" ]]; then
    for alloc in "${alloc_list[@]}"; do
        for policy in "${policy_list[@]}"; do
            for spec in \
                "alloc_ref_lifecycle_ns_diff:op_alloc:op_alloc_ctl:1" \
                "ref_update_ns_diff:op_ref_update:op_ref_ctl:2"
            do
                IFS=':' read -r pname op_name ctl_name dmult <<< "$spec"
                if [[ -n "$budget_s" ]] && (( SECONDS >= budget_s )); then
                    pd="{\"pair\":\"$pname\",\"alloc\":\"$alloc\",\"policy\":\"$policy\",\"status\":\"NOT_RUN(campaign_budget)\"}"
                    echo "$pd"
                    echo "$pd" >> "$paired_tmp"
                    [[ -n "$out_file" ]] && echo "$pd" >> "$out_file"
                    failures=$((failures + 1))
                    continue
                fi
                if pd=$(python3 "$helper" paired-diff-retry ${timeout_s:+--timeout-s "$timeout_s"} \
                    --name "$pname" \
                    --op-src "$wdir/${op_name}.bork.in" \
                    --ctl-src "$wdir/${ctl_name}.bork.in" \
                    "${build_args[@]}" \
                    --alloc "$alloc" \
                    --policy "$policy" \
                    --denom-mult "$dmult" \
                    --expect-stdout-expr "@L@" \
                    --initial-l "$l_default" \
                    --scale-factor 2 \
                    --max-l 400000 \
                    --max-attempts 4)
                then
                    echo "$pd"
                    echo "$pd" >> "$paired_tmp"
                    [[ -n "$out_file" ]] && echo "$pd" >> "$out_file"
                else
                    echo "$pd"
                    echo "$pd" >> "$paired_tmp"
                    [[ -n "$out_file" ]] && echo "$pd" >> "$out_file"
                    failures=$((failures + 1))
                fi
            done
        done
    done
    if ! python3 "$helper" validate-accept \
        --manifest "$manifest" \
        --jsonl "$results_tmp" \
        --expect-k "$expect_k" \
        --expect-work "$expect_work" \
        --bork-sha256 "$bork_hash_pre" \
        --lib-sha256 "$lib_hash_pre" \
        --layout "${layout:-default}" \
        --bork-sha256-post "$bork_hash_post" \
        --lib-sha256-post "$lib_hash_post" \
        --paired-diff-jsonl "$paired_tmp" \
        --require-paired-diff
    then
        failures=$((failures + 1))
    fi
fi

echo "# done cells=$cells failures=$failures hash_ok=1"
if (( cells == 0 )); then
    echo "ERROR: no benchmark cells matched" >&2
    exit 1
fi
(( failures == 0 ))
