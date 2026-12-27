#!/usr/bin/env bash
# lockstep.sh OUT [SEQUENCES [STEPS]] : lockstep.rs in the version of the compiler this clean worktree has. OUT must not exist: random.txt and a file for each scenario go there.
# 75: BLOCKED. Then lockstep.py BASE/random.txt NEW/random.txt, and test_lockstep.py BASE NEW for the scenarios.
set -euo pipefail
D=$(realpath "$(dirname "$0")"); . "$D/worktree.sh"; own_worktree
out=$(realpath -m "$1"); mkdir "$out" || { echo "FAIL: $out is there already" >&2; exit 1; }
cd "$(git rev-parse --show-toplevel)"
[ -z "$(git status --porcelain -- src)" ] || { echo "FAIL: src is changed" >&2; exit 1; }
on_exit 'git checkout -q -- src; rm -f src/mir/lease/lockstep.rs'
python3 -I - "$D/lockstep.rs" <<'P'
import sys
p = 'src/mir/lease.rs'; s = open(p).read(); at = s.index('\nmod tests {'); new = '\nenum Pv {' in s
def once(a, b, end=None):
    global s
    if s[:end].count(a) != 1: sys.exit(f'FAIL: {s[:end].count(a)} places for {a!r}')
    s = s.replace(a, b, 1)
if new:
    shim = 'const SIDE: &str = "after";\nfn make(v: BTreeSet<Alt>) -> Pv { Pv::Ways(v) }\nfn many(v: &Pv) -> bool { matches!(v, Pv::Many { .. }) }\nfn deep_in(l: Local) -> Input { Input::Unknown(l) }\n'
    # The one way out of `Many` that T17 is about can be closed. As it is, the code does what it did: the two conditions only changed places.
    once('''                if valid_owner.is_none() || old {
                    if let Some(many @ Pv::Many { .. }) = prev.pv.get(&holder).or_else(|| st.pv.get(&holder)) {
''', '''                if let Some(many @ Pv::Many { .. }) = prev.pv.get(&holder).or_else(|| st.pv.get(&holder)) {
                    if valid_owner.is_none() || old || lockstep::shut() {
''', at)
    once('let many = ways.len() > MAX_ALTS;', 'let many = lockstep::over(ways.len());', at)
else:
    shim = 'const SIDE: &str = "before";\nfn make(v: BTreeSet<Alt>) -> Pv { v }\nfn many(_: &Pv) -> bool { false }\nfn deep_in(_: Local) -> Input { Input::Unknown }\n'
    once('if v.len() > MAX_ALTS {', 'if lockstep::over(v.len()) {', at)
    # The fixtures are private before #570.
    for f in ('alt(', 'check_src_bodies('): once(f'\n    fn {f}', f'\n    pub(super) fn {f}')
once('\nmod storage;\n', '\n#[cfg(test)]\nmod lockstep;\nmod storage;\n'); s = s.replace('lockstep::over(', 'over_the_limit(').replace('lockstep::shut()', 'field_is_shut()')
s = s.replace('\nmod storage;\n', '''
mod storage;
#[cfg(test)]
use lockstep::{over as over_the_limit, shut as field_is_shut};
''', 1)
open(p, 'w').write(s); open('src/mir/lease/lockstep.rs', 'w').write(open(sys.argv[1]).read() + '\n' + shim)
P
SEQUENCES=${2:-20000} STEPS=${3:-60} OUT=$out scripts/guarded.sh cargo test --release --lib -- mir::lease::lockstep::
