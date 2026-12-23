#!/usr/bin/env bash
# Targeted M9d measurements (#501). Usage, from the repo root: F=<dir with bork, lib-base.a (db89c2b), lib-cand.a, lib-nomemo.a,
# bork-m8, lib-m8.a> OUT=<out dir> docs/mir/data/501-m9d/campaign.sh ab|m8|phases|heads
# The compiler is the same on both sides (src/ is unchanged since db89c2b). lib-nomemo.a is the candidate with `Memo::certify`
# patched to never certify.
set -u
export LD_LIBRARY_PATH=${LD_LIBRARY_PATH:-$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu}
H=tools/bench_adaptive_helper.py; W=tools/bench_adaptive; mkdir -p "$OUT"
ab() { # id out base-bork base-lib template flag scale alloc policy [extra]
    local id=$1 out=$2 bb=$3 bl=$4 t=$5 flag=$6 scale=$7 a=$8 p=$9; shift 9
    taskset -c 2 python3 $H ab --template "$t" --bork "$F/bork" --baseline-bork "$F/$bb" --baseline-lib "$F/$bl" --candidate-lib "$F/lib-cand.a" \
        "$flag" "$scale" --alloc "$a" --policy "$p" --max-series 1 --timeout-s 30 --campaign-id "$id" "$@" | tee -a "$OUT/$out" | tail -n1 |
        python3 -c 'import json,sys; r=json.loads(sys.stdin.read()); s=(r.get("series") or [{}])[-1]; print(r["campaign_id"], r["alloc"], r["policy"], r["workload"], r["status"], s.get("median_ratio"), s.get("ratio_ci_lo"), s.get("ratio_ci_hi"))'
}
ph() { # out lib n rep k work alloc policy runs
    taskset -c 2 python3 $H phases --bork "$F/bork" --runtime-lib "$F/$2" --template $W/extra/repeat_decrement_phased.bork.in --alloc "$7" --policy "$8" \
        --n "$3" --rep "$4" --k "$5" --work "$6" --runs "$9" --timeout-s 60 --campaign-id "$2" | tee -a "$OUT/$1" | tail -n1 | python3 -c '
import json,sys
r=json.loads(sys.stdin.read()); w=r.get("work_phases") or {}; m=r.get("memo_phases"); s=lambda p,*f: sum(w[k][p][x] for k in w for x in f)
l=lambda f: sorted(x[f] for x in r["phase_ns"])[len(r["phase_ns"])//2]/1e6 if r.get("phase_ns") else None
print(r["campaign_id"], "N", r["n"], "K", r["k"], r["alloc"], r["policy"], r["status"][:150], "build_ms", l("build_ns"), "loop_ms", l("loop_ns"), "analyses", s("build","analyses"), s("stable_loop","analyses"), "work", s("build","members","edges"), "rss_kb", r.get("rss_peak_kb"))'
}
N=$W/adaptive_churn_noalloc.bork.in; P=$W/extra/op_ref_pop.bork.in; A=$W/arena_baseline.bork.in
C=$W/adaptive_churn.bork.in; R=$W/ref_baseline.bork.in; U=$W/op_ref_update.bork.in
case $1 in
ab)
    ab aa ab.jsonl bork lib-cand.a $U --l 400000 small off   # A/A: the noise of this host
    ab off1 ab.jsonl bork lib-base.a $N --rep 200000 small off
    ab off2 ab.jsonl bork lib-base.a $U --l 400000 small off
    for p in off rc rc-hybrid; do ab "pre-$p" ab.jsonl bork lib-base.a $P --l 100000 small $p --require-pre-gate; done
    ab pre-arena ab.jsonl bork lib-base.a $A --rep 300 small rc --require-pre-gate
    for p in rc rc-hybrid; do
        ab "upd-$p" ab.jsonl bork lib-base.a $U --l 400000 small $p
        ab "noalloc-$p" ab.jsonl bork lib-base.a $N --rep 200000 small $p
        ab "churn-$p" ab.jsonl bork lib-base.a $C --rep 10000 small $p
        ab "refbase-$p" ab.jsonl bork lib-base.a $R --rep 100 small $p
    done
    ab tracing ab.jsonl bork lib-base.a $C --rep 10000 small tracing
    ab paged-off ab.jsonl bork lib-base.a $N --rep 200000 paged off ;;
m8) for p in off rc rc-hybrid; do ab "m8-$p" m8.jsonl bork-m8 lib-m8.a $N --rep 200000 small $p; done ;;
phases)
    for l in lib-base.a lib-cand.a lib-nomemo.a; do for p in rc rc-hybrid; do for n in 1000 3000; do ph phases.jsonl $l $n 5000 1 0 small $p 3; done; done; done
    for p in rc rc-hybrid; do for n in 10000 30000 100000; do ph phases.jsonl lib-cand.a $n 5000 1 0 small $p 1; done; done
    ph phases.jsonl lib-cand.a 100000 5000 1 0 small tracing 1 ;;
heads) # the matrix cells of the build-heavy graphs at full scale (N = 100000), 20 s limit as in the M9c smoke
    for k in "" "--k 256 --work 64"; do
        tools/bench_adaptive.sh --mode smoke --runs 1 --timeout-s 20 --budget-s 900 --policies rc,rc-hybrid $k \
            --workloads '^(adaptive_chain|adaptive_fanout|adaptive_scc|adaptive_mixed_100|repeat_decrement_big_live_graph|small_dead_cycle_in_big_graph)$' \
            --bork "$F/bork" --runtime-lib "$F/lib-cand.a" --campaign-id "heads${k// /}" --out "$OUT/heads${k:+_256_64}.jsonl"
    done ;;
esac
echo "$1: ${SECONDS}s"
