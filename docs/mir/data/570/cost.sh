#!/usr/bin/env bash
# cost.sh build NAME DIR : in the root of a clean worktree (75: BLOCKED), builds cost.rs of #569 without the instruments and puts it into DIR/cost-NAME.
# cost.sh run DIR OUT.tsv : base, new and again (a second copy of base) in turns, five rounds, each input in a process of its own. With nothing else running, under `guarded.sh bench`.
# cost.sh gate OUT.tsv : 0: every median is within 5 % of the base. 1: one is not. 75 (BLOCKED): the two copies of the base differ by more than 2.5 %. D569 as for run.sh.
set -euo pipefail
D=$(realpath "$(dirname "$0")"); D569=$(realpath "${D569:-$D/../569}")
case $1 in
build)
    . "$D/worktree.sh"; own_worktree
    [ -z "$(git status --porcelain -- src crates tests)" ] || { echo "FAIL: src, crates or tests are changed" >&2; exit 1; }
    mkdir -p "$3"; on_exit 'rm -f tests/cost.rs'; cp "$D569/cost.rs" tests/
    # Without a build there is nothing to read, whatever the reason: the exit code of the guard says which it is.
    code=0; built=$(scripts/guarded.sh cargo test --release --no-run --test cost --message-format=json) || code=$?
    case $code in 0) ;; 75|137) echo "BLOCKED: no build, exit $code" >&2; exit 75 ;; *) echo "FAIL: no build, exit $code" >&2; exit 1 ;; esac
    exe=$(python3 -I -c "import json,sys; print([m['executable'] for m in map(json.loads, sys.stdin) if m['reason']=='compiler-artifact' and m['target']['name']=='cost'][-1])" <<< "$built")
    cp "$exe" "$3/cost-$2" ;;
run)
    [ ! -e "$3" ] || { echo "FAIL: $3 is there already" >&2; exit 1; }
    cp "$2/cost-base" "$2/cost-again"
    for input in corpus0 chain4000 self1000; do for round in 1 2 3 4 5; do for v in base new again; do
        E0=$D569 INPUT=$input "$2/cost-$v" --nocapture 2>/dev/null | grep '^COST' | sed "s/^COST/$v\t$round/" >> "$3"
    done; done; done ;;
gate)
    python3 -I - "$2" <<'P'
import collections, statistics, sys
t, peak, rows = collections.defaultdict(list), {}, 0
for l in open(sys.argv[1]):
    v, _, i, _, m, *_, p = l.rstrip('\n').split('\t'); rows += 1; t[i, v].append(float(m)); peak[i, v] = max(peak.get((i, v), 0), float(p))
if rows != 45 or any(len(x) != 5 for x in t.values()): sys.exit(f'FAIL: {rows} rows, not 45')
m = {k: statistics.median(x) for k, x in t.items()}; bad = blocked = False
print(f'{"input":12}{"base ms":>10}{"new ms":>10}{"new":>8}{"A/A":>8}   peak MB base, new')
for i in ('corpus0', 'chain4000', 'self1000'):
    rel = lambda v: 100 * (m[i, v] / m[i, 'base'] - 1); noisy, slow = abs(rel('again')) > 2.5, rel('new') > 5; blocked |= noisy; bad |= slow
    print(f'{i:12}{m[i, "base"]:10.3f}{m[i, "new"]:10.3f}{rel("new"):+7.1f}%{rel("again"):+7.1f}%   {peak[i, "base"]:.0f}, {peak[i, "new"]:.0f}  {"BLOCKED: noise" if noisy else "FAIL" if slow else "held"}')
sys.exit(75 if blocked else int(bad))
P
    ;;
esac
