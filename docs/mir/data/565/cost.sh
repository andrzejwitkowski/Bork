#!/usr/bin/env bash
# cost.sh BASE_WORKTREE NEW_WORKTREE OUT [ROUNDS]: the planner's time (cost.rs, release) on base and on new.
# Run as one job: `scripts/guarded.sh bench timeout 1500 docs/mir/data/565/cost.sh ../565-base . docs/mir/data/565/cost.txt`.
# Each round runs base, new and base again (the order turns from round to round), pinned to one core; a row is the
# fastest of its rounds. The two sets of base runs say the noise: a row where they differ by more than 2.5 % is BLOCKED.
set -euo pipefail
base=$(realpath "$1"); new=$(realpath "$2"); out=$(realpath -m "$3"); D=$(realpath "$(dirname "$0")")
work=$new/target/cost
mkdir -p "$work"
build() { # worktree name
    cp "$D/cost.rs" "$1/tests/closure_cost.rs"
    (cd "$1" && cargo test --release --test closure_cost --no-run 2>"$work/$2.build" )
    local bin
    bin=$(sed -n 's/.*Executable .*(\(.*closure_cost-[0-9a-f]*\))$/\1/p' "$work/$2.build" | tail -n 1)
    cp "$1/$bin" "$work/$2.bin"
    rm "$1/tests/closure_cost.rs"
}
build "$base" base
build "$new" new
rounds=${4:-7}
core=${COST_CORE:-2}
run() { (cd "$2" && taskset -c "$core" "$work/$1.bin" --ignored --nocapture) | grep -o 'COST .*'; }
: > "$work/a.txt"; : > "$work/b.txt"; : > "$work/a2.txt"
for r in $(seq "$rounds"); do
    if [ $((r % 2)) = 1 ]; then
        run base "$base" >> "$work/a.txt"; run new "$new" >> "$work/b.txt"; run base "$base" >> "$work/a2.txt"
    else
        run base "$base" >> "$work/a2.txt"; run new "$new" >> "$work/b.txt"; run base "$base" >> "$work/a.txt"
    fi
done
python3 - "$work/a.txt" "$work/b.txt" "$work/a2.txt" "$rounds" > "$out" <<'P'
import sys
def best(f):
    out = {}
    for l in open(f):
        _, k, n, x = l.split()
        out[k, n] = min(float(x), out.get((k, n), float("inf")))
    return out
a, b, a2 = (best(f) for f in sys.argv[1:4])
print(f"# input N: milliseconds of derive_memory_plan (corpus: the sum over all programs), the fastest of {sys.argv[4]} rounds")
print("input\tN\tbase\tnew\tbase again\tnew to base\tA/A\tat most 5 %")
for k, n in a:
    x, y, z = a[k, n], b[k, n], a2[k, n]
    base = min(x, z)
    change, noise = (y / base - 1) * 100, (max(x, z) / base - 1) * 100
    verdict = "BLOCKED" if noise > 2.5 else "held" if change <= 5 else "over"
    print(f"{k}\t{n}\t{x}\t{y}\t{z}\t{change:+.1f}%\t{noise:.1f}%\t{verdict}")
P
cat "$out"
