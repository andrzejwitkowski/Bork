"""test_worktree.py : the scripts that change the worktree they run in, on a clone of the last commit whose guard only plays. No compiler. Two runs that want one worktree, what a run leaves behind,
BLOCKED against FAIL, and what planted.sh may count as detected. All paths have a space in them. Exit 1 if one run disturbs another, or if anything but a difference without a proof is detected."""
import json, os, pathlib, shutil, signal, subprocess, sys, tempfile, time
HERE = pathlib.Path(__file__).parent.resolve(); sys.path.insert(0, str(HERE)); sys.dont_write_bytecode = True; failed = 0
ROOT = pathlib.Path(subprocess.run(['git', 'rev-parse', '--show-toplevel'], cwd=os.environ.get('REPO', HERE), capture_output=True, text=True, check=True).stdout.strip())
def check(name, ok, said=''):
    global failed; failed |= not ok; print('ok  ' if ok else 'FAIL', name, '' if ok else said, flush=True)
# What the guard does with the job: it says that it has begun, waits for GO, looks whether the sources are still those it began with, and leaves the file a run would leave.
GUARD = r'''#!/bin/bash
case $PLAY in refuse) echo "guarded: BLOCKED: played" >&2; exit 75 ;; killed) exit 137 ;; broken) exit 101 ;; esac
sources() { git status --porcelain; cat src/mir/*.rs src/mir/lease/*.rs tests/*.rs | sha256sum; }
if [ -n "$MARK" ]; then
    before=$(sources); echo begun >> "$MARK"
    for _ in $(seq 400); do [ -e "$GO" ] && break; sleep 0.05; done
    [ "$before" = "$(sources)" ] && echo intact >> "$MARK" || echo DISTURBED >> "$MARK"
fi
[ -z "$OUT" ] || [ -z "$LEAVE" ] || cp "$LEAVE" "$OUT/random.txt"
exit 0
'''
NO, YES = '001---U', '111c--C'
def file(side, first, sequences=2):
    rest = {'before': f'{NO},{NO},-', 'after': f'{NO},{NO},-,0'}[side]
    rows = [f'{q} {s} join 0 {" ".join([first if (q, s) == (2, 1) else rest] + [rest] * 4)} {int(side == "after")}' for q in range(1, sequences + 1) for s in (0, 1)]
    return '\n'.join([f'HEAD lockstep {side} random {sequences} 2', *rows, f'END {len(rows)}']) + '\n'

with tempfile.TemporaryDirectory(prefix='two words ') as t:
    t = pathlib.Path(t); repo, h = t / 'repo', t / 'harness'; git = lambda *a: subprocess.run(['git', *a], cwd=repo, capture_output=True, text=True, check=True).stdout
    subprocess.run(['git', 'clone', '-q', '--shared', str(ROOT), str(repo)], check=True, capture_output=True); git('checkout', '-q', '--detach')
    (repo / 'scripts/guarded.sh').write_text(GUARD); git('-c', 'user.name=t', '-c', 'user.email=t@localhost', 'commit', '-qam', 'a guard that plays'); head = git('rev-parse', 'HEAD')
    shutil.copytree(HERE, h, ignore=shutil.ignore_patterns('*.tsv', '*.gz', '__pycache__'))
    files = {'base': file('before', f'{NO},{YES},1'), 'proof': file('after', f'{YES},{NO},1,0'), 'none': file('after', f'{YES},{YES},-,0'), 'cut': file('before', f'{NO},{YES},1')[:-30], 'three': file('before', f'{NO},{YES},1', 3)}
    for n, text in files.items(): (t / n).write_text(text)
    env = {**os.environ, 'D569': str(ROOT / 'docs/mir/data/569')}; made = iter(range(1000))
    def start(script, *args, **more): return subprocess.Popen([str(h / script), *map(str, args)], cwd=repo, env={**env, **{k: str(v) for k, v in more.items()}}, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    def end(p): said = p.communicate(timeout=120)[0]; return p.returncode, said
    def new(): return t / f'out {next(made)}'
    def clean(): return git('status', '--porcelain') == '' and git('rev-parse', 'HEAD') == head
    def begun(mark):
        for _ in range(400):
            if mark.exists(): return True
            time.sleep(0.05)
    runs = {'run.sh': lambda out: ('run.sh', out), 'lockstep.sh': lambda out: ('lockstep.sh', out, 2, 2), 'cost.sh build': lambda out: ('cost.sh', 'build', 'x', out), 'planted.sh': lambda out: ('planted.sh', t / 'base', out, 2)}
    # Two that want one worktree: the first keeps its sources, the second has touched nothing.
    for owner in ('run.sh', 'lockstep.sh'):
        mark, go = new(), new(); first = start(*runs[owner](new()), MARK=mark, GO=go); began = begun(mark); before = git('status', '--porcelain')
        for other, args in runs.items():
            out = new(); code, said = end(start(*args(out)))
            check(f'{other} while {owner} runs: BLOCKED, and nothing touched', began and code == 75 and 'another run' in said and not out.exists() and before == git('status', '--porcelain') != '', (code, said[-300:]))
        go.touch(); code, said = end(first)
        check(f'{owner} was not disturbed, and cleaned up', code == 0 and mark.read_text().split() == ['begun', 'intact'] and clean(), (code, said[-300:], mark.read_text(), git('status', '--porcelain')))
    for k in range(5):
        mark, go, outs = new(), new(), [new() for _ in range(4)]; all_ = [start('lockstep.sh', o, 2, 2, MARK=mark, GO=go) for o in outs]
        begun(mark); time.sleep(0.5); go.touch(); codes = [end(p)[0] for p in all_]
        check(f'four at once, round {k + 1}: one runs, three are BLOCKED', sorted(codes) == [0, 75, 75, 75] and mark.read_text().split() == ['begun', 'intact'] and [o.exists() for o in outs] == [c == 0 for c in codes] and clean(), (codes, mark.read_text()))
    # How a run ends, and what it leaves.
    for script, args in list(runs.items())[:3]:
        for play, want in (('refuse', 75), ('killed', 75 if script != 'lockstep.sh' else 137), ('broken', 1 if script != 'lockstep.sh' else 101)):
            code, said = end(start(*args(new()), PLAY=play)); check(f'{script}, the guard: {play}: exit {want}, and clean', code == want and clean(), (code, said[-300:]))
    # Stopped at slightly different moments, and stopped again while it cleans up.
    left = []
    for k in range(12):
        mark = new(); p = start('lockstep.sh', new(), 2, 2, MARK=mark, GO=t / 'never'); begun(mark); left += ['nothing to clean up'] if clean() else []; subprocess.run(['pkill', '-TERM', '-P', str(p.pid)])
        for _ in range(40): p.send_signal(signal.SIGTERM); time.sleep(0.0005 * k)
        end(p); left += [] if clean() else [git('status', '--porcelain')]; git('checkout', '-q', '--', 'src'); git('clean', '-fdq', 'src')
    check('a run that is stopped, and stopped again while it cleans up, leaves a clean tree', left == [], left)
    check('and gives the worktree back', end(start('lockstep.sh', new(), 2, 2))[0] == 0)
    (repo / 'src/lib.rs').open('a').write('// mine\n'); changed = git('diff')
    for script, args in runs.items(): code, said = end(start(*args(new()))); check(f'{script} leaves a tree alone that was not clean', code == 1 and git('diff') == changed, (code, said[-200:]))
    git('checkout', '-q', '--', 'src')
    # planted.sh, which owns the worktree and calls lockstep.sh in it.
    def planted(name, code, lines, words='', checker=None, base='base', **more):
        if checker is not None: (h / 'lockstep.py').write_text(checker)
        out = new(); got = end(start('planted.sh', t / base, out, 2, **more)); (h / 'lockstep.py').write_text((HERE / 'lockstep.py').read_text())
        have = [l.split('\t')[0] for l in out.read_text().split('\n')[:-1]]
        check(f'planted.sh, {name}: exit {code}, {len(lines)} lines', got[0] == code and have == lines and words in got[1] and clean(), (got[0], have, got[1][-400:]))
    planted('a difference without a proof', 0, ['detected'] * 11, LEAVE=t / 'none')
    planted('every difference explained', 1, ['not detected'] * 11, LEAVE=t / 'proof')
    planted('the file of the base is cut off', 2, [], 'FAIL', base='cut', LEAVE=t / 'none')
    planted('there is no file of the base', 2, [], 'FAIL', base='nowhere', LEAVE=t / 'none')
    planted('another number of sequences', 2, [], 'not the same steps', base='three', LEAVE=t / 'none')
    planted('the run left no file', 2, [], 'FAIL')
    planted('lockstep.py raises', 2, [], 'ended with 1', checker='raise ValueError("x")\n', LEAVE=t / 'none')
    planted('lockstep.py is no Python', 2, [], 'ended with 1', checker='this is\n', LEAVE=t / 'none')
    for code in (0, 1, 2, 3, 10): planted(f'lockstep.py says nothing and ends with {code}', 2, [], f'ended with {code}', checker=f'raise SystemExit({code})\n', LEAVE=t / 'none')
    planted('lockstep.py says so and crashes', 2, [], 'ended with 1', checker='print("RESULT unexplained 5", flush=True)\nraise ValueError\n', LEAVE=t / 'none')
    planted('few sequences reach Many', 2, [], 'RESULT few', checker='print("RESULT few")\nraise SystemExit(3)\n', LEAVE=t / 'none')
    for play, code in (('refuse', 75), ('killed', 75), ('broken', 2)): planted(f'the guard: {play}', code, [], 'BLOCKED' if code == 75 else 'FAIL', PLAY=play)
    # ask.sh with programs and an OUT whose paths have spaces. Only the search does its work here.
    tools, out = t / 'my tools', new(); tools.mkdir(); out.mkdir()
    def tool(name, text): p = tools / name; p.write_text('#!/bin/bash\n' + text); p.chmod(0o755); return str(p)
    artifacts = [{'reason': 'compiler-artifact', 'target': {'name': n}, 'executable': tool(n, 'for i in $(seq 1846); do echo "SEARCH $i"; done | tr " " "\\t"\n' if n == 'search_gate' else 'exit 3\n')} for n in ('bork', 'flip', 'flip_run', 'search_gate', 'e0', 'replay')]
    (t / 'cargo.json').write_text('\n'.join(map(json.dumps, [*artifacts, {'reason': 'build-script-executed', 'env': [['BORK_RUNTIME_DEBUG_LIB', str(t / 'a lib.a')]]}])))
    tool('cargo', f'cat "{t}/cargo.json"\n')
    r = subprocess.run(['bash', str(h / 'ask.sh'), str(out), str(h), env['D569']], cwd=repo, env={**env, 'PATH': f'{tools}:{env["PATH"]}'}, capture_output=True, text=True)
    check('ask.sh, paths with spaces: the search is done, the others fail', 'JOB search: done' in r.stdout and 'JOB flip: exit 3' in r.stdout and r.returncode == 1, (r.returncode, r.stdout[-500:], r.stderr[-300:]))
sys.exit(failed)
