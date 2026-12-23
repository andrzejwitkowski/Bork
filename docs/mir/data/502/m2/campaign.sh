#!/usr/bin/env bash
# Targeted A/B of #502 M2, one process at a time, from the repo root.
# F=<dir with bork, lib-<label>.a> OUT=<dir> campaign.sh <id> <base label> <candidate label> <cell> ... ; cells below. SERIES repeats a cell.
set -u
export LD_LIBRARY_PATH=${LD_LIBRARY_PATH:-$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu}
H=tools/bench_adaptive_helper.py; W=tools/bench_adaptive; mkdir -p "$OUT/t"; id=$1 b=$2 c=$3; shift 3
R="systemd-run --user --scope -q -p MemoryMax=4G -p MemorySwapMax=0 taskset -c ${CORE:-2}"
ab() { # template flag scale policy [extra]
    local t=$1 flag=$2 scale=$3 p=$4; shift 4
    local avail; avail=$(awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo) # small programs: 2 GiB is enough, a large N needs 6
    [ "$avail" -ge 2048 ] || { echo "BLOCKED before $t: $avail MiB"; exit 2; }
    $R python3 $H ab --template "$t" --bork "$F/bork" --baseline-lib "$F/lib-$b.a" --candidate-lib "$F/lib-$c.a" "$flag" "$scale" \
        --alloc small --policy "$p" --max-series 1 --timeout-s 30 --campaign-id "$id" "$@" | tee -a "$OUT/ab.jsonl" | tail -n1 |
        python3 -c 'import json,sys; r=json.loads(sys.stdin.read()); s=(r.get("series") or [{}])[-1]; f=lambda x: f"{x:.4f}" if x else "-"; print(r["campaign_id"], r["policy"], r["workload"], r["status"][:60], f(s.get("median_ratio")), f(s.get("ratio_ci_lo")), f(s.get("ratio_ci_hi")), flush=True)'
}
http() { # name policy: N=3000, 300 requests; a write in every request where the program writes
    sed "s/@EVERY@/1/g; s/@CACHES@/3/g" "$W/extra/http_$1.bork.in" > "$OUT/t/http_$1.bork.in"; ab "$OUT/t/http_$1.bork.in" --n 3000 "$2" --rep 300
}
for cell in "$@"; do for _ in $(seq "${SERIES:-1}"); do case $cell in
upd-*) ab $W/op_ref_update.bork.in --l 400000 "${cell#*-}" ;;
pop-*) ab $W/extra/op_ref_pop.bork.in --l 100000 "${cell#*-}" --require-pre-gate ;;
arena-*) ab $W/arena_baseline.bork.in --rep 300 "${cell#*-}" --require-pre-gate ;;
noalloc-tracing) ab $W/adaptive_churn_noalloc.bork.in --rep 5000 tracing ;; # 200000 takes the base over 30 s
noalloc-*) ab $W/adaptive_churn_noalloc.bork.in --rep 200000 "${cell#*-}" ;;
churn-*) ab $W/adaptive_churn.bork.in --rep 10000 "${cell#*-}" ;;
fanout-*) ab $W/adaptive_fanout.bork.in --n 10000 "${cell#*-}" ;;
vec-*) ab $W/extra/dynamic_vec_phased.bork.in --n 3000 "${cell#*-}" --rep 100 ;;
http_*) http "$(echo "${cell%%-*}" | cut -c6-)" "${cell#*-}" ;;
esac; done; done
echo "${SECONDS}s"
