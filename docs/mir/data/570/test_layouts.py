"""test_layouts.py : layouts.py against compilers that go wrong, each in its own way. A few seconds, no Bork compiler. Exit 1 if a mistake is taken for something else, or for nothing."""
import os, pathlib, subprocess, sys, tempfile
HERE = pathlib.Path(__file__).parent; failed = 0
# A compiler that does what FAKE says for the first program (`000000`) and is right about the others, and the control programs.
FAKE = r'''#!/bin/bash
while [ $# -gt 0 ]; do case $1 in -o) out=$2; shift ;; -g) g=1 ;; build) ;; *) in=$1 ;; esac; shift; done
prog() { printf '#!/bin/bash\n%s\n' "$1" > "$out"; chmod +x "$out"; }
audit='echo "BORK_LEASE_AUDIT self_lease_attempts=0 scoped_escape_attempts=0 ledger_mismatch=0 unmatched_release=0 live_mismatch=0 invariant_aborts=0 unowned_handles=0" >&2'
n=$(basename "$in" .bork)
[ "$FAKE" = nothing-runs ] && { echo "error while loading shared libraries: libLLVM.so" >&2; exit 127; }
[ "$FAKE" = no-clang ] && { echo "error: failed to run clang: No such file or directory" >&2; exit 2; }
[ $n = control-wrong ] && { [ "$FAKE" = takes-all ] && { prog 'exit 0'; exit 0; }; echo "$in:1:26: error: type: unknown binding" >&2; exit 1; }
[ "$FAKE" = crowd ] && case $n in 0000??) while :; do :; done ;; esac
if [ $n = 000000 ]; then case $FAKE in
    loader) echo "error while loading shared libraries: libLLVM.so" >&2; exit 127 ;;
    silent) exit 1 ;;
    unread) echo "failed to read $in" >&2; exit 1 ;;
    link) echo "error: clang failed (exit status: 1)" >&2; exit 2 ;;
    link-g) [ -n "$g" ] && { echo "error: clang failed (exit status: 1)" >&2; exit 2; } ;;
    no-file) exit 0 ;;
    refuses) echo "$in:3:1: error: type: no" >&2; exit 1 ;;
    panics) echo "thread 'main' panicked at src/x.rs:1:1:" >&2; echo 'internal compiler error: invalid MIR for `f`' >&2; exit 101 ;;
    signal) kill -SEGV $$ ;;
    works) while :; do :; done ;;
    waits) sleep 60 ;;
    wrong) prog "$audit; exit 8"; exit 0 ;;
    prints) prog "$audit; echo 1; exit 7"; exit 0 ;;
    dies) prog 'kill -SEGV $$'; exit 0 ;;
    dies-g) [ -n "$g" ] && { prog 'kill -ABRT $$'; exit 0; } ;;
    leaks) prog "${audit/ledger_mismatch=0/ledger_mismatch=1}; exit 7"; exit 0 ;;
    no-audit) prog 'exit 7'; exit 0 ;;
esac; fi
prog "$audit; exit 7"
'''
def check(name, ok, said=''):
    global failed; failed |= not ok; print('ok  ' if ok else 'FAIL', name, '' if ok else said)
def layouts(*args, one_cpu=False, **env): return subprocess.run([sys.executable, '-I', str(HERE / 'layouts.py'), *map(str, args)], capture_output=True, text=True, env={**os.environ, **env}, preexec_fn=(lambda: os.sched_setaffinity(0, {sorted(os.sched_getaffinity(0))[os.getppid() % len(os.sched_getaffinity(0))]})) if one_cpu else None)
with tempfile.TemporaryDirectory() as t:
    t = pathlib.Path(t); fake = t / 'bork'; fake.write_text(FAKE); fake.chmod(0o755)
    def ask(kind):
        r = layouts('ask', 'matrix', fake, f'commit-{kind}', t / f'{kind}.tsv', t / kind, 2, FAKE=kind); f = t / f'{kind}.tsv'
        return r, [l.split('\t') for l in f.read_text().split('\n')] if f.exists() else None
    for kind, want in {'right': 'ACCEPTED_CORRECT', 'loader': 'BUILD_ERROR', 'silent': 'BUILD_ERROR', 'unread': 'BUILD_ERROR', 'link': 'BUILD_ERROR', 'link-g': 'BUILD_ERROR', 'no-file': 'BUILD_ERROR', 'refuses': 'REJECTED', 'panics': 'COMPILER_CRASH', 'signal': 'COMPILER_CRASH',
                       'works': 'TIMEOUT', 'waits': 'BUILD_ERROR', 'wrong': 'WRONG_RESULT', 'prints': 'WRONG_RESULT', 'dies': 'RUNTIME_CRASH', 'dies-g': 'RUNTIME_CRASH', 'leaks': 'WRONG_RESULT', 'no-audit': 'WRONG_RESULT'}.items():
        r, rows = ask(kind); check(f'{kind}: {want}', r.returncode == 0 and rows[1][1:3] == ['000000', want] and all(x[2] == 'ACCEPTED_CORRECT' for x in rows[2:65]), (r.returncode, r.stderr[-300:], rows and rows[1]))
    # Four that work, on one processor with eight programs at a time: none of them gets half of it. Asked again alone, each does. One that sleeps does not, however often it is asked.
    for kind, busy in (('crowd', 4), ('waits', 0)):
        r = layouts('ask', 'matrix', fake, 'c', t / f'{kind}-1.tsv', t / f'{kind}-1', 2, one_cpu=True, FAKE=kind, WORKERS='8'); classes = [l.split('\t')[2] for l in (t / f'{kind}-1.tsv').read_text().split('\n')[1:65]]
        check(f'{kind} on one processor: {busy} TIMEOUT', classes == (['TIMEOUT'] * 4 + ['ACCEPTED_CORRECT'] * 60 if busy else ['BUILD_ERROR'] + ['ACCEPTED_CORRECT'] * 63), classes[:6])
    # Nothing works here: no answers at all, and no file that could be read as some.
    for kind in ('nothing-runs', 'no-clang', 'takes-all'): r, rows = ask(kind); check(f'{kind}: BLOCKED', r.returncode == 75 and rows is None and 'BLOCKED: control' in r.stderr, (r.returncode, r.stderr))
    r = layouts('ask', 'matrix', fake, 'x', t / 'right.tsv', t / 'again', 2, FAKE='right'); check('files of an earlier run', r.returncode == 1 and 'there already' in r.stderr, r.stderr)
    def compare(name, a, b, code, words):
        r = layouts('compare', a, b); check(name, r.returncode == code and words in r.stdout + r.stderr, (r.returncode, r.stdout[-300:], r.stderr[-300:]))
    f = lambda k: t / f'{k}.tsv'
    compare('the same answers', f('right'), f('right'), 0, '64 ACCEPTED_CORRECT -> ACCEPTED_CORRECT')
    compare('a hang that is gone', f('works'), f('right'), 0, '1 TIMEOUT -> ACCEPTED_CORRECT')
    for a, b in (('refuses', 'right'), ('refuses', 'refuses'), ('panics', 'right'), ('right', 'refuses'), ('right', 'works'), ('works', 'refuses'), ('works', 'works'), ('panics', 'panics'), ('wrong', 'right'), ('dies', 'right'), ('works', 'wrong'), ('loader', 'right'), ('right', 'loader'), ('loader', 'loader')):
        compare(f'{a} -> {b} is not explained', f(a), f(b), 1, 'NOT EXPLAINED 000000')
    whole = f('right').read_text(); lines = whole.split('\n')
    for name, text in {'cut off': '\n'.join(lines[:40]) + '\n', 'no end of the last line': whole[:-1], 'a row too few': '\n'.join(lines[:5] + lines[6:]), 'a row twice': '\n'.join(lines[:5] + lines[4:5] + lines[6:]), 'a last line of another count': whole.replace('END\t64', 'END\t63'), 'no last line': '\n'.join(lines[:-2]) + '\n', 'no head': '\n'.join(lines[1:]), 'another class': whole.replace('ACCEPTED_CORRECT', 'FINE', 1), 'empty': ''}.items():
        (t / 'odd.tsv').write_text(text); compare(f'a file with {name}', f('right'), t / 'odd.tsv', 1, 'FAIL:')
    (t / 'odd.tsv').write_text(whole.replace('\tmatrix\t', '\twalk\t')); compare('another set of programs', f('right'), t / 'odd.tsv', 1, 'FAIL:')
sys.exit(failed)
