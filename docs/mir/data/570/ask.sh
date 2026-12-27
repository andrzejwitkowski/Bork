# ask.sh OUT D570 D569 : the heavy part of run.sh, inside the guard.
set -uo pipefail
out=$1 D=$2 D569=$3; export CORPUS=$PWD E0=$D569; . "$D/jobs.sh"
# The programs cargo built just now, not the newest that lie about.
cargo build --release --features codegen --bin bork --test flip --test flip_run --test search_gate --test e0 --test replay --message-format=json 2> "$out/build.log" > "$out/build.json" || { tail -n 40 "$out/build.log"; exit 1; }
eval "$(python3 -I - "$out/build.json" <<'P'
import json, shlex, sys
for m in map(json.loads, open(sys.argv[1])):
    if m['reason'] == 'compiler-artifact' and m['executable']: print(f"bin_{m['target']['name'].replace('-', '_')}={shlex.quote(m['executable'])}")
    if m['reason'] == 'build-script-executed':
        for k, v in m['env']:
            if k == 'BORK_RUNTIME_DEBUG_LIB': print(f'export {k}={shlex.quote(v)}')
P
)"
: "${BORK_RUNTIME_DEBUG_LIB:?}" "${bin_bork:?}" "${bin_flip:?}" "${bin_flip_run:?}" "${bin_search_gate:?}" "${bin_e0:?}" "${bin_replay:?}"
start search 240 SEARCH=1846 bash -o pipefail -c 'SEARCH=$1/cases.json "$2" --exact the_cases_of_the_search --nocapture | grep "^SEARCH" | sort > "$1/search.tsv" && echo END >> "$1/search.tsv"' - "$out" "$bin_search_gate"
start flip 240 PROGRAM=554,CASE=998 env OUT="$out/flip.tsv" "$bin_flip"
start flip_run 240 - env OUT="$out/flip_run.tsv" "$bin_flip_run"
start corpus 240 - python3 "$D569/corpus.py" "$bin_bork" "$out/corpus.tsv"
for x in p=59 m=47 b=29; do start "${x%=*}" 240 "CASE=${x#*=}" env CASES="$D569/cases-${x%=*}.tsv" OUT="$out/${x%=*}.tsv" "$bin_e0" --exact e0; done
start replay 400 INPUT=4057,SKIP=324,PANIC=0 env SEARCH="$out/cases.json" OUT="$out/replay.tsv" "$bin_replay" --exact replay
start many 400 INPUT=864,SKIP=0,PANIC=0 env ONLY=1 SEARCH="$out/many.json" OUT="$out/many.tsv" "$bin_replay" --exact replay
finish; code=$?
sed -i -E 's/0x[0-9a-f]+/0x../g; s/ \([0-9]+\) panicked/ panicked/g; s#[^ ]*/target/tmp/[^ ]*/#..#g' "$out/flip_run.tsv"
bash "$D/complete.sh" "$out" || [ $code = 75 ] || code=1
exit $code
