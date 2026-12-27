#!/usr/bin/env bash
# lockstep.sh OUT [SEQUENCES [STEPS]] : lockstep.rs in the version of the compiler this clean worktree has. OUT must not exist. Then lockstep.py BASE NEW.
set -euo pipefail
out=$(realpath -m "$1"); [ ! -e "$out" ] || { echo "FAIL: $out is there already" >&2; exit 1; }
D=$(realpath "$(dirname "$0")"); cd "$(git rev-parse --show-toplevel)"
[ -z "$(git status --porcelain -- src)" ] || { echo "FAIL: src is changed" >&2; exit 1; }
trap 'git checkout -q -- src; rm -f src/mir/lease/lockstep.rs' EXIT
{ cat "$D/lockstep.rs"; if grep -q '^enum Pv' src/mir/lease.rs; then cat <<'R'
fn make(v: BTreeSet<Alt>) -> Pv { Pv::Ways(v) }
fn ways(v: &Pv) -> Option<&BTreeSet<Alt>> { v.ways() }
fn many(v: &Pv) -> bool { matches!(v, Pv::Many { .. }) }
R
else cat <<'R'
fn make(v: BTreeSet<Alt>) -> Pv { v }
fn ways(v: &Pv) -> Option<&BTreeSet<Alt>> { Some(v) }
fn many(_: &Pv) -> bool { false }
R
fi; } > src/mir/lease/lockstep.rs
# The fixtures are private before #570.
sed -i -E 's/^mod storage;$/#[cfg(test)]\nmod lockstep;\nmod storage;/; s/^    fn (alt|check_src_bodies)\(/    pub(super) fn \1(/' src/mir/lease.rs
SEQUENCES=${2:-6000} STEPS=${3:-60} OUT=$out scripts/guarded.sh cargo test --release --lib -- --exact mir::lease::lockstep::lockstep
[ "$(tail -n 1 "$out")" = "END $((${2:-6000} * ${3:-60}))" ] || { echo "FAIL: steps are missing" >&2; exit 1; }
