# Sourced by the scripts that change the sources of the worktree they run in. One of them at a time: own_worktree comes before the look whether the tree is clean, before OUT is made and before
# anything that cleans up, and holds until the script and all it started are gone, so also while it cleans up. A script that does not get the worktree has touched nothing.
# The lock is in the git directory of this worktree, not in the tree. A script started by the owner has its descriptor 8, and so owns the worktree too.
own_worktree() {
    local lock; lock=$(git rev-parse --absolute-git-dir)/harness-570.lock || { echo "FAIL: not in a git worktree" >&2; exit 1; }
    [ /proc/$$/fd/8 -ef "$lock" ] && return
    exec 8>> "$lock"; flock -n 8 || { echo "BLOCKED: another run of #570 has this worktree" >&2; exit 75; }
}
# on_exit COMMAND : puts the tree back, however the script ends; the command may run twice. A signal ends the job first, and one that comes while the tree is put back is not heard. The handler
# of a signal puts it back itself: `exit` alone would not do if the script is ending already, bash does not start the handler of EXIT again.
on_exit() { to_put_back=$1; trap put_back EXIT; trap 'put_back; exit 130' INT; trap 'put_back; exit 143' TERM HUP; }
put_back() { trap '' INT TERM HUP; eval "$to_put_back"; }
