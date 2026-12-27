#!/usr/bin/env bash
# compare.sh BASE NEW : two complete runs of run.sh. 0: the same answers, but for what #570 expects of the replay. 1: a difference, which is a STOP and no failure of the harness.
# compare.sh frozen BASE : is the run of the base what #569 froze (run-1/)? D569 as for run.sh.
set -uo pipefail
D=$(realpath "$(dirname "$0")"); D569=$(realpath "${D569:-$D/../569}"); bad=0
same() { local d; if d=$(diff "$2" "$3"); then echo "same       $1"; else echo "DIFFERENT  $1"; head -n 20 <<< "$d"; bad=1; fi; }
of() { grep -P "^$1\t" "$2" | sort; }
if [ "$1" = frozen ]; then
    F=$D569/run-1; B=$2
    for f in corpus flip flip_run; do same "$f" <(zcat "$F/$f-base.tsv.gz") "$B/$f.tsv"; done
    same search <(zcat "$F/search-base.tsv.gz" | sort) <(of SEARCH "$B/search.tsv")
    same cases <(of CASE "$F/verdicts-base.tsv") <(cat "$B"/{p,m,b}.tsv | grep -P '^CASE\t' | sort)
    for k in LOG ORDER; do same "replay $k" <(zcat "$F/replay.tsv.gz" | grep -P "^base\t$k\t" | cut -f2- | sort) <(of $k "$B/replay.tsv"); done
    exit $bad
fi
B=$1 N=$2
for f in corpus search flip flip_run p m b; do same "$f" "$B/$f.tsv" "$N/$f.tsv"; done
same 'replay, verdicts and findings' <(of INPUT "$B/replay.tsv") <(of INPUT "$N/replay.tsv")
same 'replay, inputs left out' <(of SKIP "$B/replay.tsv") <(of SKIP "$N/replay.tsv")
same 'replay, carriers and other orders (for #572)' <(of ORDER "$B/replay.tsv") <(of ORDER "$N/replay.tsv")
same 'many ways, verdicts and findings' <(of INPUT "$B/many.tsv") <(of INPUT "$N/many.tsv")
echo "many ways: $(of INPUT "$N/many.tsv" | wc -l) inputs, $(of MANY "$N/many.tsv" | wc -l) lose their ways, open edges in $(of LOG "$B/many.tsv" | cut -f2 | sort -u | wc -l) before, $(of LOG "$N/many.tsv" | cut -f2 | sort -u | wc -l) now, orders that differ $(of ORDER "$B/many.tsv" | wc -l) before, $(of ORDER "$N/many.tsv" | wc -l) now"
[ "$(of LOG "$N/many.tsv" | wc -l)" = 0 ] || bad=1
echo "replay, open edges: $(of LOG "$B/replay.tsv" | wc -l) before, $(of LOG "$N/replay.tsv" | wc -l) now"; [ "$(of LOG "$N/replay.tsv" | wc -l)" = 0 ] || bad=1
echo "inputs in which a value lost its ways: $(of MANY "$N/replay.tsv" | wc -l)"; of MANY "$N/replay.tsv" | cut -f2- | head -n 20
exit $bad
