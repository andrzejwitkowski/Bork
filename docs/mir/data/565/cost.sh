#!/usr/bin/env bash
# cost.sh BASE_WORKTREE NEW_WORKTREE OUT: the planner's time (cost.rs, release) on base, new and base again.
# Run as one job: `scripts/guarded.sh bench docs/mir/data/565/cost.sh ../565-base . docs/mir/data/565/cost.txt`.
# The two runs of the base say the noise; more than 2.5 % between them on a row means that row is not measured.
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
run() { (cd "$2" && "$work/$1.bin" --ignored --nocapture) | grep '^COST'; }
run base "$base" > "$work/a.txt"
run new "$new" > "$work/b.txt"
run base "$base" > "$work/a2.txt"
python3 - "$work/a.txt" "$work/b.txt" "$work/a2.txt" > "$out" <<'P'
import sys
rows = lambda f: [l.split()[1:] for l in open(f)]
a, b, a2 = (rows(f) for f in sys.argv[1:])
print("# input N: milliseconds of derive_memory_plan (corpus: the sum over all programs)")
print("input\tN\tbase\tnew\tbase again\tnew to base\tA/A")
for (k, n, x), (_, _, y), (_, _, z) in zip(a, b, a2):
    x, y, z = float(x), float(y), float(z)
    base = min(x, z)
    print(f"{k}\t{n}\t{x}\t{y}\t{z}\t{(y / base - 1) * 100:+.1f}%\t{(max(x, z) / base - 1) * 100:.1f}%")
P
cat "$out"
