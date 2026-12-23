#!/usr/bin/env bash
# Targeted measurements of #512, one process at a time. From the repo root:
# F=<dir with bork, lib-<sha>.a> CAND=<sha> OUT=<dir> docs/mir/data/512/campaign.sh ab|cumulative|scale
set -u
export LD_LIBRARY_PATH=${LD_LIBRARY_PATH:-$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu}
H=tools/bench_adaptive_helper.py; W=tools/bench_adaptive; mkdir -p "$OUT"
# Before every cell: a campaign outlives the memory it saw when it started. The whole campaign stops, so no later cell runs.
guard() { # cell
    local avail; avail=$(awk '/MemAvailable/{print int($2/1048576)}' /proc/meminfo)
    [ "${avail:-0}" -ge 6 ] || { echo "BLOCKED: ${avail:-unknown} GiB available, 6 needed; stopped before $1"; exit 2; }
}
guard "the first cell"
R="systemd-run --user --scope -q -p MemoryMax=4G -p MemorySwapMax=0 taskset -c 2"
ab() { # id base template flag scale policy [extra]
    local id=$1 b=$2 t=$3 flag=$4 scale=$5 p=$6; shift 6
    guard "$id $t $p"
    $R python3 $H ab --template "$W/$t.bork.in" --bork "$F/bork" --baseline-lib "$F/lib-$b.a" --candidate-lib "$F/lib-$CAND.a" "$flag" "$scale" \
        --alloc small --policy "$p" --max-series 1 --timeout-s 30 --campaign-id "$id" "$@" | tee -a "$OUT/ab.jsonl" | tail -n1 |
        python3 -c 'import json,sys; r=json.loads(sys.stdin.read()); s=(r.get("series") or [{}])[-1]; f=lambda x: f"{x:.4f}" if x else "-"; print(r["campaign_id"], r["policy"], r["workload"], r["status"][:60], f(s.get("median_ratio")), f(s.get("ratio_ci_lo")), f(s.get("ratio_ci_hi")))'
}
ph() { # out lib template n rep k work policy runs timeout
    guard "$2 $3 N=$4 $8 $6/$7"
    $R python3 $H phases --changing-loop --bork "$F/bork" --runtime-lib "$F/lib-$2.a" --template "$W/extra/$3.bork.in" --alloc small --policy "$8" --n "$4" --rep "$5" \
        --k "$6" --work "$7" --runs "$9" --timeout-s "${10}" --campaign-id "$2" | tee -a "$OUT/$1" | tail -n1 | python3 -c '
import json,sys
r=json.loads(sys.stdin.read()); w=r.get("work_phases") or {}; m=r.get("memo_phases") or {}
ms=lambda f: round(sorted(x[f] for x in r["phase_ns"])[len(r["phase_ns"])//2]/1e6,1) if r.get("phase_ns") else None
c=lambda p: (sum(w[k][p]["analyses"] for k in w), sum(w[k][p][f] for k in w for f in ("members","edges"))) if w else None
print(r["campaign_id"], r["workload"], "N", r["n"], r["policy"], r["k"], r["work"], r["status"][:80], "ms", [ms(f) for f in ("build_ns","loop_ns","teardown_ns","total_ns")], "analyses/work", [c(p) for p in ("build","stable_loop","teardown")], "hint", {p: m[p].get("prune_hint_units") for p in m} if isinstance(m,dict) else None, "rss_kb", r.get("rss_peak_kb"))'
}
cells() { # base suffix
    for p in off rc rc-hybrid; do ab "upd-$2" $1 op_ref_update --l 400000 $p; ab "pop-$2" $1 extra/op_ref_pop --l 100000 $p --require-pre-gate; done
    ab "noalloc-$2" $1 adaptive_churn_noalloc --rep 200000 off
    ab "arena-$2" $1 arena_baseline --rep 300 rc --require-pre-gate
    for p in rc rc-hybrid; do ab "noalloc-$2" $1 adaptive_churn_noalloc --rep 200000 $p; ab "churn-$2" $1 adaptive_churn --rep 10000 $p; done
}
case $1 in
aa) for t in "op_ref_update --l 400000" "adaptive_churn --rep 10000"; do ab aa $CAND $t rc; done ;;
ab) cells 8cb71ea vs511 ;;
ab2) for p in rc rc-hybrid; do # graphs of N = 10,000
        ab fanout-vs511 8cb71ea "${FANOUT:-adaptive_fanout}" --n 10000 $p; ab phased-vs511 8cb71ea extra/repeat_decrement_phased --n 10000 $p --rep 5000
    done ;;
cumulative) cells "$2" "vs$2" ;;
scale) for n in $3; do for p in rc rc-hybrid; do for kw in "1 0" "256 64"; do for t in dynamic_vec_phased dynamic_vec_push_first_phased; do
        ph scale.jsonl "$2" $t $n 100 $kw $p "${RUNS:-3}" "${LIMIT:-20}"; done; done; done; done ;;
esac
echo "$*: ${SECONDS}s"
