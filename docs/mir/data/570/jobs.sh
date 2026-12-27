# Runs jobs side by side and knows how each of them ended. Sourced by run.sh and test_run.sh; `out` is the directory of this run.
# start NAME SECONDS ROWS COMMAND.. : the command has to end by itself with 0 and leave $out/NAME.tsv: ROWS rows and a last line `END..`.
# ROWS: `word=number,..`, for each first field of a row; `-`: no file is expected.
# finish : 0 if every job did, 75 (BLOCKED) if one could not run (the guard, or killed for memory), else 1 (FAIL). A verdict in a row is no matter of this file.
declare -A pid rows
names=()
start() {
    names+=("$1"); rows[$1]=$3
    timeout "$2" "${@:4}" > "$out/$1.log" 2>&1 &
    pid[$1]=$!
}
rows_of() { # FILE ROWS : says what is missing
    [ -s "$1" ] || { echo "no file"; return; }
    tail -n 1 "$1" | grep -q '^END' || echo "no END"
    local want
    for want in ${2//,/ }; do
        local n; n=$(cut -f1 "$1" | grep -cx -- "${want%%=*}")
        [ "$n" = "${want#*=}" ] || echo "$n rows ${want%%=*}, not ${want#*=}"
    done
}
finish() {
    local n code why bad=0 blocked=0
    for n in "${names[@]}"; do
        wait "${pid[$n]}"; code=$?; why=
        case $code in 0) ;; 75|137) blocked=1; why="exit $code" ;; 124) bad=1; why="out of time" ;; *) bad=1; why="exit $code" ;; esac
        if [ -z "$why" ] && [ "${rows[$n]}" != - ]; then
            why=$(rows_of "$out/$n.tsv" "${rows[$n]}" | paste -sd ';'); [ -z "$why" ] || bad=1
        fi
        echo "JOB $n: ${why:-done}"
    done
    [ $bad = 0 ] || return 1
    [ $blocked = 0 ] || return 75
}
