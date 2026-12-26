"""compare.py [--base-551] BASE NEW OUT.tsv : do two compilers do the same with every program of programs/? BORK_RUNTIME_LIB names the one runtime archive both link. Repo root, under scripts/guarded.sh.
  SAME_CODE               both build it and every section that is loaded is the same, byte for byte (the comparison of ../530/compare.py)
  SAME_REFUSAL            both refuse it with exit 1 and the same words
  EXPECTED_FIX            a program of the active fix manifest: with BASE and with NEW it does exactly what is written there
  EXPECTED_CODEGEN_CHANGE a program of the active codegen-change manifest: both build cleanly, match exact (exit, stdout, stderr), and NEW passes -g BORK_LEASE_AUDIT=1
  FAIL                    anything else, also a manifest program that does something else, or a missing one
  BLOCKED                 a compiler or a program did not finish in time, so nothing was compared
Exit 1 if there is a FAIL or a BLOCKED."""
import collections, concurrent.futures as cf, hashlib, importlib.util, os, subprocess, sys, tempfile
sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
from verdict import verdict
_spec = importlib.util.spec_from_file_location('compare530', HERE+'/../530/compare.py'); same = importlib.util.module_from_spec(_spec); _spec.loader.exec_module(same)
# Historical #551 manifest (when BASE is pre-#551 c99c1a3); against origin/main (0f497d2+) use FIXES_FROM_MAIN.
FIXES_551 = {
    'programs/build/closures/late_typed_parameter_shadows_function.bork': ((100, ''), (12, '')),
    'programs/build/closures/binding_shadows_class_and_generic_function.bork': ((0, '1\n24\n36\n'), (0, '12\n24\n36\n')),
    'programs/build/classes/bare_call_of_a_function_field.bork': ((100, ''), (12, '')),
    'programs/check_fail/closures/call_of_a_parameter_of_unknown_type.bork': ((100, ''), ':11:25: error: type: cannot call `f`: its type is not known here; annotate the binding with a function type\n'),
    'programs/check_fail/closures/call_of_a_number_named_as_a_function.bork': ((100, ''), ':9:12: error: type: binding `f` is not callable (has type i32)\n'),
    # Not about the name: the closure around a call of an `FnMut` field was an `Fn` (#555).
    'programs/check_fail/closures/fnmut_field_to_fn_bound.bork': ((23, ''), ':12:16: error: type: the trait bound `closure#1()->i32: Fn<()->i32>` is not satisfied; the closure is `FnMut` (it assigns to a captured value), which the bound `Fn` does not allow\n'),
}
# Explicit expectation manifest relative to origin/main (0f497d2): every expected diff must be named here; any unlisted diff exits 1.
FIXES_FROM_MAIN = {
    # M3 (#555 A): `CallEntry::Poisoned` stops sema from walking the poisoned desugared `?it.next()` callee,
    # eliminating the cascading `?it` ownership error while keeping both real type errors.
    'programs/check_fail/loops/for_not_iterator.bork': (
        ':5:15: error: ownership: `?it` is not Copy; move it into `WhileLoop` with `move`\n:5:15: error: type: for-loop iterator must be a range or implement `Iterator`\n:5:15: error: type: class `Box` has no method `next`\n',
        ':5:15: error: type: for-loop iterator must be a range or implement `Iterator`\n:5:15: error: type: class `Box` has no method `next`\n',
    ),
}
# Exact P0-4 field-callee temp materialization codegen changes (distinct from runtime bug fixes).
# Each entry requires identical (exit, stdout, stderr) between BASE and NEW plus clean `-g` `BORK_LEASE_AUDIT=1` on NEW.
CODEGEN_CHANGES_FROM_MAIN = {
    'programs/build/adaptive_refs/closure_type_argument_flows.bork': (0, '1\n6\n7\n11\n12\n15\n21\n5\n9\n3\n8\n14\n4\n', '', 'P0-4 field-callee materialization (`ask`, `peer`)'),
    'programs/build/adaptive_refs/inferred_parameter_passed_on.bork': (12, '', '', 'P0-4 field-callee materialization (`main`)'),
    'programs/build/adaptive_refs/promote_of_a_reference.bork': (0, '12\n0\n12\n12\n12\n5\n', '', 'P0-4 field-callee materialization (`main`)'),
    'programs/build/closures/inferred_arena_ref_parameter.bork': (0, '12\n12\n12\n12\n5\n', '', 'P0-4 field-callee materialization (`main`)'),
    'programs/build/iter/vec_ref_elems.bork': (0, '2\n1\n', '', 'P0-4 field-callee materialization (`Iterator@3.next`)'),
}
FIXES = FIXES_FROM_MAIN
CODEGEN_CHANGES = CODEGEN_CHANGES_FROM_MAIN
AUDIT_ZERO_KEYS = ('self_lease_attempts', 'scoped_escape_attempts', 'ledger_mismatch', 'unmatched_release', 'live_mismatch', 'invariant_aborts', 'outstanding', 'unowned_handles')

def ended(state, said):
    """The verdict on what `same.build` gives: `exit N`, or `no program` for an exit 0 that left none."""
    return verdict(int(state.removeprefix('exit ')), said) if state.startswith('exit ') else 'silent'

def outcome(compiler, source):
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        state, said, code = same.build(compiler, source, t+'/p')
        if state == 'timed out': raise TimeoutError
        if code is None: return said.replace(source, '') if ended(state, said) == 'refused' else f'{state}, no refusal: {said[:200]!r}'
        r = subprocess.run([t+'/p'], capture_output=True, text=True, timeout=60, env=same.CLEAN); return r.returncode, r.stdout

def audit_ok(compiler, source, want):
    """Runs `source` built with `-g` under `BORK_LEASE_AUDIT=1` and checks exact (exit, stdout, stderr-non-audit) + zero audit counters."""
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        p = t + '/p_dbg'
        b = subprocess.run([compiler, 'build', '-g', '-o', p, source], capture_output=True, text=True, timeout=120, env=os.environ)
        if b.returncode != 0: return False, f'debug build rc={b.returncode}: {b.stderr[:160]!r}'
        r = subprocess.run([p], capture_output=True, text=True, timeout=60, env={**same.CLEAN, 'BORK_LEASE_AUDIT': '1'})
        lines = r.stderr.splitlines()
        audit_lines = [l for l in lines if l.startswith('BORK_LEASE_AUDIT ordered_leases=')]
        other_err = '\n'.join(l for l in lines if not l.startswith('BORK_LEASE_AUDIT '))
        if (r.returncode, r.stdout, other_err) != want: return False, f'debug run mismatch {(r.returncode, r.stdout, other_err)!r} != {want!r}'
        if len(audit_lines) != 1: return False, f'missing/duplicate audit line: {r.stderr[:200]!r}'
        kv = dict(tok.split('=', 1) for tok in audit_lines[0].split()[1:])
        bad = {k: kv.get(k) for k in AUDIT_ZERO_KEYS if kv.get(k) != '0'}
        return (False, f'audit nonzero: {bad}') if bad else (True, '')

def row(base, new, source):
    try:
        if source in FIXES:
            got = outcome(base, source), outcome(new, source)
            return source, *map(repr, got), 'EXPECTED_FIX' if got == FIXES[source] else f'FAIL: expected {FIXES[source]!r}'
        if source in CODEGEN_CHANGES:
            want_exit, want_out, want_err, reason = CODEGEN_CHANGES[source]
            want = (want_exit, want_out, want_err)
            with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
                pa, pb = t + '/a', t + '/b'
                a = same.build(base, source, pa)
                b = same.build(new, source, pb)
                if 'timed out' in (a[0], b[0]): raise TimeoutError
                if not (a[2] and b[2]): return source, a[0], b[0], f'FAIL: codegen-change build failed {a[1][:80]!r} {b[1][:80]!r}'
                ra = subprocess.run([pa], capture_output=True, text=True, timeout=60, env=same.CLEAN)
                rb = subprocess.run([pb], capture_output=True, text=True, timeout=60, env=same.CLEAN)
            ga, gb = (ra.returncode, ra.stdout, ra.stderr), (rb.returncode, rb.stdout, rb.stderr)
            if ga != want or gb != want:
                return source, repr(ga), repr(gb), f'FAIL: codegen-change output mismatch want={want!r}'
            ok, why = audit_ok(new, source, want)
            return source, repr(ga), repr(gb), f'EXPECTED_CODEGEN_CHANGE: {reason}' if ok else f'FAIL: {why}'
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
    if not (set(FIXES) | set(CODEGEN_CHANGES)) <= set(corpus) or len(corpus) < 820+len(FIXES) or len(set(corpus)) != len(corpus): sys.exit(f'FAIL: a corpus of {len(corpus)}')
    with cf.ThreadPoolExecutor(8) as ex: rows = list(ex.map(lambda f: row(base, new, f), corpus))
    with open(out, 'w') as o: o.write('program\tBASE\tNEW\tresult\n'); o.writelines('\t'.join(r)+'\n' for r in rows)
    count = collections.Counter(r[3].split(':')[0] for r in rows)
    for r in rows:
        if r[3].startswith(('FAIL', 'BLOCKED')): print(*r, sep=' | ')
    sha = lambda p: hashlib.sha256(open(p, 'rb').read()).hexdigest()[:16]
    print(f'runtime {sha(os.environ["BORK_RUNTIME_LIB"])}, BASE {sha(base)}, NEW {sha(new)}; corpus {len(corpus)}: '+', '.join(f'{count[k]} {k}' for k in ('SAME_CODE', 'SAME_REFUSAL', 'EXPECTED_FIX', 'EXPECTED_CODEGEN_CHANGE', 'FAIL', 'BLOCKED')))
    return 1 if count['FAIL'] or count['BLOCKED'] else 0

if __name__ == '__main__':
    args = sys.argv[1:]
    if args and args[0] == '--base-551':
        FIXES = FIXES_551
        CODEGEN_CHANGES = {}
        args = args[1:]
    sys.exit(main(*args[:3]))
