#!/usr/bin/env bash
# run.sh OUT : everything #570 asks one version of the compiler, but for the times. In a clean worktree of that version; OUT must not exist. About two minutes, as one job
# of scripts/guarded.sh. 0: the run is complete. 1: FAIL, a job crashed, ran out of time or left something out. 75: BLOCKED. What the answers are is for compare.sh.
# D569: docs/mir/data/569 with the results of #580, if there are none beside this directory.
set -uo pipefail
D=$(realpath "$(dirname "$0")"); . "$D/worktree.sh"; own_worktree
out=$(realpath -m "$1"); mkdir "$out" || { echo "FAIL: $out is there already, so its files may be of another run" >&2; exit 1; }
export D569=${D569:-$D/../569}; D569=$(realpath "$D569")
cd "$(git rev-parse --show-toplevel)" || exit 1
[ -z "$(git status --porcelain -- src crates tests)" ] || { echo "FAIL: src, crates or tests are changed" >&2; exit 1; }
[ -f "$D569/replay.rs" ] || { echo "BLOCKED: $D569 has no results of #580" >&2; exit 75; }
on_exit 'git checkout -q -- src tests; rm -f src/mir/lease/replay.rs tests/{flip,flip_run,e0,search_gate,replay}.rs'
git apply "$D/replay.patch" || exit 1
T=docs/mir/data/530
cp $T/flip.rs $T/flip_run.rs "$D569/e0.rs" tests/ && cat tests/executable_gate.rs $T/search.rs > tests/search_gate.rs && cat "$D569/e0.rs" "$D/replay.rs" > tests/replay.rs && python3 $T/search.py make "$out/cases.json" && python3 "$D/many.py" shapes "$out/many.json" || exit 1
scripts/guarded.sh bash "$D/ask.sh" "$out" "$D" "$D569"; code=$?
case $code in 0) echo "COMPLETE" ;; 75|137) echo "BLOCKED: exit $code" >&2; exit 75 ;; *) echo "FAIL: exit $code" >&2; exit 1 ;; esac
