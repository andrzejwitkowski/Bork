#!/usr/bin/env bash
# test_run.sh : the harness against jobs that go wrong, each in its own way. A second or two. Exit 1 if one of them passes.
set -u
D=$(realpath "$(dirname "$0")"); work=$(mktemp -d); trap 'rm -rf "$work"' EXIT; failed=0
good='printf "CASE\ta\trefused\nCASE\tb\taccepted\nEND\t2\n" >'
# expect CODE WORDS NAME COMMAND [SECONDS] : a run of a good job and of this one ends with CODE and says WORDS of it.
expect() {
    local said code
    said=$(out=$work/${3// /-}; mkdir "$out"; . "$D/jobs.sh"
        start fine 5 CASE=2 sh -c "$good $out/fine.tsv"
        start odd "${5:-5}" CASE=2 sh -c "${4//OUT/$out/odd.tsv}"
        finish); code=$?
    if [ $code = "$1" ] && grep -q "JOB odd: .*$2" <<< "$said" && grep -q 'JOB fine: done' <<< "$said"; then echo "ok   $3"; else echo "FAIL $3: exit $code, $said"; failed=1; fi
}
expect 0 'done' 'a refusal is an answer' "$good OUT"
expect 1 'exit 1' 'a complete file and exit 1' "$good OUT; exit 1"
expect 1 'exit 139' 'a signal' "$good OUT; kill -SEGV \$\$"
expect 1 'out of time' 'a job that hangs' "$good OUT; sleep 30" 1
expect 1 'no END' 'a file cut off' 'printf "CASE\ta\nCASE\tb\n" > OUT'
expect 1 '1 rows CASE, not 2' 'a row that is missing' 'printf "CASE\ta\nEND\t2\n" > OUT'
expect 1 '3 rows CASE, not 2' 'a row too many' 'printf "CASE\ta\nCASE\tb\nCASE\tb\nEND\t2\n" > OUT'
expect 1 'no file' 'no file at all' 'true'
expect 75 'exit 75' 'the guard refused' 'exit 75'
expect 75 'exit 137' 'killed for memory' 'kill -KILL $$'
# The same directory twice, with files of a run before.
mkdir "$work/old"; "$D/run.sh" "$work/old" > "$work/said" 2>&1; code=$?
if [ $code = 1 ] && grep -q 'is there already' "$work/said"; then echo "ok   files of an earlier run"; else echo "FAIL files of an earlier run: exit $code"; failed=1; fi
# complete.sh: rows that are there and say that something crashed.
rows() {
    mkdir "$work/$1"; local o=$work/$1 i
    { for i in $(seq 542); do printf 'programs/%s\t0\tx\t-\n' "$i"; done; for i in $(seq 284); do printf 'programs/x%s\t1\t-\terror\n' "$i"; done; printf 'END\t826\n'; } > "$o/corpus.tsv"
    printf 'CASE\tp\tmain\t_1\tN\taccepted\nEND\n' > "$o/flip.tsv"; printf 'RUN\tp\tmain\t_1\tN\tclean\nEND\n' > "$o/flip_run.tsv"
    for i in p m b; do printf 'CASE\ta\ta\t-\trefused\t0\t-\nEND\n' > "$o/$i.tsv"; done
    printf 'SEARCH\ts\terror\terror\nEND\n' > "$o/search.tsv"; printf 'SKIP\tsearch:s:edited\tfrontend\nSKIP\tsearch:s\tfrontend\nINPUT\tq\t22\trefused\tno\nEND\n' | tee "$o/many.tsv" > "$o/replay.tsv"
}
crash() { # NAME FILE SED WORDS
    rows "$1"; sed -i -E "$3" "$work/$1/$2"; local said; said=$(bash "$D/complete.sh" "$work/$1"); local code=$?
    if [ $code = "$5" ] && grep -q "$4" <<< "$said."; then echo "ok   $1"; else echo "FAIL $1: exit $code, $said"; failed=1; fi
}
crash 'complete rows' corpus.tsv 's/^$//' '.' 0
crash 'the compiler ends with a signal' corpus.tsv '1s/\t0\t/\t-11\t/' 'the compiler crashed' 1
crash 'the compiler panics' corpus.tsv '$!s/\terror$/\tthread main panicked/' 'the compiler crashed' 1
crash 'a flip that was not run' flip_run.tsv 's/clean/not-run/' 'not run' 1
crash 'an accepted flip with no run' flip_run.tsv '1d' '0 rows RUN, not 1' 1
crash 'a case that panicked' m.tsv 's/refused/panic/' 'crashed or was not run' 1
crash 'an input with 21 orders' replay.tsv 's/\t22\t/\t21\t/' 'without all 22' 1
crash 'an input that has no MIR' replay.tsv '2s/frontend/mir/' 'left out behind' 1
crash 'a crash of the search' replay.tsv '2d' 'no refusal of the front end' 1
exit $failed
