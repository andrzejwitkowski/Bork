"""compare.py BASE NEW OUT.tsv : do two compilers do the same with every program of programs/? BORK_RUNTIME_LIB names the one runtime archive both link. Repo root, under scripts/guarded.sh.
  SAME_CODE     both build it and every section that is loaded is the same, byte for byte (the comparison of ../530/compare.py)
  SAME_REFUSAL  both refuse it with exit 1 and the same words
  EXPECTED_FIX  a program of FIXES: with BASE and with NEW it does exactly what is written there
  FAIL          anything else, also a program of FIXES that does something else, or a missing one
  BLOCKED       a compiler or a program did not finish in time, so nothing was compared
Exit 1 if there is a FAIL or a BLOCKED."""
import collections, concurrent.futures as cf, hashlib, importlib.util, os, subprocess, sys, tempfile
sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
from verdict import verdict
_spec = importlib.util.spec_from_file_location('compare530', HERE+'/../530/compare.py'); same = importlib.util.module_from_spec(_spec); _spec.loader.exec_module(same)
# `(exit code, stdout)` of the program, or the diagnostics after the file name. Every program is new, and BASE makes a program of each that does something else.
FIXES = {
    'programs/build/closures/late_typed_parameter_shadows_function.bork': ((100, ''), (12, '')),
    'programs/build/closures/binding_shadows_class_and_generic_function.bork': ((0, '1\n24\n36\n'), (0, '12\n24\n36\n')),
    'programs/build/classes/bare_call_of_a_function_field.bork': ((100, ''), (12, '')),
    'programs/check_fail/closures/call_of_a_parameter_of_unknown_type.bork': ((100, ''), ':11:25: error: type: cannot call `f`: its type is not known here; annotate the binding with a function type\n'),
    'programs/check_fail/closures/call_of_a_number_named_as_a_function.bork': ((100, ''), ':9:12: error: type: binding `f` is not callable (has type i32)\n'),
    # Not about the name: the closure around a call of an `FnMut` field was an `Fn` (#555).
    'programs/check_fail/closures/fnmut_field_to_fn_bound.bork': ((23, ''), ':12:16: error: type: the trait bound `closure#1()->i32: Fn<()->i32>` is not satisfied; the closure is `FnMut` (it assigns to a captured value), which the bound `Fn` does not allow\n'),
}

def ended(state, said):
    """The verdict on what `same.build` gives: `exit N`, or `no program` for an exit 0 that left none."""
    return verdict(int(state.removeprefix('exit ')), said) if state.startswith('exit ') else 'silent'

def outcome(compiler, source):
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        state, said, code = same.build(compiler, source, t+'/p')
        if state == 'timed out': raise TimeoutError
        if code is None: return said.replace(source, '') if ended(state, said) == 'refused' else f'{state}, no refusal: {said[:200]!r}'
        r = subprocess.run([t+'/p'], capture_output=True, text=True, timeout=60, env=same.CLEAN); return r.returncode, r.stdout

def row(base, new, source):
    try:
        if source in FIXES:
            got = outcome(base, source), outcome(new, source)
            return source, *map(repr, got), 'EXPECTED_FIX' if got == FIXES[source] else f'FAIL: expected {FIXES[source]!r}'
        with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
            # The same output path for both, one after the other: it may be part of the program.
            a = same.build(base, source, t+'/p'); [os.remove(t+'/'+f) for f in os.listdir(t)]; b = same.build(new, source, t+'/p')
        if 'timed out' in (a[0], b[0]): raise TimeoutError
        if a[2] and b[2]: result = 'SAME_CODE' if a == b else 'FAIL: sections '+', '.join(x[0] for x, y in zip(a[2], b[2]) if x != y)+f' {a[1][:120]!r} {b[1][:120]!r}'
        elif a != b: result = f'FAIL: {a[0]} {a[1][:120]!r} and {b[0]} {b[1][:120]!r}'
        # Two compilers that die alike, report an error of their own or stop without a word have refused nothing, and a program of build/ is there to be built.
        elif ended(*a[:2]) != 'refused' or source.startswith('programs/build/'): result = f'FAIL: no refusal: {a[0]} {a[1][:120]!r}'
        else: result = 'SAME_REFUSAL'
        return source, a[0], b[0], result
    except (TimeoutError, subprocess.TimeoutExpired): return source, '', '', 'BLOCKED'

def main(base, new, out):
    corpus = sorted(f for f in subprocess.run(['git', 'ls-files', '-co', '--exclude-standard', 'programs'], capture_output=True, text=True, check=True).stdout.split('\n') if f.endswith('.bork'))
    if not set(FIXES) <= set(corpus) or len(corpus) < 820+len(FIXES) or len(set(corpus)) != len(corpus): sys.exit(f'FAIL: a corpus of {len(corpus)}')
    with cf.ThreadPoolExecutor(8) as ex: rows = list(ex.map(lambda f: row(base, new, f), corpus))
    with open(out, 'w') as o: o.write('program\tBASE\tNEW\tresult\n'); o.writelines('\t'.join(r)+'\n' for r in rows)
    count = collections.Counter(r[3].split(':')[0] for r in rows)
    for r in rows:
        if r[3].startswith(('FAIL', 'BLOCKED')): print(*r, sep=' | ')
    sha = lambda p: hashlib.sha256(open(p, 'rb').read()).hexdigest()[:16]
    print(f'runtime {sha(os.environ["BORK_RUNTIME_LIB"])}, BASE {sha(base)}, NEW {sha(new)}; corpus {len(corpus)}: '+', '.join(f'{count[k]} {k}' for k in ('SAME_CODE', 'SAME_REFUSAL', 'EXPECTED_FIX', 'FAIL', 'BLOCKED')))
    return 1 if count['FAIL'] or count['BLOCKED'] else 0

if __name__ == '__main__': sys.exit(main(*sys.argv[1:4]))
