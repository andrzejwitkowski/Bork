#!/usr/bin/env bash
# planted.sh BASE.txt OUT.txt [SEQUENCES] : lockstep.sh against compilers with one mistake of mutate.py planted, in the root of a clean detached worktree of the new version (it makes commits and
# takes them back). BASE.txt: random.txt of the base for as many sequences. A line for each: whether lockstep.py stopped, the mistake, what it said. Exit 1 if one that proves too much gets through.
set -euo pipefail
base=$(realpath "$1") out=$(realpath -m "$2") n=${3:-20000}; D=$(realpath "$(dirname "$0")"); cd "$(git rev-parse --show-toplevel)"
[ -z "$(git status --porcelain)" ] && [ -z "$(git branch --show-current)" ] || { echo "FAIL: not a clean detached worktree" >&2; exit 1; }
head=$(git rev-parse HEAD); trap 'git reset -q --hard "$head"' EXIT; : > "$out"; bad=0; k=0
while true; do
    name=$(python3 -I - "$D/mutate.py" $k <<'P'
import sys
ns = {}; exec(open(sys.argv[1]).read().split('root = pathlib')[0], ns)
want = ['sp_check: Many is silent', 'pv_consistent: Many agrees with every owner', 'operand: a Many object does not count', 'bind: an earlier instance is forgotten', 'copy: static storage', 'join: Many gets ways back',
        'field: a marked one is a proof', 'field: an earlier instance is the current one', 'field: the pins of a Many holder are inherited',
        # The way that comes out of `Many` here proves nothing, so the base proves as much. Only the unit tests see it.
        'override: a known owner is a way out']
if int(sys.argv[2]) >= len(want): sys.exit(0)
(m,) = [m for m in ns['M'] if m[0] == want[int(sys.argv[2])]]; p = 'src/mir/lease.rs'; s = open(p).read(); at = s.index('\nmod tests {'); assert s[:at].count(m[2]) == 1
open(p, 'w').write(s[:at].replace(m[2], m[3]) + s[at:]); print(m[0])
P
    ); [ -n "$name" ] || break; k=$((k + 1))
    git -c user.name=planted -c user.email=planted@localhost commit -qam "planted: $name"; rm -rf target/planted
    "$D/lockstep.sh" target/planted "$n" 60 > target/planted.log 2>&1 || { tail -n 5 target/planted.log >&2; exit 1; }
    code=0; said=$(python3 -I "$D/lockstep.py" "$base" target/planted/random.txt) || code=$?
    case $code,$name in 0,override*) how='not seen' ;; 0,*) how=MISSED bad=1 ;; *) how=stopped ;; esac
    printf '%s\t%s\t%s\n' "$how" "$name" "$(sed -n 2p <<< "$said")" | tee -a "$out"; git reset -q --hard "$head"
done
exit $bad
