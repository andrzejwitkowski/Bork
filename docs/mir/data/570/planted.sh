#!/usr/bin/env bash
# planted.sh BASE.txt OUT.txt [SEQUENCES] : lockstep.sh against compilers with one mistake of mutate.py planted, in a clean detached worktree of the new version (it makes commits and takes
# them back). BASE.txt: random.txt of the base for as many sequences. A line for each mistake:
#   detected      lockstep.py ended with 10 and said how many differences have no proof: the only outcome that counts
#   not detected  it explained every difference. Right for `override`: what comes out there proves nothing, so the base proves as much, and only the unit tests see it.
# 0: every mistake that proves too much is detected. 1: one is not. 2: no result, the files are not whole or lockstep.py or a build failed. 75: BLOCKED. After 2 and 75 there is no line for that mistake.
set -euo pipefail
D=$(realpath "$(dirname "$0")"); . "$D/worktree.sh"; own_worktree
base=$(realpath "$1") out=$(realpath -m "$2") n=${3:-20000}; cd "$(git rev-parse --show-toplevel)"
[ -z "$(git status --porcelain)" ] && [ -z "$(git branch --show-current)" ] || { echo "FAIL: not a clean detached worktree" >&2; exit 1; }
head=$(git rev-parse HEAD); on_exit 'git reset -q --hard "$head"'; : > "$out"; missed=0; k=0
none() { echo "$1: $name: $2" >&2; exit "$3"; }
while true; do
    name=$(python3 -I - "$D/mutate.py" $k <<'P'
import sys
ns = {}; exec(open(sys.argv[1]).read().split('root = pathlib')[0], ns)
want = ['sp_check: Many is silent', 'pv_consistent: Many agrees with every owner', 'operand: a Many object does not count', 'bind: an earlier instance is forgotten', 'copy: static storage', 'join: Many gets ways back',
        'field: a marked one is a proof', 'field: an earlier instance is the current one', 'field: the pins of a Many holder are inherited', 'deep read: the ways of the holder come with it', 'override: a known owner is a way out']
if int(sys.argv[2]) >= len(want): sys.exit(0)
(m,) = [m for m in ns['M'] if m[0] == want[int(sys.argv[2])]]; p = 'src/mir/lease.rs'; s = open(p).read(); at = s.index('\nmod tests {'); assert s[:at].count(m[2]) == 1
open(p, 'w').write(s[:at].replace(m[2], m[3]) + s[at:]); print(m[0])
P
    ); [ -n "$name" ] || break; k=$((k + 1))
    git -c user.name=planted -c user.email=planted@localhost commit -qam "planted: $name"; mkdir -p target; rm -rf target/planted
    code=0; "$D/lockstep.sh" target/planted "$n" 60 > target/planted.log 2>&1 || code=$?
    case $code in 0) ;; 75|137) none BLOCKED "lockstep.sh ended with $code" 75 ;; *) tail -n 5 target/planted.log >&2; none FAIL "lockstep.sh ended with $code" 2 ;; esac
    code=0; said=$(python3 -I "$D/lockstep.py" "$base" target/planted/random.txt) || code=$?
    case "$code $(tail -n 1 <<< "$said")" in
        '10 RESULT unexplained '[1-9]*) how=detected ;;
        '0 RESULT explained') how='not detected'; [[ $name == override* ]] || missed=1 ;;
        '2 RESULT input') none FAIL "$(grep '^FAIL' <<< "$said")" 2 ;;
        *) none FAIL "lockstep.py ended with $code and said: $(tail -n 1 <<< "$said")" 2 ;;
    esac
    printf '%s\t%s\t%s\n' "$how" "$name" "$(sed -n 2p <<< "$said")" | tee -a "$out"; git reset -q --hard "$head"
done
exit $missed
