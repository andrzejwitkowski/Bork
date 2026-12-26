"""search.py BASE NEW OUT.tsv : a local value named like a function, a class or a builtin must give what the same program with another name gives. Every combination of a signature of the
global, a type of the local's parameter, a way to pass the argument and a later use of it: 5544 programs, each with both names and both compilers, in which `main` calls `go` and `go` the local.
  SAME_MIR       NEW gives one MIR for both names, with the call through the value in `go`; so did BASE
  SAME_REFUSAL   NEW refuses both with the same diagnostics; so did BASE
  EXPECTED_FIX   as one of these two with NEW; BASE made a difference between the names
  EXPECTED_FIX_557 a program of known_557.txt fixed by NEW (both names accepted with the call in `go`'s MIR, same MIR) while BASE still fails as listed
  KNOWN_ICE_557    a program of known_557.txt, and the error of #557: with both names from NEW, with the free name from BASE, and with the taken name from BASE too unless the list says that BASE
                 refuses it there. Nothing was decided about the name: this is no pass
  FAIL           anything else: another result with another name, another result than BASE with the free name, an internal error, a signal, an end without a diagnostic, a MIR that does not
                 show the call, a program of known_557.txt that does something else
  BLOCKED        a compiler did not end in time
  NOT_RUN        a planned program without a result
Exit 0 only if every planned program has a result and none is FAIL, BLOCKED or NOT_RUN. Repo root, under scripts/guarded.sh."""
import collections, concurrent.futures as cf, itertools, os, re, subprocess, sys, tempfile
sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
from verdict import verdict
PLANNED = 5544
# The one thing the verifier says: another error beside it would be a new one.
ERROR_557 = re.compile(r'internal compiler error: invalid MIR for `go`:\n  bb1\[1\]: _3 is read after it was moved\nfn go ')
TY = {'i32': '7', 'String': '"abc"', 'Node': 'Node(3)', 'ArenaRef<Node>': 'Node(3)', 'Ref<Node>': 'Node(3)', 'Vec<i32>': 'Vec::<i32>()', '[i32; 2]': '[1, 2]'}
USE = {'i32': 'x', 'String': 'x.length', 'Node': 'x.id', 'ArenaRef<Node>': 'idA(x)', 'Ref<Node>': 'idR(x)', 'Vec<i32>': 'x.len()', '[i32; 2]': 'x[0]'}
HEAD = '''class Node { id: i32 }
fun idA(r: ArenaRef<Node>): i32 { return if val n = r { n.id } else { 0 } }
fun idR(r: Ref<Node>): i32 { return if val n = r { n.id } else { 0 } }
'''

def listed_557():
    """Each listed program with the verdict on BASE and the taken name."""
    with open(HERE+'/known_557.txt') as f: lines = [l.split('\t') for l in f.read().splitlines() if l and not l.startswith('#')]
    return {what: {'': 'ice', 'BASE refuses the taken name': 'refused'}[''.join(note)] for what, *note in lines}

def programs():
    """`(what, the name that is taken, text)`, with `@` for the name of the local."""
    shapes = [(t, m) for t in TY for m in ('', '&', '&rw ')]
    glob = {f'fun {m}{t}': ('f', f'fun f(a: {m}{t}): i32 {{ return 100 }}\n') for t, m in shapes}
    glob.update({f'class {t}': ('P', f'class P {{ a: {t} }}\n') for t in TY})
    glob.update({b: (b, '') for b in ('print', 'strongCount', 'stringFromUtf8', 'concat')})
    glob['generic'] = ('f', 'fun f<T>(a: T): i32 { return 100 }\n')
    for (g, (name, text)), (t, m), how, later in itertools.product(glob.items(), shapes, ('', 'move ', '&', '&rw '), (0, 1)):
        yield f'{g} | ({m}{t}) | @({how}x) | {"used later" if later else "not used"}', name, HEAD+text+f'fun go(@: ({m}{t}) -> i32): i32 {{\n    var x: {t} = {TY[t]}\n    val n = @({how}x)\n    return n{" + "+USE[t] if later else ""}\n}}\nfun main(): i32 {{ return go({{ a -> 1 }}) }}\n'

def run(compiler, text, name, timeout):
    """`(verdict, what it said with `@` for the name)`"""
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        with open(p := t+'/p.bork', 'w') as f: f.write(text.replace('@', name))
        try: r = subprocess.run([compiler, 'build', '--emit-mir', p], capture_output=True, text=True, errors='replace', timeout=timeout)
        except subprocess.TimeoutExpired: return 'blocked', ''
    said = re.sub(r"thread '[^']*' \(\d+\)|0x[0-9a-f]+", '', (r.stdout+r.stderr).replace(p, 'p'))
    return verdict(r.returncode, r.stdout+r.stderr), re.sub(rf'\b{name}\b', '@', said)

def shows_the_call(mir):
    go = re.search(r'^fn go \(.*?(?=^fn |\Z)', mir, re.M | re.S)
    return bool(go) and 'call_closure ' in go[0]

def judge(what, base, new, known):
    """`base` and `new` are the outcomes with the taken and with the free name."""
    outcomes = [*base, *new]
    if any(v == 'blocked' for v, _ in outcomes): return 'BLOCKED', 'a compiler did not end in time'
    if what in known:
        # Post-#551 bases (e.g. origin/main 0f497d2) hit ERROR_557 on both names for the 9 entries c99c1a3 refused.
        base_ok = (
            (all(v == 'ice' and ERROR_557.search(s) for v, s in base[known[what] == 'refused':]) and base[0][0] == known[what])
            or all(v == 'ice' and ERROR_557.search(s) for v, s in base)
        )
        if base_ok and new[0] == new[1] and new[0][0] == 'accepted' and all(shows_the_call(s) for _, s in new):
            return 'EXPECTED_FIX_557', ''
        same = all(v == 'ice' and ERROR_557.search(said) for v, said in outcomes[known[what] == 'refused':]) and base[0][0] == known[what]
        return ('KNOWN_ICE_557', '') if same else ('FAIL', 'listed for #557, but it ends in another way: '+' / '.join(v for v, _ in outcomes))
    for who, (v, said) in zip(('taken', 'free'), new):
        if v not in ('accepted', 'refused'): return 'FAIL', f'{v} with the {who} name: {said.strip()[:200]!r}'
    if new[0] != new[1]: return 'FAIL', f'another name, another result: {new[0][0]} {new[0][1].strip()[:150]!r} and {new[1][0]} {new[1][1].strip()[:150]!r}'
    if new[1] != base[1]: return 'FAIL', f'with the free name BASE gives {base[1][0]} {base[1][1].strip()[:150]!r}, NEW {new[1][0]} {new[1][1].strip()[:150]!r}'
    if new[0][0] == 'accepted' and not all(shows_the_call(said) for _, said in new): return 'FAIL', 'the MIR of `go` does not show the call'
    if base[0] != base[1]: return 'EXPECTED_FIX', f'{new[0][0]}, BASE: {base[0][0]} {base[0][1].strip()[:100]!r}'
    return ('SAME_MIR' if new[0][0] == 'accepted' else 'SAME_REFUSAL'), ''

def search(base, new, planned, known, timeout=60, workers=10):
    """A row `(what, status, why)` for every planned program, in their order."""
    def one(p):
        what, name, text = p
        # The names have one length, so lines and columns agree.
        results = [[run(c, text, n, timeout) for n in (name, 'q'*len(name))] for c in (base, new)]
        return judge(what, *results, known)
    with cf.ThreadPoolExecutor(workers) as ex: jobs = {p[0]: ex.submit(one, p) for p in planned}
    rows = []
    for what, job in jobs.items():
        try: rows.append((what, *job.result()))
        except Exception as e: rows.append((what, 'NOT_RUN', repr(e)[:200]))
    return rows

def report(rows, planned, known, expected):
    """The lines to print and the exit code."""
    count, lines = collections.Counter(status for _, status, _ in rows), []
    lines += [' | '.join(r) for r in rows if r[1] in ('FAIL', 'BLOCKED', 'NOT_RUN')][:50]
    names = [p[0] for p in planned]
    wrong = []
    if len(names) != expected or len(set(names)) != len(names): wrong.append(f'{len(set(names))} different programs are planned, not {expected}')
    if [r[0] for r in rows] != names: wrong.append(f'{len(set(names)-{r[0] for r in rows})} planned programs have no row')
    if set(known)-set(names): wrong.append(f'{len(set(known)-set(names))} programs of known_557.txt are not planned')
    lines += ['FAIL: '+w for w in wrong]
    decided = sum(count[s] for s in ('SAME_MIR', 'SAME_REFUSAL', 'EXPECTED_FIX', 'EXPECTED_FIX_557')); compared = decided+count['KNOWN_ICE_557']+count['FAIL']
    lines.append(', '.join(f'{count[s]} {s}' for s in ('SAME_MIR', 'SAME_REFUSAL', 'EXPECTED_FIX', 'EXPECTED_FIX_557', 'KNOWN_ICE_557', 'FAIL', 'BLOCKED', 'NOT_RUN')))
    lines.append(f'{expected} planned, {compared} compared, {decided} decided and right')
    return lines, 1 if wrong or decided+count['KNOWN_ICE_557'] != expected else 0

if __name__ == '__main__':
    base, new, out = sys.argv[1:4]
    planned = list(programs()); known = listed_557()
    rows = search(base, new, planned, known)
    with open(out, 'w') as o: o.write('program\tstatus\twhy\n'); o.writelines('\t'.join(x.replace('\t', ' ') for x in r)+'\n' for r in rows)
    lines, code = report(rows, planned, known, PLANNED); print('\n'.join(lines)); sys.exit(code)
