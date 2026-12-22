#!/usr/bin/env bash
# Bounded M9b campaign (#499 PR 2). Written before the first measurement; order = priority.
# Usage, from the repo root: F=<dir with frozen artifacts> OUT=<out dir> docs/mir/data/499-m9b/campaign.sh ab|phases|smoke|m8
set -u
export LD_LIBRARY_PATH=${LD_LIBRARY_PATH:-$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu}
H=tools/bench_adaptive_helper.py
W=tools/bench_adaptive
mkdir -p "$OUT"

# one A/B cell: id out-file base-bork base-lib cand-lib template scale-flag scale alloc policy [extra]
ab() {
    local id=$1 out=$2 bbork=$3 blib=$4 clib=$5 tpl=$6 flag=$7 scale=$8 alloc=$9 policy=${10}
    shift 10
    if (( SECONDS >= AB_BUDGET_S )); then
        echo "{\"campaign_id\":\"$id\",\"workload\":\"$(basename "$tpl")\",\"alloc\":\"$alloc\",\"policy\":\"$policy\",\"status\":\"NOT_RUN(campaign_budget)\"}" >> "$OUT/$out"
        return
    fi
    taskset -c 2 python3 $H ab --template "$tpl" --bork "$F/bork-cand" --baseline-bork "$F/$bbork" \
        --baseline-lib "$F/$blib" --candidate-lib "$F/$clib" "$flag" "$scale" --alloc "$alloc" --policy "$policy" \
        --max-series 1 --timeout-s 30 --campaign-id "$id" "$@" > "$OUT/.row"
    # A helper that died printed no row: record the cell, or the previous one would be shown as its result.
    [[ -s "$OUT/.row" ]] || echo "{\"campaign_id\":\"$id\",\"workload\":\"$(basename "$tpl")\",\"alloc\":\"$alloc\",\"policy\":\"$policy\",\"status\":\"FAIL(no_row)\"}" > "$OUT/.row"
    cat "$OUT/.row" >> "$OUT/$out"
    tail -n1 "$OUT/$out" | python3 -c 'import json,sys; r=json.loads(sys.stdin.read()); s=(r.get("series") or [{}])[-1]; print(r["campaign_id"], r["alloc"], r["policy"], r["workload"], r["status"], s.get("median_ratio"), s.get("ratio_ci_lo"), s.get("ratio_ci_hi"))'
}

case $1 in
ab)
    # Checked before a cell starts, not during it: a running cell (42 runs plus captures, 30 s each at most) can pass
    # the limit. 1140 leaves a normal cell inside 20 min; it is not a wall-clock guarantee.
    AB_BUDGET_S=1140
    N=$W/adaptive_churn_noalloc.bork.in; P=$W/extra/op_ref_pop.bork.in; A=$W/arena_baseline.bork.in
    C=$W/adaptive_churn.bork.in; R=$W/ref_baseline.bork.in; S=$W/adaptive_scc.bork.in
    ab aa        aa.jsonl bork-cand lib-cand.a lib-cand.a $N --rep 200000 small rc-hybrid
    # M9B_BEFORE (compiler + runtime) vs CANDIDATE
    ab p1 ab.jsonl bork-base lib-base.a lib-cand.a $N --rep 200000 small off      
    ab p2 ab.jsonl bork-base lib-base.a lib-cand.a $N --rep 200000 small rc-hybrid
    ab p3 ab.jsonl bork-base lib-base.a lib-cand.a $P --l 100000   small off       --require-pre-gate
    ab p4 ab.jsonl bork-base lib-base.a lib-cand.a $P --l 100000   small rc        --require-pre-gate
    ab p5 ab.jsonl bork-base lib-base.a lib-cand.a $A --rep 300    small rc        --require-pre-gate
    ab p6 ab.jsonl bork-base lib-base.a lib-cand.a $C --rep 10000  small rc-hybrid
    # M9B_CORE (same compiler, PR 1 runtime) vs CANDIDATE: cost of this PR alone
    ab c2 core.jsonl bork-cand lib-core.a lib-cand.a $N --rep 200000 small rc-hybrid
    ab c4 core.jsonl bork-cand lib-core.a lib-cand.a $P --l 100000   small rc  --require-pre-gate
    ab c1 core.jsonl bork-cand lib-core.a lib-cand.a $N --rep 200000 small off
    # extras
    ab e1 ab.jsonl bork-base lib-base.a lib-cand.a $N --rep 200000 paged off
    ab e2 ab.jsonl bork-base lib-base.a lib-cand.a $N --rep 200000 paged rc-hybrid
    ab e3 ab.jsonl bork-base lib-base.a lib-cand.a $N --rep 200000 small tracing
    ab e4 ab.jsonl bork-base lib-base.a lib-cand.a $R --rep 100    small rc
    ab e5 ab.jsonl bork-base lib-base.a lib-cand.a $P --l 100000   paged off --require-pre-gate
    ab e6 ab.jsonl bork-base lib-base.a lib-cand.a $S --rep 100    small rc-hybrid
    echo "ab block: ${SECONDS}s"
    ;;
m8) # P4: cumulative M9. Each side has its own compiler: M8 runtime with the pre-M9b one, candidate with the candidate one
    AB_BUDGET_S=300
    N=$W/adaptive_churn_noalloc.bork.in
    ab m1 m8.jsonl bork-base lib-m8.a lib-cand.a $N --rep 200000 small off
    ab m2 m8.jsonl bork-base lib-m8.a lib-cand.a $N --rep 200000 small rc-hybrid
    echo "m8 block: ${SECONDS}s"
    ;;
phases) # P1: the mandatory stable loop, then the scaling control
    for cfg in "3000 5000" "1000 1000"; do
        read -r n rep <<< "$cfg"
        for alloc in small paged; do
            for policy in rc rc-hybrid tracing; do
                taskset -c 2 python3 $H phases --bork "$F/bork-cand" --runtime-lib "$F/lib-cand.a" \
                    --template $W/extra/repeat_decrement_phased.bork.in --alloc $alloc --policy $policy \
                    --n "$n" --rep "$rep" --k 1 --work 0 --runs 3 --timeout-s 60 --campaign-id p1 >> "$OUT/phases.jsonl"
                tail -n1 "$OUT/phases.jsonl" | python3 -c 'import json,sys; r=json.loads(sys.stdin.read()); print(r["n"], r["rep"], r["alloc"], r["policy"], r["status"], r.get("epoch_phases",{}).get("stable_loop"))'
            done
        done
    done
    echo "phases block: ${SECONDS}s"
    ;;
smoke) # P3: the whole matrix inside what is left of the 30 minutes
    tools/bench_adaptive.sh --mode smoke --runs 1 --timeout-s 20 --budget-s "${SMOKE_BUDGET_S:-900}" \
        --bork "$F/bork-cand" --runtime-lib "$F/lib-cand.a" --campaign-id smoke --out "$OUT/smoke.jsonl" ${SMOKE_RESUME:+--resume} \
        >> "$OUT/smoke.log" 2>&1
    tail -n3 "$OUT/smoke.log"
    echo "smoke block: ${SECONDS}s"
    ;;
esac
