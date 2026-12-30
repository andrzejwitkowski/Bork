#!/usr/bin/env bash
# measure.sh build NAME OUT : in the root of a clean worktree, builds the cost test and `bork` in release into OUT/cost-NAME and OUT/bork-NAME.
#     Use NAME=base in the worktree of the base and NAME=new in that of the change, each with a CARGO_TARGET_DIR of its own: with a shared one
#     cargo takes the artifact of the other tree for fresh. The target directory of a build has to stay, `bork` links its runtime from there.
# measure.sh run OUT        : base, new and a second copy of base in turns, ROUNDS (5) times, for the stages and for whole `bork build`s.
#     Run it alone, under `scripts/guarded.sh bench`. INPUTS narrows the inputs. Then: report.py OUT.
set -euo pipefail
export LC_ALL=C
D=$(cd "$(dirname "$0")" && pwd)
case ${1:-} in
build)
    name=$2; out=$(mkdir -p "$3" && cd "$3" && pwd); root=$(git rev-parse --show-toplevel); cd "$root"
    [ -z "$(git status --porcelain -- src crates tests)" ] || { echo "FAIL: src, crates or tests are changed" >&2; exit 1; }
    trap 'rm -f tests/cost.rs' EXIT
    cp "$D/cost.rs" tests/cost.rs
    exe=$(scripts/guarded.sh cargo test --release --no-default-features --no-run --test cost --message-format=json |
        python3 -I -c "import json,sys; print([m['executable'] for m in map(json.loads, sys.stdin) if m['reason']=='compiler-artifact' and m['target']['name']=='cost'][-1])")
    cp "$exe" "$out/cost-$name"
    rm tests/cost.rs
    scripts/guarded.sh cargo build --release --features codegen --bin bork
    cp "${CARGO_TARGET_DIR:-target}/release/bork" "$out/bork-$name" ;;
run)
    out=$(cd "$2" && pwd); cd "$(git -C "$D" rev-parse --show-toplevel)"
    inputs=${INPUTS:-corpus0 chain4000 self1000}; rounds=$(seq 1 "${ROUNDS:-5}")
    mkdir -p "$out/work"; : > "$out/stage.tsv"; : > "$out/build.tsv"
    cp "$out/cost-base" "$out/cost-again"; cp "$out/bork-base" "$out/bork-again"
    python3 -I "$D/inputs.py" "$out/work"
    for round in $rounds; do
        for input in $inputs; do
            for v in base new again; do
                # The planner takes tens of seconds on the large graphs: one repetition per process there.
                plan=9; [ "$input" = corpus0 ] || plan=1
                E0=$D/../569 INPUT=$input RUNS_PLAN=$plan /usr/bin/time -f '%M' -o "$out/work/rss" timeout 900 "$out/cost-$v" --nocapture 2>/dev/null |
                    grep '^COST' | sed "s/^COST/$v\t$round/" >> "$out/stage.tsv"
                printf '%s\t%s\t%s\trss\t%s\n' "$v" "$round" "$input" "$(cat "$out/work/rss")" >> "$out/stage.tsv"
            done
        done
    done
    for round in $rounds; do
        for input in $inputs; do
            for v in base new again; do
                if [ "$input" = corpus0 ]; then files=$(cat "$out/work/corpus0.txt"); else files=$out/work/$input.bork; fi
                : > "$out/work/t"
                for f in $files; do
                    /usr/bin/time -f '%e %U %S %M' -a -o "$out/work/t" timeout 900 "$out/bork-$v" build "$f" -o "$out/work/a.out" > /dev/null 2> "$out/work/err" ||
                        { echo "FAIL: $v does not build $f" >&2; cat "$out/work/err" >&2; exit 1; }
                done
                awk -v v="$v" -v r="$round" -v i="$input" '{w+=$1; c+=$2+$3; if ($4>m) m=$4} END {printf "%s\t%s\t%s\t%.2f\t%.2f\t%d\n", v, r, i, w, c, m}' "$out/work/t" >> "$out/build.tsv"
            done
        done
    done ;;
*) sed -n 2,7p "$0" >&2; exit 2 ;;
esac
