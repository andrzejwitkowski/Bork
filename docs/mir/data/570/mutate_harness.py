"""mutate_harness.py : every check of the harness taken out, one at a time; the test of that file has to go red. No compiler, side by side. Exit 1 if a mistake of the harness is not seen."""
import concurrent.futures as cf, os, pathlib, shutil, subprocess, sys, tempfile
HERE = pathlib.Path(__file__).parent.resolve()
RUN, LAY, LOCK = './test_run.sh', 'test_layouts.py', 'test_lockstep.py'
M = [  # name, test, file, old, new
    ('jobs: a bare wait, no exit codes', RUN, 'jobs.sh', 'wait "${pid[$n]}"; code=$?', 'wait; code=0'),
    ('jobs: rows are not counted', RUN, 'jobs.sh', '        [ "$n" = "${want#*=}" ] || echo "$n rows ${want%%=*}, not ${want#*=}"', '        :'),
    ('jobs: a job out of time is done', RUN, 'jobs.sh', '124) bad=1', '124) :'),
    ('jobs: a job the guard refused is done', RUN, 'jobs.sh', '75|137) blocked=1', '75|137) :'),
    ('jobs: the last line is not looked at', RUN, 'jobs.sh', """    tail -n 1 "$1" | grep -q '^END' || echo "no END"\n""", ''),
    ('run: an old directory is taken', RUN, 'run.sh', 'mkdir "$out" ||', 'mkdir -p "$out" ||'),
    ('complete: a crash of the compiler is an answer', RUN, 'complete.sh', """|| say "corpus: the compiler crashed\"""", '|| :'),
    ('complete: orders are not counted', RUN, 'complete.sh', '|| say "$x: an input without all 22 orders"', '|| :'),
    ('complete: an error of the search is a refusal', RUN, 'complete.sh', '|| say "search: an error that is no refusal of the front end"', '|| :'),
    ('layouts: every exit 1 is a refusal', LAY, 'layouts.py', 'if d.code == 1 and said:', 'if d.code == 1 and (said := said or "x: error: y"):'),
    ('layouts: every exit code is a refusal', LAY, 'layouts.py', "    return 'BUILD_ERROR', d.err\n", "    return 'REJECTED', d.err\n"),
    ('layouts: a panic is a refusal', LAY, 'layouts.py', "'COMPILER_CRASH', next(", "'REJECTED', next("),
    ('layouts: one that waits hangs', LAY, 'layouts.py', 'if d.cpu > limit / 2 else', 'if True else'),
    ('layouts: no control programs', LAY, 'layouts.py', '[0] != answer:', '[0] != answer and False:'),
    ('layouts: no program is one', LAY, 'layouts.py', 'if not exe.exists():', 'if False:'),
    ('layouts: the build with -g is not asked', LAY, 'layouts.py', "for flags, exe in (([], file.with_suffix('.exe')), (['-g'], file.with_suffix('.dbg'))):", "for flags, exe in (([], file.with_suffix('.exe')), ([], file.with_suffix('.dbg'))):"),
    ('layouts: what a program prints is not looked at', LAY, 'layouts.py', 'if (d.code, d.out.split()) != want:', 'if d.code != want[0]:'),
    ('layouts: its exit code is not looked at', LAY, 'layouts.py', 'if (d.code, d.out.split()) != want:', 'if d.out.split() != want[1]:'),
    ('layouts: a signal is a wrong result', LAY, 'layouts.py', 'if d.code < 0 or d.code == 134: return', 'if False: return'),
    ('layouts: the audit is not looked at', LAY, 'layouts.py', "if counted.get(k) != '0']:", "if False]:"),
    ('layouts: no audit is a clean one', LAY, 'layouts.py', "if counted.get(k) != '0']:", "if counted.get(k, '0') != '0']:"),
    ('compare: a refusal by NEW is fine', LAY, 'layouts.py', "if y[2] != 'ACCEPTED_CORRECT' or", "if y[2] not in ('ACCEPTED_CORRECT', 'REJECTED') or"),
    ('compare: any change to accepted is fine', LAY, 'layouts.py', " or x[2] not in ('ACCEPTED_CORRECT', 'TIMEOUT'): bad", ": bad"),
    ('compare: the exit code is always 0', LAY, 'layouts.py', 'sys.exit(bool(bad))', 'sys.exit(0)'),
    ('compare: a file need not be whole', LAY, 'layouts.py', "or rows[-1] != ['END', str(len(rows) - 2)]:", 'or False:'),
    ('compare: the programs are not looked at', LAY, 'layouts.py', 'if [r[1] for r in cases] != want or', 'if'),
    ('lockstep: the limit need not be the reason', LOCK, 'lockstep.py', 'if rank(q, free) < rank(q, now):', 'if False:'),
    ('lockstep: the field need not be the reason', LOCK, 'lockstep.py', 'if rank(q, without) > rank(q, base):', 'if False:'),
    ('lockstep: not known is proven', LOCK, 'lockstep.py', "if free == '?':", "if free == '?' and (free := '11cccC') is None:"),
    ('lockstep: no collapse is needed', LOCK, 'lockstep.py', 'if not collapse.isdigit() or int(collapse) > step:', 'if False:'),
    ('lockstep: a later collapse will do', LOCK, 'lockstep.py', 'if not collapse.isdigit() or int(collapse) > step:', 'if not collapse.isdigit():'),
    ('lockstep: no field need be read', LOCK, 'lockstep.py', "if field != '*' and (not field.isdigit() or int(field) > step):", 'if False:'),
    ('lockstep: one answer of a cell explains all', LOCK, 'lockstep.py', '            if why: bad', '            if len(why) == len(up): bad'),
    ('lockstep: before any Many everything goes', LOCK, 'lockstep.py', 'if x[0] not in lost:', 'if False:'),
    ('lockstep: few sequences reach Many', LOCK, 'lockstep.py', "or h[0] == 'random' and 2 * len(lost) < int(h[1])", ''),
    ('lockstep: a file cut off is read', LOCK, 'lockstep.py', "if end != f'END {len(rows)}':", 'if False:'),
    ('lockstep: steps are not counted', LOCK, 'lockstep.py', 'if len(rows) != int(head[4]) * int(head[5]):', 'if False:'),
    ('lockstep: the steps of a file are in any order', LOCK, 'lockstep.py', 'if len(r) != 10 or r[:2] != [str(k // steps + 1), str(k % steps)] or', 'if len(r) != 10 or'),
    ('lockstep: the two need not take the same steps', LOCK, 'lockstep.py', 'if x != y:', 'if False:'),
    ('lockstep: nor be the same sequences', LOCK, 'lockstep.py', 'if h != g:', 'if False:'),
]
def one(m):
    n, test, file, a, b = m
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        d = pathlib.Path(t, 'h'); shutil.copytree(HERE, d, ignore=shutil.ignore_patterns('*.tsv', '*.gz', '__pycache__')); s = (d / file).read_text()
        if s.count(a) != 1: return n, f'{s.count(a)} PLACES', []
        (d / file).write_text(s.replace(a, b)); r = subprocess.run([test] if test == RUN else [sys.executable, '-I', test], cwd=d, capture_output=True, text=True)
        red = [l[4:].split(':')[0].strip() for l in r.stdout.split('\n') if l.startswith('FAIL')]
        return n, 'caught' if r.returncode == 1 and red else 'MISSED', red or [r.stderr[-200:]]
with cf.ThreadPoolExecutor(8) as pool: done = list(pool.map(one, M))
for n, how, red in done: print(how, n, f'{len(red)}: ' + '; '.join(red[:3]), sep='\t')
bad = [d for d in done if d[1] != 'caught']; print(f'{len(done) - len(bad)} of {len(done)} caught'); sys.exit(bool(bad))
