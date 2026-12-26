#!/usr/bin/env bash
# run.sh base|common|r3|k OUT : everything #569 asks one version of the compiler, but for the times (cost.sh).
# Run it in the root of a clean worktree of the commit in MANIFEST.txt; for r3 and k it applies common.patch and the patch of the variant there, and also
# replays the frozen results in 22 orders and plants the mistakes. `run.sh common OUT` is common.patch alone: it has to answer as base does, and is where the
# replay of the unmodified solver comes from.
# DATA: where this directory is, if the worktree does not have it. The heavy part is one job of scripts/guarded.sh; exit 75 is BLOCKED.
set -euo pipefail
variant=$1 out=$(realpath -m "$2"); D=$(realpath "${DATA:-$(dirname "$0")}"); R=$(git rev-parse --show-toplevel); cd "$R"
base=$(awk '$1 == "base" { print $2 }' "$D/MANIFEST.txt")
if [ "${KEEP:-0}" = 0 ]; then
    git diff --quiet "$base" -- src crates tests || { echo "src, crates or tests differ from $base" >&2; exit 1; }
    case $variant in base) ;; common) git apply --index "$D/common.patch" ;; *) git apply --index "$D/common.patch" "$D/$variant.patch" ;; esac
fi
mkdir -p "$out"; T=docs/mir/data/530
cp $T/flip.rs $T/flip_run.rs "$D/e0.rs" tests/; { cat tests/executable_gate.rs; echo; cat $T/search.rs; } > tests/search_gate.rs
[ "$variant" = base ] || cat "$D/e0.rs" "$D/replay.rs" > tests/replay.rs
python3 $T/search.py make "$out/cases.json"
cat > target/e0-job.sh <<'J'
set -u; out=$1 D=$2; R=$PWD; replay=$([ -f tests/replay.rs ] && echo "--test replay")
cargo build --release --features codegen --bin bork --test flip --test flip_run --test search_gate --test e0 $replay > $out/build.log 2>&1 || { tail -n 30 $out/build.log; exit 1; }
t() { ls -t target/release/deps/$1-* | grep -v '\.d$' | head -n 1; }
export BORK_RUNTIME_DEBUG_LIB=$(ls -t target/release/build/bork-*/out/libbork_runtime_debug.a | head -n 1)
SEARCH=$out/cases.json $(t search_gate) the_cases_of_the_search --nocapture > $out/search.raw 2> $out/search.err &
CORPUS=$R OUT=$out/flip.tsv $(t flip) > $out/flip.log 2>&1 &
CORPUS=$R OUT=$out/flip_run.tsv $(t flip_run) > $out/flip_run.log 2>&1 &
python3 $D/corpus.py target/release/bork $out/corpus.tsv > $out/corpus.log 2>&1 &
for x in p m b; do E0=$D CASES=$D/cases-$x.tsv OUT=$out/$x.tsv $(t e0) e0 --exact > $out/e0-$x.log 2>&1 & done
[ -z "$replay" ] || for x in frozen mistakes; do E0=$D SEARCH=$out/cases.json CORPUS=$R OUT=$out/$x.tsv $(t replay) $x > $out/$x.log 2>&1 & done
wait; sed -i -E 's/0x[0-9a-f]+/0x../g; s/ \([0-9]+\) panicked/ panicked/g; s#[^ ]*/target/tmp/[^ ]*/#..#g' $out/flip_run.tsv; grep '^SEARCH' $out/search.raw | sort > $out/search.tsv
J
scripts/guarded.sh bash target/e0-job.sh "$out" "$D"
grep -h 'test result' "$out"/{flip,flip_run,e0-p,e0-m,e0-b}.log; cat "$out/corpus.log"
