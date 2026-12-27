"""layouts.py : the 64 layouts of p6_source (T5 of #570), each with what became of it and what it should do. As a job of scripts/guarded.sh.
  layouts.py ask matrix|walk BORK COMMIT OUT.tsv DIR [SECONDS]    asks one compiler. 0: every program has an answer. 75: BLOCKED, the compiler does not work here at all; there is no OUT then.
  layouts.py compare BASE.tsv NEW.tsv                             0: every difference is explained. 1: one is not, or a file is not whole, or a row is no answer about the program.
matrix: the programs as they are (many.py). Their loop does not run (`c0` is false), so the right exit code says little about it.
walk: the same `f` and the same six `if`, with counted loops and conditions that change, for 72 inputs. The oracle is `oracle` below, which shares nothing with the compiler.
A row: CASE, the program, its class, the exit code of the compiler, its seconds of work, the runs (plain, then -g with the lease audit under off, tracing, rc-hybrid), the oracle, what was said.
  TIMEOUT           not done after SECONDS, and at work for half of them    REJECTED     it refused the program, with the place in it
  COMPILER_CRASH    a panic or a signal, a refusal of its own MIR too     BUILD_ERROR  no answer about the program: not started, not linked, not read, or waiting
  RUNTIME_CRASH     the program ended by a signal or an abort             WRONG_RESULT it did what the oracle does not say, did not end, or the lease audit objects
  ACCEPTED_CORRECT  all four runs did what the oracle says
As many programs at a time as there are processors for this process, 8 at the most (WORKERS: another number). One that ran out of time with little work may have waited for the others: it is
asked again, alone and for four times SECONDS, before it is taken for one that waits. The work it has to do for TIMEOUT stays the same."""
import collections, concurrent.futures as cf, hashlib, itertools, os, pathlib, re, signal, subprocess, sys, tempfile, time
sys.path.insert(0, str(pathlib.Path(__file__).parent)); sys.dont_write_bytecode = True
import many
CLASSES = ('TIMEOUT', 'REJECTED', 'COMPILER_CRASH', 'BUILD_ERROR', 'RUNTIME_CRASH', 'WRONG_RESULT', 'ACCEPTED_CORRECT')
POLICIES = ('off', 'tracing', 'rc-hybrid')
# What the audit of a right program counts none of (as in e0.rs of #569).
ZERO = ('self_lease_attempts', 'scoped_escape_attempts', 'ledger_mismatch', 'unmatched_release', 'live_mismatch', 'invariant_aborts', 'unowned_handles')
WAITING = 'waiting, not working'
Done = collections.namedtuple('Done', 'code cpu out err late')

def run(cmd, limit, env=None):
    with tempfile.TemporaryFile() as o, tempfile.TemporaryFile() as e:
        try: p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=o, stderr=e, env={**os.environ, **(env or {})}, start_new_session=True)
        except OSError as x: return Done(127, 0, '', str(x), False)
        end, late = time.monotonic() + limit, False
        while True:
            pid, status, used = os.wait4(p.pid, os.WNOHANG)
            if pid: break
            if time.monotonic() > end:
                late = True; os.killpg(p.pid, signal.SIGKILL); _, status, used = os.wait4(p.pid, 0); break
            time.sleep(0.01)
        p.returncode = os.waitstatus_to_exitcode(status); o.seek(0); e.seek(0)
        return Done(p.returncode, used.ru_utime + used.ru_stime, o.read().decode(errors='replace'), e.read().decode(errors='replace'), late)

def short(text): return re.sub(r'\s+', ' ', text).strip()[:200] or '-'

def compiled(d, file, limit):
    """The class of a compiler that made no program, and why; None if it made one."""
    if d.late: return ('TIMEOUT', 'still working') if d.cpu > limit / 2 else ('BUILD_ERROR', f'{WAITING}: {d.cpu:.1f} s of work in {limit:g}')
    if d.code == 0: return None
    if d.code < 0 or d.code in (101, 134, 139) or 'panicked at' in d.err: return 'COMPILER_CRASH', next((l for l in d.err.split('\n') if 'internal compiler error' in l or 'panicked' in l), d.err)
    # A refusal names the place in the program. An exit code alone may be anything: 127 is a compiler that was never started.
    said = next((l for l in d.err.split('\n') if re.match(re.escape(str(file)) + r':\d+:\d+: error: ', l)), None)
    if d.code == 1 and said: return 'REJECTED', said.split(': error: ', 1)[1]
    return 'BUILD_ERROR', d.err

def ask(bork, file, want, limit, patience=1):
    code, cpu, runs = '-', 0.0, []
    for flags, exe in (([], file.with_suffix('.exe')), (['-g'], file.with_suffix('.dbg'))):
        exe.unlink(missing_ok=True)
        d = run([str(bork), 'build', *flags, '-o', str(exe), str(file)], limit * patience); code, cpu = d.code, max(cpu, d.cpu)
        if why := compiled(d, file, limit): return why[0], code, cpu, '-', ' '.join([*flags, short(why[1])])
        if not exe.exists(): return 'BUILD_ERROR', code, cpu, '-', 'exit 0 and no program'
    for policy in (None, *POLICIES):
        env = {'BORK_ADAPTIVE_GC': policy, 'BORK_ADAPTIVE_GC_EAGER': '0' if policy == 'off' else '1', 'BORK_LEASE_AUDIT': '1'} if policy else {}
        d = run([str(file.with_suffix('.dbg' if policy else '.exe'))], 10, env); runs.append('late' if d.late else str(d.code)); at = f'{policy or "plain"}: '
        if d.late: return 'WRONG_RESULT', code, cpu, ' / '.join(runs), at + 'did not end'
        if d.code < 0 or d.code == 134: return 'RUNTIME_CRASH', code, cpu, ' / '.join(runs), at + short(d.err)
        if (d.code, d.out.split()) != want: return 'WRONG_RESULT', code, cpu, ' / '.join(runs), at + short(f'exit {d.code}, {d.out}')
        counted = dict(re.findall(r'(\w+)=(\d+)', d.err)) if policy else dict.fromkeys(ZERO, '0')
        if bad := [f'{k}={counted.get(k, "missing")}' for k in ZERO if counted.get(k) != '0']: return 'WRONG_RESULT', code, cpu, ' / '.join(runs), at + 'the audit counts ' + ' '.join(bad)
    return 'ACCEPTED_CORRECT', code, cpu, ' / '.join(runs), '-'

# --- walk: the program, and what it should print
INPUTS = [(n, m) for n in (0, 1, 2, 3, 5, 8) for m in range(12)]
def pick(m, i, k): return (m * 31 + i * 17 + k * 7 + 3) * (m + i * 5 + k * 11 + 1) // 5 % 7
def oracle(n, m, taken=None):
    taken = set() if taken is None else taken
    def c(i, k): taken.add((k, pick(m, i, k) < 3)); return pick(m, i, k) < 3
    r0, r1, r2 = 0, 6, 7
    for i in range(n):
        if not c(i, 1):
            if not c(i, 2): r0 = 1
            if not c(i, 3): r1 = r0
        if c(i, 4):
            rounds = pick(m, i, 5) % 3; taken.add((5, rounds))
            if rounds: r0, r1 = 2, 3
            if c(i, 6): r1 = 4
            r2 = r0
        elif c(i, 7): r0 = r1
        else: r1 = 5
    return r0 + 10 * r1 + 100 * r2
def walk(flips):
    c = lambda k: f'pick(m, i, {k}) < 3'
    arenas = ''.join(f'    val a{i}: ArenaRef<N> = N({i})\n' for i in range(8))
    calls = ''.join(f'    println(f({n}, {m}))\n' for n, m in INPUTS)
    return (f'class N {{ id: i32 }}\nfun rest(a: i32, b: i32): i32 {{ return a - a / b * b }}\nfun pick(m: i32, i: i32, k: i32): i32 {{ return rest((m * 31 + i * 17 + k * 7 + 3) * (m + i * 5 + k * 11 + 1) / 5, 7) }}\nfun ask(r: ArenaRef<N>): i32 {{ return if val x = r {{ x.id }} else {{ 0 }} }}\n'
            f'fun f(n: i32, m: i32): i32 {{\n{arenas}    var r0: ArenaRef<N> = None\n    var r1: ArenaRef<N> = None\n    var r2: ArenaRef<N> = None\n    var i = 0\n    var j = 0\n    r0 = a0\n    r1 = a6\n    r2 = a7\n'
            f'    while (i < n) {{\n        j = 0\n{many.p6(flips, c, "j < rest(pick(m, i, 5), 3)", " j = j + 1")}\n        i = i + 1\n    }}\n    return ask(r0) + 10 * ask(r1) + 100 * ask(r2)\n}}\nfun main(): i32 {{\n{calls}    return 0\n}}\n')
def programs(which):
    flips = list(itertools.product((False, True), repeat=6)); name = lambda f: ''.join('01'[x] for x in f)
    if which == 'matrix': return [(name(f), s, (7, [])) for f, (_, s) in zip(flips, many.layouts(), strict=True)]
    taken = set(); want = (0, [str(oracle(n, m, taken)) for n, m in INPUTS])
    assert len(taken) == 15 and len(set(want[1])) >= 20, 'the inputs do not take every branch, both ways, and no, one and two rounds of the inner loop'
    return [(name(f), walk(f), want) for f in flips]

def ask_all(which, bork, commit, out, tmp, limit=15.0):
    bork, out, tmp, limit = pathlib.Path(bork).resolve(), pathlib.Path(out), pathlib.Path(tmp), float(limit)
    if out.exists(): sys.exit(f'FAIL: {out} is there already')
    tmp.mkdir(parents=True)
    def one(name, source, want, patience=1): file = (tmp / f'{name}.bork').resolve(); file.write_text(source); return ask(bork, file, want, limit, patience)
    # Two programs whose answers are known: a compiler that cannot run, link or refuse here says nothing about the others.
    for name, source, want, answer in (('control-right', 'fun main(): i32 { return 7 }\n', (7, []), 'ACCEPTED_CORRECT'), ('control-wrong', 'fun main(): i32 { return x }\n', (0, []), 'REJECTED')):
        if (got := one(name, source, want))[0] != answer: print(f'BLOCKED: {name} is {got[0]}, not {answer}: {got[4]}', file=sys.stderr); sys.exit(75)
    cases = programs(which)
    with cf.ThreadPoolExecutor(int(os.environ.get('WORKERS') or min(8, len(os.sched_getaffinity(0))))) as pool: rows = list(pool.map(lambda c: (c, one(*c)), cases))
    rows = [(c, one(*c, patience=4)) if got[0] == 'BUILD_ERROR' and WAITING in got[4] else (c, got) for c, got in rows]
    lines = [f'HEAD\tlayouts\t{which}\t{commit}\t{hashlib.sha256(bork.read_bytes()).hexdigest()}\t{limit:g}']
    lines += [f'CASE\t{n}\t{cls}\t{code}\t{cpu:.1f}\t{runs}\texit {want[0]}{", " + hashlib.sha256(" ".join(want[1]).encode()).hexdigest()[:12] if want[1] else ""}\t{why}' for (n, _, want), (cls, code, cpu, runs, why) in rows]
    out.write_text('\n'.join(lines) + f'\nEND\t{len(rows)}\n')
    print(which, commit[:7], dict(collections.Counter(r[1][0] for r in rows)))

def load(path):
    text = pathlib.Path(path).read_text(); rows = [l.split('\t') for l in text.split('\n')[:-1]]
    if not text.endswith('\n') or not rows or rows[0][:2] != ['HEAD', 'layouts'] or rows[-1] != ['END', str(len(rows) - 2)]: sys.exit(f'FAIL: {path} is not whole')
    want = [''.join('01'[x] for x in f) for f in itertools.product((False, True), repeat=6)]; cases = rows[1:-1]
    if [r[1] for r in cases] != want or any(r[0] != 'CASE' or len(r) != 8 or r[2] not in CLASSES for r in cases): sys.exit(f'FAIL: {path} has not the 64 programs, one row each')
    return rows[0], cases

def compare(base, new):
    (h, a), (g, b) = load(base), load(new); bad = []
    if (h[2], h[5]) != (g[2], g[5]): sys.exit(f'FAIL: {h[2]} at {h[5]} s against {g[2]} at {g[5]} s')
    moves = collections.Counter()
    for x, y in zip(a, b):
        moves[x[2], y[2]] += 1; way = f'{x[1]}: {x[2]} -> {y[2]}'
        # Every one of these programs is right, so NEW has to take it, also if BASE did not. Why BASE did not has to be known too, and only the hang is: a refusal, a crash or no answer at all is not.
        if y[2] != 'ACCEPTED_CORRECT' or x[2] not in ('ACCEPTED_CORRECT', 'TIMEOUT'): bad.append(f'{way} ({x[7]} | {y[7]})')
    print(f'{h[2]}: {h[3][:7]} (compiler {h[4][:12]}) against {g[3][:7]} (compiler {g[4][:12]})')
    for (x, y), n in sorted(moves.items()): print(f'  {n:3} {x} -> {y}{"  the hang of #570" if (x, y) == ("TIMEOUT", "ACCEPTED_CORRECT") else ""}')
    print(f'  {len(bad)} not explained'); print('\n'.join('  NOT EXPLAINED ' + l for l in bad), end='\n' if bad else ''); sys.exit(bool(bad))

if __name__ == '__main__':
    if sys.argv[1:2] == ['ask'] and len(sys.argv) in (7, 8): ask_all(*sys.argv[2:])
    elif sys.argv[1:2] == ['compare'] and len(sys.argv) == 4: compare(*sys.argv[2:])
    else: sys.exit(__doc__)
