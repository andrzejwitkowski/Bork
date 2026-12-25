#!/usr/bin/env bash
# Runs one heavy job (cargo, corpus, benchmark) under hard resource limits:
#   scripts/guarded.sh [build|bench] <command> [args...]
#
# build (default): nice 19, idle I/O, CARGO_BUILD_JOBS=2. bench: the same limits and lock, scheduling left alone.
# The job gets a cgroup of its own (memory cap, no swap, all children; over the cap the whole group is killed), and one
# lock in the common git directory lets one guarded job run at a time in all worktrees of this repository.
# Exit code: that of the command; 137 if it was killed for memory; 75 if the guard refused to start it or stopped it for disk space.
#
# Settings (GiB): GUARD_MEM=6 cap, GUARD_RESERVE=4 left for the rest of the machine, GUARD_DISK=20 kept free on disk;
# GUARD_WAIT=0 seconds to wait for the lock; GUARD_TMP for temporary files (default: target/guarded of this worktree).
# The disk is watched where GUARD_TMP and cargo's target directory are, not where else the command may write:
# cargo's is CARGO_TARGET_DIR or target/; a --target-dir argument or a cargo configuration is not read.
#
# It is no promise that the machine never runs out of memory: MemAvailable is read once, before the start, and
# processes started without the guard are neither limited nor locked out.
set -uo pipefail

refuse() { echo "guarded: BLOCKED: $*" >&2; exit 75; }

profile=build
case "${1:-}" in build|bench) profile=$1; shift ;; esac
[ $# -gt 0 ] || refuse "no command given"

mem=${GUARD_MEM:-6} reserve=${GUARD_RESERVE:-4} disk=${GUARD_DISK:-20} wait=${GUARD_WAIT:-0}
for n in "$mem" "$reserve" "$disk" "$wait"; do
    [[ $n =~ ^[0-9]+$ ]] || refuse "settings are whole numbers, got '$n'"
done
# Decimal, also with a leading zero.
mem=$((10#$mem)) reserve=$((10#$reserve)) disk=$((10#$disk)) wait=$((10#$wait))
[ "$mem" -gt 0 ] || refuse "GUARD_MEM must be positive"

here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel) || refuse "not in a git worktree"
lock=$(git -C "$here" rev-parse --path-format=absolute --git-common-dir)/guarded.lock
command -v systemd-run >/dev/null || refuse "no systemd-run, so no limits"

# The job inherits descriptor 9: the lock is held as long as any process of the job lives, also if this script is killed.
exec 9>>"$lock" || refuse "cannot open $lock"
flock -w "$wait" 9 || refuse "another guarded job runs: $(tail -n 1 "$lock")"

avail=$(( $(awk '/^MemAvailable:/ { print $2 }' /proc/meminfo) / 1048576 ))
[ "$avail" -ge $((mem + reserve)) ] || refuse "$avail GiB of memory available, needs $mem (cap) + $reserve (reserve)"

work=${GUARD_TMP:-$root/target/guarded}
mkdir -p "$work" || refuse "cannot create $work"
outputs=("$work" "${CARGO_TARGET_DIR:-$root/target}")
for dir in "${outputs[@]}"; do
    mkdir -p "$dir" && [ "$(stat -f -c %T "$dir")" != tmpfs ] || refuse "$dir is in memory (tmpfs), use a directory on disk"
done
# Of the fuller disk, if they are on two.
free_mib() { df -m --output=avail "${outputs[@]}" | tail -n +2 | tr -d ' ' | sort -n | head -n 1; }
before=$(free_mib)
[ "$before" -ge $((disk * 1024)) ] || refuse "$((before / 1024)) GiB free on disk, $disk must stay free"

unit=bork-guard-$$-$RANDOM
tmp=$work/$unit
mkdir "$tmp" || refuse "cannot create $tmp"
holder="$(date +%FT%T) pid $$ $root: $*"
finish() {
    # The launcher and the watcher, also before their `$!` is noted. Before systemd has made the scope there is only
    # the launcher to stop.
    # shellcheck disable=SC2046
    kill $(jobs -p) 2>/dev/null
    # Whatever the job left behind goes with it; after a normal end there is nothing to stop.
    systemctl --user stop "$unit.scope" 2>/dev/null
    # A killed process takes a moment to give its memory back. It has the lock until then, so the free lock says that the job is gone.
    exec 9>&-
    local gone=
    for _ in {1..100}; do
        flock -n "$lock" truncate -s 0 "$lock" && gone=1 && break
        [ "$(tail -n 1 "$lock")" = "$holder" ] || { gone=1; break; }
        sleep 0.1
    done
    [ -n "$gone" ] || echo "guarded: the job is still running, see: systemctl --user status $unit.scope" >&2
    rm -rf -- "$tmp" "$tmp".*
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

echo "$holder" >"$lock"
export TMPDIR=$tmp
nice=()
if [ "$profile" = build ]; then
    export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}
    nice=(nice -n 19 ionice -c 3)
fi

# Runs inside the cgroup: the command starts only if the kernel really holds the limits.
# shellcheck disable=SC2016
inside='
cg=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)
got="$(cat "$cg/memory.max") $(cat "$cg/memory.swap.max") $(cat "$cg/memory.oom.group")"
[ "$got" = "$1 0 1" ] || { echo "guarded: BLOCKED: limits not in force (max, swap, oom.group: $got)" >&2; exit 75; }
report=$2; shift 2
"$@"; code=$?
cat "$cg/memory.peak" >"$report"
exit $code'

systemd-run --user --scope --quiet --collect --expand-environment=no --unit="$unit" \
    -p MemoryMax="${mem}G" -p MemorySwapMax=0 -p OOMPolicy=kill \
    "${nice[@]}" sh -c "$inside" guarded $((mem * 1073741824)) "$tmp.peak" "$@" <&0 &
job=$!
(
    low=$before
    while sleep 2; do
        now=$(free_mib)
        [ "$now" -ge "$low" ] || { low=$now; echo "$low" >"$tmp.low"; }
        [ "$now" -ge $((disk * 1024)) ] || { : >"$tmp.full"; systemctl --user stop "$unit.scope"; exit; }
    done
) 9>&- &
wait "$job"
code=$?

peak=$(cat "$tmp.peak" 2>/dev/null)
shown=unknown
[ -z "$peak" ] || shown="$((peak / 1048576)) MiB"
low=$(cat "$tmp.low" 2>/dev/null)
echo "guarded: exit $code, memory peak $shown of $mem GiB, disk $((before - ${low:-$before})) MiB at the most" >&2
if [ -e "$tmp.full" ]; then code=75; echo "guarded: BLOCKED: stopped, less than $disk GiB left on disk" >&2; fi
exit "$code"
