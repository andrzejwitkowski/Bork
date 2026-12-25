#!/usr/bin/env bash
# Self-check of guarded.sh on this machine. It needs a user systemd with cgroup v2, so CI does not run it. About 15 s.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1
g=scripts/guarded.sh
mkdir -p target && dir=$(mktemp -d "$PWD/target/guarded-test.XXXXXX") || exit 1
trap 'rm -rf -- "$dir"' EXIT
export GUARD_TMP=$dir/work GUARD_MEM=1 GUARD_RESERVE=1
failed=0
check() { # name, wanted, got
    if [ "$2" = "$3" ]; then echo "ok    $1"; else echo "FAIL  $1: wanted '$2', got '$3'"; failed=1; fi
}
code() { "$@" >"$dir/out" 2>&1; echo $?; }
process() { if [ ! -s "$dir/$1" ]; then echo "never started"; elif kill -0 "$(cat "$dir/$1")" 2>/dev/null; then echo alive; else echo gone; fi; }
says() { grep -c -- "$1" "$dir/out"; }
echo 'b = [bytearray(b"x") * (1 << 20) for _ in range(1500)]; print("survived")' >"$dir/hog.py"

check "exit code of the command" 37 "$(code $g sh -c 'exit 37')"
check "limits as the job sees them" "1073741824 0 1" "$($g sh -c 'c=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup); echo $(cat $c/memory.max $c/memory.swap.max $c/memory.oom.group)' 2>/dev/null)"
check "over the cap: killed" 137 "$(code $g python3 "$dir/hog.py")"
check "over the cap: did not survive" 0 "$(says survived)"
# The hog is a grandchild, its sibling and its parent did nothing wrong: all of them have to go.
check "over the cap in a grandchild: killed" 137 "$(code $g sh -c "sh -c 'echo \$\$ >$dir/sibling; exec sleep 60' & sleep 0.3; sh -c 'python3 $dir/hog.py; echo child-survived'; echo parent-survived")"
check "over the cap in a grandchild: parent gone" 0 "$(says survived)"
check "over the cap in a grandchild: sibling gone" gone "$(process sibling)"
check "a process left behind is stopped" 0 "$(code $g sh -c "sh -c 'echo \$\$ >$dir/orphan; exec sleep 60' >/dev/null 2>&1 & sleep 0.3")"
check "a process left behind is gone" gone "$(process orphan)"
check "profile build lowers the priority" "19 2" "$($g sh -c 'echo $(nice) $CARGO_BUILD_JOBS' 2>/dev/null)"
check "profile bench leaves it alone" "$(nice) none" "$(env -u CARGO_BUILD_JOBS $g bench sh -c 'echo $(nice) ${CARGO_BUILD_JOBS:-none}' 2>/dev/null)"

$g sh -c "touch $dir/started; sleep 60" >/dev/null 2>&1 &
holder=$!
until [ -e "$dir/started" ]; do sleep 0.1; done
check "a second job is refused" 75 "$(code $g true)"
check "a second job is told who runs" 1 "$(says 'another guarded job runs: .*sleep 60')"
other=$(git worktree list --porcelain | sed -n 's/^worktree //p' | while read -r w; do [ -d "$w" ] && [ "$w" != "$PWD" ] && echo "$w" && break; done)
check "all worktrees share the lock" "$(git rev-parse --path-format=absolute --git-common-dir)" "$(git -C "${other:-.}" rev-parse --path-format=absolute --git-common-dir)"
kill "$holder"; wait "$holder"
check "a stopped guard stops its job" 143 $?
check "the lock is free again" 0 "$(GUARD_WAIT=5 code $g true)"

check "too little memory: refused" 75 "$(GUARD_RESERVE=100000 code $g touch "$dir/ran")"
check "too little disk: refused" 75 "$(GUARD_DISK=1000000 code $g touch "$dir/ran")"
check "temporary files in memory: refused" 75 "$(GUARD_TMP=/dev/shm/guarded-test code $g touch "$dir/ran")"
check "cargo target in memory: refused" 75 "$(CARGO_TARGET_DIR=/dev/shm/guarded-test code $g touch "$dir/ran")"
rmdir /dev/shm/guarded-test 2>/dev/null
check "a bad setting: refused" 75 "$(GUARD_MEM=6G code $g touch "$dir/ran")"
# A systemd-run that sets no limits: the command must not start.
mkdir "$dir/bin"
printf '#!/bin/sh\nwhile [ "$1" != sh ]; do shift; done\nexec "$@"\n' >"$dir/bin/systemd-run"
chmod +x "$dir/bin/systemd-run"
check "limits not in force: refused" 75 "$(PATH=$dir/bin:$PATH code $g touch "$dir/ran")"
check "limits not in force: says so" 1 "$(says 'limits not in force')"
check "no refused command ran" no "$([ -e "$dir/ran" ] && echo yes || echo no)"
check "own temporary files are removed" 0 "$(find "$dir/work" -mindepth 1 | wc -l)"
exit $failed
