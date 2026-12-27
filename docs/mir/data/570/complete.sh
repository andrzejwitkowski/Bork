# complete.sh OUT : what the rows have to say about each other, and that nothing in them is a crash. A refusal is an answer, a crash is none.
out=$1 bad=0; . "$(dirname "$0")/jobs.sh"
say() { echo "INCOMPLETE $*"; bad=1; }
count() { awk -F'\t' "$2" "$out/$1" | wc -l; }
[ "$(grep -c '^programs/' "$out/corpus.tsv")" = 826 ] && tail -n 1 "$out/corpus.tsv" | grep -qx "END.826" || say "corpus: not 826 programs"
[ "$(count corpus.tsv '/^programs/ && ($2 != 0 && $2 != 1 || $4 ~ /panicked/)')" = 0 ] || say "corpus: the compiler crashed"
accepted=$(count flip.tsv '$1 == "CASE" && $4 != "unedited" && $6 == "accepted"')
why=$(rows_of "$out/flip_run.tsv" "RUN=$accepted"); [ -z "$why" ] || say "flip_run: $why"
[ "$(count flip_run.tsv '$1 == "RUN" && $6 == "not-run"')" = 0 ] || say "flip_run: a program was not run"
for x in p m b; do [ "$(count $x.tsv '$1 == "CASE" && ($5 == "panic" || $7 ~ /not-run/)')" = 0 ] || say "$x: a case crashed or was not run"; done
for x in replay many; do [ "$(count $x.tsv '$1 == "INPUT" && $3 != 22')" = 0 ] || say "$x: an input without all 22 orders"; done
[ "$(count replay.tsv '$1 == "SKIP" && $3 != "frontend"')" = 0 ] || say "replay: an input was left out behind the front end"
# `error` of the search is a refusal of the front end or a crash: it is the first only if the replay says so of the same program.
diff <(awk -F'\t' '$3 == "error" || $4 == "error" { print $2 }' "$out/search.tsv" | sort) <(awk -F'\t' '$1 == "SKIP" && $2 ~ /^search:/ && $2 !~ /:edited$/ { print substr($2, 8) }' "$out/replay.tsv" | sort) > /dev/null || say "search: an error that is no refusal of the front end"
exit $bad
