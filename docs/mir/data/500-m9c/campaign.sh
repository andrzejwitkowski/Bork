#!/usr/bin/env bash
# Bounded M9c campaign (#500). Written before the first measurement; order = priority.
# Usage, from the repo root: F=<dir with frozen artifacts> OUT=<out dir> docs/mir/data/500-m9c/campaign.sh phases|phases100k|mixed|ab|m8|smoke|calib|accept
# F holds the matched pairs bork-cand/lib-cand.a (this PR), bork-base/lib-base.a (49ee751), and lib-m8.a with bork-m8 (the
# compiler M9b used for its M8 control). Budgets are checked before a cell starts; a running cell may pass them.
set -u
export LD_LIBRARY_PATH=${LD_LIBRARY_PATH:-$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu}
H=tools/bench_adaptive_helper.py
W=tools/bench_adaptive
mkdir -p "$OUT"

# one A/B cell: id out-file base-bork base-lib template scale-flag scale alloc policy [extra]
ab() {
    local id=$1 out=$2 bbork=$3 blib=$4 tpl=$5 flag=$6 scale=$7 alloc=$8 policy=$9
    shift 9
    local who="\"campaign_id\":\"$id\",\"workload\":\"$(basename "$tpl")\",\"alloc\":\"$alloc\",\"policy\":\"$policy\""
    if (( SECONDS >= AB_BUDGET_S )); then
        echo "{$who,\"status\":\"NOT_RUN(campaign_budget)\"}" >> "$OUT/$out"
        return
    fi
    taskset -c 2 python3 $H ab --template "$tpl" --bork "$F/bork-cand" --baseline-bork "$F/$bbork" \
        --baseline-lib "$F/$blib" --candidate-lib "$F/lib-cand.a" "$flag" "$scale" --alloc "$alloc" --policy "$policy" \
        --max-series "${SERIES:-1}" --timeout-s 30 --campaign-id "$id" "$@" > "$OUT/.row"
    [[ -s "$OUT/.row" ]] || echo "{$who,\"status\":\"FAIL(no_row)\"}" > "$OUT/.row"
    cat "$OUT/.row" >> "$OUT/$out"
    tail -n1 "$OUT/$out" | python3 -c 'import json,sys; r=json.loads(sys.stdin.read()); s=(r.get("series") or [{}])[-1]; print(r["campaign_id"], r["alloc"], r["policy"], r["workload"], r["status"], s.get("median_ratio"), s.get("ratio_ci_lo"), s.get("ratio_ci_hi"))'
}

# one phases cell: out bork lib n rep k work alloc policy runs [extra]
ph() {
    local out=$1 bork=$2 lib=$3 n=$4 rep=$5 k=$6 work=$7 alloc=$8 policy=$9 runs=${10}
    shift 10
    taskset -c 2 python3 $H phases --bork "$F/$bork" --runtime-lib "$F/$lib" --template $W/extra/repeat_decrement_phased.bork.in \
        --alloc "$alloc" --policy "$policy" --n "$n" --rep "$rep" --k "$k" --work "$work" --runs "$runs" --timeout-s 60 \
        --campaign-id "${out%.jsonl}" "$@" >> "$OUT/$out"
    tail -n1 "$OUT/$out" | python3 -c '
import json,sys
r=json.loads(sys.stdin.read()); w=r.get("work_phases") or {}; m=r.get("memo_phases"); s=lambda p: sum(w[k][p]["analyses"] for k in w)
l=lambda f: sorted(x[f] for x in r["phase_ns"])[len(r["phase_ns"])//2]/1e6 if r.get("phase_ns") else None
print(r["n"], r["rep"], r["k"], r["work"], r["alloc"], r["policy"], r["status"], "build_ms", l("build_ns"), "loop_ms", l("loop_ns"), "analyses", s("build"), s("stable_loop"), "loop memo", m if not isinstance(m, dict) else m["stable_loop"])'
}

case $1 in
phases) # the stable loop: independent N and REP, then one larger graph
    for alloc in small paged; do for policy in rc rc-hybrid tracing; do for n in 1000 3000; do for rep in 1000 5000; do
        ph phases.jsonl bork-cand lib-cand.a $n $rep 1 0 $alloc $policy 3
    done; done; done; done
    for policy in rc rc-hybrid tracing; do ph phases.jsonl bork-cand lib-cand.a 10000 5000 1 0 small $policy 1; done
    ;;
phases_base) # the same loop before this PR, same session
    for policy in rc rc-hybrid; do ph phases_base.jsonl bork-base lib-base.a 3000 5000 1 0 small $policy 3; done
    ;;
phases100k)
    for policy in rc rc-hybrid tracing; do ph phases100k.jsonl bork-cand lib-cand.a 100000 5000 256 64 small $policy 1; done
    # diagnostic beside the timeout, not instead of it
    for policy in rc rc-hybrid tracing; do ph phases100k.jsonl bork-cand lib-cand.a 30000 5000 256 64 small $policy 1; done
    ;;
mixed) # compatibility only, never a performance row
    for policy in rc rc-hybrid; do
        ph mixed.jsonl bork-base lib-cand.a 1000 1000 1 0 small $policy 1 --mixed-pair
        ph mixed.jsonl bork-cand lib-base.a 1000 1000 1 0 small $policy 1 --mixed-pair
    done
    ;;
ab)
    AB_BUDGET_S=1140
    N=$W/adaptive_churn_noalloc.bork.in; P=$W/extra/op_ref_pop.bork.in; A=$W/arena_baseline.bork.in
    C=$W/adaptive_churn.bork.in; R=$W/ref_baseline.bork.in; U=$W/op_ref_update.bork.in
    SERIES=1 ab aa aa.jsonl bork-cand lib-cand.a $N --rep 200000 small rc-hybrid
    # Off and pre-gate: the 3% gate
    ab p1 ab.jsonl bork-base lib-base.a $N --rep 200000 small off
    ab p2 ab.jsonl bork-base lib-base.a $P --l 100000 small off --require-pre-gate
    ab p3 ab.jsonl bork-base lib-base.a $P --l 100000 small rc --require-pre-gate
    ab p4 ab.jsonl bork-base lib-base.a $P --l 100000 small rc-hybrid --require-pre-gate
    ab p5 ab.jsonl bork-base lib-base.a $A --rep 300 small rc --require-pre-gate
    ab p6 ab.jsonl bork-base lib-base.a $U --l 400000 small off
    # an open gate, R policies apart
    ab g1 ab.jsonl bork-base lib-base.a $N --rep 200000 small rc
    ab g2 ab.jsonl bork-base lib-base.a $N --rep 200000 small rc-hybrid
    ab g3 ab.jsonl bork-base lib-base.a $C --rep 10000 small rc
    ab g4 ab.jsonl bork-base lib-base.a $C --rep 10000 small rc-hybrid
    ab g5 ab.jsonl bork-base lib-base.a $U --l 400000 small rc
    ab g6 ab.jsonl bork-base lib-base.a $U --l 400000 small rc-hybrid
    ab g7 ab.jsonl bork-base lib-base.a $R --rep 100 small rc
    ab g8 ab.jsonl bork-base lib-base.a $R --rep 100 small rc-hybrid
    # every `ab` call builds both sides again and the compiler is not byte-reproducible: repeat the cell that moves with layout
    for i in 2 3; do for policy in rc rc-hybrid; do ab "layout$i" ab.jsonl bork-base lib-base.a $U --l 400000 small $policy; done; done
    # extras
    ab e1 ab.jsonl bork-base lib-base.a $N --rep 200000 paged off
    ab e2 ab.jsonl bork-base lib-base.a $N --rep 200000 paged rc
    ab e3 ab.jsonl bork-base lib-base.a $N --rep 200000 paged rc-hybrid
    ab e4 ab.jsonl bork-base lib-base.a $C --rep 10000 small tracing
    ;;
m8) # cumulative M9; each side has its own compiler
    AB_BUDGET_S=300
    N=$W/adaptive_churn_noalloc.bork.in
    for policy in off rc-hybrid rc; do ab "m8-$policy" m8.jsonl bork-m8 lib-m8.a $N --rep 200000 small $policy; done
    ;;
smoke)
    tools/bench_adaptive.sh --mode smoke --runs 1 --timeout-s 20 --budget-s "${SMOKE_BUDGET_S:-900}" \
        --bork "$F/bork-cand" --runtime-lib "$F/lib-cand.a" --campaign-id smoke --out "$OUT/smoke.jsonl" ${RESUME:+--resume} > "$OUT/smoke.log" 2>&1
    tail -n3 "$OUT/smoke.log"
    ;;
calib)
    for kw in "1 0" "256 64" "4096 16384"; do
        read -r k w <<< "$kw"
        tools/bench_adaptive.sh --mode calib --runs 3 --timeout-s 15 --budget-s 300 --allocs small,paged --policies rc,rc-hybrid,tracing \
            --workloads '^(adaptive_churn|adaptive_churn_noalloc|last_root_then_idle_loop|survivors_1000|repeat_decrement_big_live_graph)$' \
            --k "$k" --work "$w" --bork "$F/bork-cand" --runtime-lib "$F/lib-cand.a" --campaign-id "calib-$k-$w" \
            --out "$OUT/calib_${k}_$w.jsonl" > "$OUT/calib_${k}_$w.log" 2>&1
        tail -n1 "$OUT/calib_${k}_$w.log"
    done
    ;;
accept)
    tools/bench_adaptive.sh --mode accept --runs 5 --expect-k 1 --expect-work 0 --budget-s 1800 --timeout-s 30 \
        --bork "$F/bork-cand" --runtime-lib "$F/lib-cand.a" --campaign-id accept --out "$OUT/accept.jsonl" > "$OUT/accept.log" 2>&1
    echo "exit=$?" | tee -a "$OUT/accept.log"
    tail -n3 "$OUT/accept.log"
    ;;
esac
echo "$1 block: ${SECONDS}s"
