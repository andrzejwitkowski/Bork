"""python3 docs/mir/data/551/test_search.py : what search.py and compare.py make of compilers that lie, die or hang. The compilers are shell scripts, so this takes a second and needs no build."""
import hashlib, os, re, sys, tempfile, unittest
sys.dont_write_bytecode = True; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compare, fnonce, search

MIR = 'fn main (parent=false) {\n    _1 = call go(copy _0) -> bb1\n}\nfn go (parent=true) {\n    _2 = call_closure copy _1(copy _0) -> bb1\n}'
REFUSE = 'echo "$file:3:5: error: type: binding \\`$name\\` is not callable (has type i32)" >&2; exit 1'
ICE_557 = 'echo "thread \'main\' (12) panicked at src/mir/safepoint.rs:232:9:" >&2; echo "internal compiler error: invalid MIR for \\`go\\`:" >&2; echo "  bb1[1]: _3 is read after it was moved" >&2; echo "fn go (parent=true) {" >&2; exit 101'
OTHER_ICE = 'echo "thread \'main\' (12) panicked at src/mono.rs:1:1: internal compiler error: something else" >&2; exit 101'
SHOW = f"echo '{MIR}'"

class Compilers(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')); self.addCleanup(self.dir.cleanup)

    def compiler(self, body, **by_name):
        """A script that does `body`, or what `by_name` has for the name of the local in the program."""
        path = f'{self.dir.name}/c{len(os.listdir(self.dir.name))}'
        cases = ''.join(f'  {name}) {what} ;;\n' for name, what in by_name.items())
        with open(path, 'w') as f: f.write(f'#!/bin/bash\nfor file in "$@"; do :; done\nname=$(sed -n "s/^local //p" "$file")\ncase "$name" in\n{cases}  *) {body} ;;\nesac\n')
        os.chmod(path, 0o755); return path

    def search(self, base, new, known=(), planned=(('one', 'f', 'local @\n'),), expected=None, timeout=20):
        known = known if isinstance(known, dict) else dict.fromkeys(known, 'ice'); rows = search.search(base, new, list(planned), known, timeout)
        lines, code = search.report(rows, list(planned), known, len(planned) if expected is None else expected)
        return [r[1] for r in rows], code, '\n'.join(lines)

    def both(self, body, **kw): c = self.compiler(body); return self.search(c, c, **kw)

    def test_a_right_run(self):
        self.assertEqual(self.both(SHOW)[:2], (['SAME_MIR'], 0))
        self.assertEqual(self.both(REFUSE)[:2], (['SAME_REFUSAL'], 0))
        planned = [(str(i), 'f', 'local @\n') for i in range(20)]
        self.assertEqual(self.both(SHOW, planned=planned)[:2], (['SAME_MIR']*20, 0))

    def test_a_fix_is_no_failure(self):
        base = self.compiler(SHOW, f='echo "p:1:1: error: type: wrong" >&2; exit 1')
        status, code, said = self.search(base, self.compiler(SHOW))
        self.assertEqual((status, code), (['EXPECTED_FIX'], 0)); self.assertIn('1 EXPECTED_FIX', said)

    def test_both_killed(self): self.assertEqual(self.both('kill -9 $$')[:2], (['FAIL'], 1))
    def test_the_same_panic_twice(self): self.assertEqual(self.both(OTHER_ICE)[:2], (['FAIL'], 1))
    def test_an_internal_error_with_exit_1(self): self.assertEqual(self.both('echo "p: error: codegen: internal error: invalid MIR for \\`go\\`" >&2; exit 1')[:2], (['FAIL'], 1))
    def test_the_error_of_557_in_a_program_that_is_not_listed(self): self.assertEqual(self.both(ICE_557)[:2], (['FAIL'], 1))
    def test_no_diagnostic(self):
        self.assertEqual(self.both('exit 1')[:2], (['FAIL'], 1))
        self.assertEqual(self.both('echo something >&2; exit 1')[:2], (['FAIL'], 1))
        self.assertEqual(self.both('echo "p:1:1: error: type: x" >&2; exit 2')[:2], (['FAIL'], 1))

    def test_a_mir_without_the_call(self):
        self.assertEqual(self.both('echo "fn main () {"; echo "}"')[:2], (['FAIL'], 1))
        # The call is there, but in another function.
        self.assertEqual(self.both('echo "fn go () {"; echo "}"; echo "fn main () {"; echo "  _2 = call_closure copy _1()"; echo "}"')[:2], (['FAIL'], 1))
        self.assertEqual(self.both('true')[:2], (['FAIL'], 1))

    def test_a_time_out(self):
        status, code, said = self.both('sleep 20', timeout=0.3)
        self.assertEqual((status, code), (['BLOCKED'], 1)); self.assertIn('0 compared', said)

    def test_another_result_with_another_name(self):
        good = self.compiler(SHOW)
        self.assertEqual(self.search(good, self.compiler(SHOW, f=SHOW.replace('_1(copy _0)', '_1(move _0)')))[:2], (['FAIL'], 1))
        self.assertEqual(self.search(good, self.compiler(SHOW, f=REFUSE))[:2], (['FAIL'], 1))

    def test_another_result_than_base(self):
        self.assertEqual(self.search(self.compiler(SHOW), self.compiler(REFUSE))[:2], (['FAIL'], 1))

    def test_programs_are_missing(self):
        status, code, said = self.both(SHOW, expected=2)
        self.assertEqual(code, 1); self.assertIn('1 different programs are planned, not 2', said)
        planned = [(n, 'f', 'local @\n') for n in 'ab']; rows = search.search(*[self.compiler(SHOW)]*2, planned, set())
        self.assertEqual(search.report(rows[:1], planned, set(), 2)[1], 1)
        self.assertEqual(search.report(rows, planned, set(), 2)[1], 0)
        # A row twice does not stand for the one that is missing.
        self.assertEqual(search.report([rows[0]]*2, planned, set(), 2)[1], 1)
        self.assertEqual(self.search('/nowhere/bork', '/nowhere/bork')[:2], (['NOT_RUN'], 1))

    def test_the_listed_programs_of_557(self):
        status, code, said = self.both(ICE_557, known=['one'])
        self.assertEqual((status, code), (['KNOWN_ICE_557'], 0)); self.assertIn('1 compared, 0 decided', said)
        self.assertEqual(self.both(OTHER_ICE, known=['one'])[:2], (['FAIL'], 1))
        # A second error beside the known one.
        self.assertEqual(self.both(ICE_557.replace('echo "fn go', 'echo "  bb2[0]: _4 is read after it was moved" >&2; echo "fn go'), known=['one'])[:2], (['FAIL'], 1))
        self.assertEqual(self.both(SHOW, known=['one'])[:2], (['FAIL'], 1))
        self.assertEqual(self.both('kill -9 $$', known=['one'])[:2], (['FAIL'], 1))
        self.assertEqual(self.both(SHOW, known=['not planned'])[1], 1)
        # New only: BASE is right with the free name.
        self.assertEqual(self.search(self.compiler(SHOW), self.compiler(ICE_557), known=['one'])[:2], (['FAIL'], 1))

    def test_base_and_the_taken_name_of_a_listed_program(self):
        new, refuses, another = self.compiler(ICE_557), self.compiler(ICE_557, f=REFUSE), self.compiler(ICE_557, f=OTHER_ICE)
        self.assertEqual(self.search(another, new, known=['one'])[:2], (['FAIL'], 1))
        self.assertEqual(self.search(refuses, new, known=['one'])[:2], (['FAIL'], 1))
        self.assertEqual(self.search(refuses, new, known={'one': 'refused'})[:2], (['KNOWN_ICE_557'], 0))
        self.assertEqual(self.search(new, new, known={'one': 'refused'})[:2], (['FAIL'], 1))
        self.assertEqual(self.search(another, new, known={'one': 'refused'})[:2], (['FAIL'], 1))

    def test_a_fixed_program_of_557(self):
        ice, good, refuses, other = self.compiler(ICE_557), self.compiler(SHOW), self.compiler(REFUSE), self.compiler(OTHER_ICE)
        ice_ref = self.compiler(ICE_557, f=REFUSE)
        diff = self.compiler(SHOW, f=SHOW.replace('_1(copy _0)', '_1(move _0)'))
        no_call = self.compiler('echo "fn go () {"; echo "}"')
        status, code, said = self.search(ice, good, known={'one': 'ice'})
        self.assertEqual((status, code), (['EXPECTED_FIX_557'], 0)); self.assertIn('1 EXPECTED_FIX_557', said)
        self.assertEqual(self.search(ice_ref, good, known={'one': 'refused'})[:2], (['EXPECTED_FIX_557'], 0))
        self.assertEqual(self.search(ice, good, known={'one': 'refused'})[:2], (['EXPECTED_FIX_557'], 0))
        # Strict: refusal, divergent names, missing call_closure, wrong BASE error, or unlisted program all FAIL.
        self.assertEqual(self.search(ice_ref, good, known={'one': 'ice'})[:2], (['FAIL'], 1))
        self.assertEqual(self.search(ice, refuses, known={'one': 'ice'})[:2], (['FAIL'], 1))
        self.assertEqual(self.search(ice, diff, known={'one': 'ice'})[:2], (['FAIL'], 1))
        self.assertEqual(self.search(ice, no_call, known={'one': 'ice'})[:2], (['FAIL'], 1))
        self.assertEqual(self.search(other, good, known={'one': 'ice'})[:2], (['FAIL'], 1))
        self.assertEqual(self.search(ice, good)[:2], (['FAIL'], 1))

    def test_an_internal_error_with_exit_0(self):
        self.assertEqual(self.both(SHOW+'; echo "internal compiler error: x" >&2; exit 0')[:2], (['FAIL'], 1))

    def test_a_new_error_does_not_take_the_place_of_a_listed_one(self):
        # `g` stops with the error of #557, `f`, the listed one, does not any more: as many errors as before.
        planned = [('old', 'f', 'local @\n'), ('new', 'gg', 'local @\n')]
        c = self.compiler(SHOW, gg=ICE_557, qq=ICE_557)
        self.assertEqual(self.search(c, c, known=['old'], planned=planned)[:2], (['FAIL', 'FAIL'], 1))

    def test_the_list_and_the_plan(self):
        planned = [p[0] for p in search.programs()]
        known = search.listed_557()
        self.assertEqual((len(planned), len(set(planned))), (search.PLANNED,)*2)
        self.assertEqual((len(known), len(set(known)-set(planned))), (31, 0))
        self.assertEqual(sorted(known.values()), ['ice']*22+['refused']*9)

    def test_what_an_fn_once_program_is(self):
        ran, other, no = ('accepted', 6), ('accepted', 60), ('refused', 'p:1:1: error: type: x'); known = {'listed'}
        for name, contract, base, new, status in (
            ('p', 'once', ran, ran, 'RIGHT'), ('p', 'once', no, no, 'REFUSED'), ('p', 'once', ran, no, 'LOST'), ('p', 'many', ran, no, 'REFUSED_NOW'), ('p', 'promise', ran, no, 'REFUSED_NOW'),
            ('listed', 'many', ran, ran, 'KNOWN_555'),
            ('p', 'many', ran, ran, 'FAIL'), ('p', 'promise', ran, ran, 'FAIL'),  # a mistake that nobody has written down
            ('listed', 'many', ran, no, 'FAIL'), ('listed', 'many', no, no, 'FAIL'),  # it is gone, so it goes from the list
            ('p', 'many', no, ran, 'FAIL'), ('p', 'once', no, ran, 'FAIL'), ('listed', 'many', no, ran, 'FAIL'),  # a new way
            ('p', 'once', ran, other, 'FAIL'), ('listed', 'many', ran, other, 'FAIL'), ('p', None, ran, other, 'FAIL'),
            ('p', 'once', ran, ('crash', ''), 'FAIL'), ('p', 'many', no, ('ice', ''), 'FAIL'), ('p', 'many', no, ('silent', ''), 'FAIL'), ('p', 'many', ran, ('refused', 'internal error: x'), 'FAIL'), ('p', 'many', ran, ('refused', 'internal compiler error: x'), 'FAIL'), ('p', 'many', ran, ('refused', 'thread panicked at x'), 'FAIL'),
        ): self.assertEqual(fnonce.judge(name, contract, base, new, known)[0], status, (name, contract, base, new))
        planned = {p[0]: p[1] for p in fnonce.programs()}; listed = fnonce.listed()
        # M3 (#555 A) left 27 of 172, the audit for M4 found 50 more ways, and M4 closed them all: nothing may come back here.
        self.assertEqual((len(planned), listed), (896, set()))

    def test_a_program_that_is_refused_on_purpose(self):
        ran, take = ('accepted', 6), 'cannot take an `FnOnce` out of field `o`'
        no = lambda *said: ('refused', ''.join(f'p:1:1: error: {s}\n' for s in said)); right = no(f'type: {take}: nothing proves it')
        for name, contract, base, new, status in (
            ('d3', 'once', ran, right, 'REFUSED_D3'), ('d3', 'once', ran, no(f'type: {take}: x', f'type: {take}: y'), 'REFUSED_D3'),
            ('d3', 'once', ran, ran, 'FAIL'), ('d3', 'once', right, right, 'FAIL'),
            ('d3', 'once', ran, no('type: x'), 'FAIL'), ('d3', 'once', ran, no(f'type: {take}: x', 'type: y'), 'FAIL'), ('d3', 'once', ran, no('type: cannot take an `FnOnce` out of field `p`: x'), 'FAIL'),
            ('d3', 'once', ran, ('refused', f'p: error: codegen: internal error: {take}'), 'FAIL'), ('d3', 'once', ran, ('ice', take), 'FAIL'), ('d3', 'once', ran, ('crash', take), 'FAIL'),
            ('d3', 'once', ran, ('timeout', ''), 'FAIL'), ('d3', 'once', ran, ('silent', take), 'FAIL'), ('p', 'once', ran, right, 'LOST'),
            # A program of the ledger is gone only with the same error; for any other program any refusal will do.
            ('m4', 'many', ran, right, 'REFUSED_NOW'), ('m4', 'many', ran, no('type: x'), 'FAIL'), ('m4', 'many', no('codegen: internal error: x'), no('codegen: internal error: x'), 'FAIL'), ('p', 'many', ran, no('type: x'), 'REFUSED_NOW'),
        ): self.assertEqual(fnonce.judge(name, contract, base, new, set(), {'m4': 't'}, {'d3': take})[0], status, (name, base, new))
        # An `Fn` or an `FnMut` in the field: only what puts it into an `FnOnce` field may be refused now, and for that alone.
        put, w = 'Fn field of a local | in an FnOnce field, twice', no('type: cannot take an `FnOnce` out of field `w`: x')
        for name, base, new, status in ((put, ran, w, 'REFUSED_NOW'), (put, ran, right, 'FAIL'), (put, ran, no('type: x'), 'FAIL'), (put, w, ran, 'FAIL'), ('Fn field of a local | twice', ran, w, 'FAIL'), ('Fn field of a local | twice', right, ran, 'FAIL')):
            self.assertEqual(fnonce.judge(name, None, base, new, set())[0], status, (name, base, new))
        self.assertEqual(fnonce.outcome(self.compiler('sleep 20'), 'local f\n', 0.3), ('timeout', ''))

    def test_how_the_compiler_ends_is_not_lost(self):
        """What fnonce.py makes of a compiler that does this, from the process to the judgement: only a refusal is one, for a program that has to be refused."""
        take = 'cannot take an `FnOnce` out of field `o`'; right = f'echo "p:1:1: error: type: {take}: nothing proves it" >&2; exit 1'.replace('`', '\\`')
        ices = {'exit 1': f'echo "p: error: codegen: internal error: invalid MIR" >&2; exit 1', 'compiler error': 'echo "internal compiler error: invalid MIR" >&2; exit 1', 'compiler error, 101': 'echo "internal compiler error: x" >&2; exit 101',
                'panic': 'echo "thread \'main\' panicked at src/mono.rs:1:1:" >&2; exit 1', 'panic, 101': 'echo "thread \'main\' panicked at src/mono.rs:1:1:" >&2; exit 101'}
        # The words that are asked for do not help a compiler that dies, whatever it says beside them.
        ices |= {f'{what}, with the error': right.replace('exit 1', end) for what, end in list(ices.items())}
        ends = {**{what: ('ice', body) for what, body in ices.items()}, 'refusal': ('refused', right), 'another error beside it': ('refused', right.replace('exit 1', 'echo "p:2:1: error: type: x" >&2; exit 1')),
                'another error': ('refused', 'echo "p:1:1: error: type: x" >&2; exit 1'), 'killed': ('crash', 'kill -9 $$'), 'killed, with the error': ('crash', right.replace('exit 1', 'kill -9 $$')), 'time out': ('timeout', 'sleep 20'),
                'nothing said': ('silent', 'exit 1'), 'another exit code': ('silent', right.replace('exit 1', 'exit 2'))}
        ran = ('accepted', 6)
        for what, (raw, body) in ends.items():
            got = fnonce.outcome(self.compiler(body), 'local f\n', 1); self.assertEqual(got[0], raw, what)
            for name, contract, fine in (('d3', 'once', 'REFUSED_D3'), ('m4', 'many', 'REFUSED_NOW')):
                self.assertEqual(fnonce.judge(name, contract, ran, got, set(), {'m4': 't'}, {'d3': take})[0], fine if what == 'refusal' else 'FAIL', (name, what))
        # `!!` and `?:` (w7_*) ended in an internal error of BASE, which is written in the ledger. That is no refusal of NEW, and of no other program.
        ice, no = (fnonce.outcome(self.compiler(b), 'local f\n') for b in (ices['exit 1'], right))
        for name, base, new, status in (('w7', ice, no, 'REFUSED'), ('w7', ice, ice, 'FAIL'), ('w7', no, ice, 'FAIL'), ('m4', ice, no, 'FAIL'), ('p', ice, no, 'FAIL'), ('p', ice, ice, 'FAIL')):
            self.assertEqual(fnonce.judge(name, 'many', base, new, set(), {'m4': 't', 'w7': 't'}, {}, {'w7'})[0], status, (name, base[0], new[0]))
        self.assertEqual(sorted(n.split(' ')[0] for n in fnonce.dies_in_base()), sorted(t for t in fnonce.ledger().values() if t.startswith('w7_')))

    def test_the_list_of_what_is_refused_on_purpose_is_frozen(self):
        d3, planned = fnonce.refused_d3(), {p[0]: p[1] for p in fnonce.programs()}
        self.assertEqual((len(d3), {planned[n] for n in d3}, set(d3) & fnonce.listed()), (81, {'once'}, set()))
        with open(fnonce.HERE+'/refused_d3.txt', 'rb') as f: self.assertEqual(hashlib.sha256(f.read()).hexdigest(), 'f42971c81004a5d063c848959efda16879d64867b94c3e6ee8f60246e6b6bce7')

    def test_a_program_that_is_accepted_now(self):
        why = ('refused', 'p:1:1: error: type: calling `p` is not supported yet: its inferred type is an `FnOnce`, which a call uses up; annotate\n'); ran, other, no = ('accepted', 6), ('accepted', 60), ('refused', 'p:1:1: error: type: x')
        for name, contract, base, new, status in (
            ('m6', 'once', why, ran, 'ACCEPTED_M6'), ('m6', 'once', why, other, 'FAIL'), ('m6', 'many', why, ran, 'FAIL'), ('m6', 'once', no, ran, 'FAIL'), ('m6', 'once', why, why, 'FAIL'), ('m6', 'once', ran, ran, 'FAIL'),
            ('m6', 'once', why, ('ice', ''), 'FAIL'), ('p', 'once', why, ran, 'FAIL'), ('p', 'many', why, ran, 'FAIL'),
        ): self.assertEqual(fnonce.judge(name, contract, base, new, set(), m6={'m6': 6})[0], status, (name, contract, base, new))
        m6, planned = fnonce.accepted_m6(), {p[0]: p[1] for p in fnonce.programs()}
        self.assertEqual((len(m6), {planned[n] for n in m6}), (7, {'once'}))
        with open(fnonce.HERE+'/accepted_m6.txt', 'rb') as f: self.assertEqual(hashlib.sha256(f.read()).hexdigest(), '72d0008d04391b9111e32953264061026884ee44d285dfee90ea5b4599d8607c')

    def test_what_leaves_the_list_has_a_test(self):
        """Every program for M4 has a test of its own, which reads the program that is planned here. Whether the tests pass is for cargo to say."""
        ledger, texts = fnonce.ledger(), {p[0]: p[2] for p in fnonce.programs()}
        self.assertEqual((len(ledger), len(set(ledger.values())), fnonce.listed()-set(ledger)), (83, 83, set()))
        with open(fnonce.HERE+'/../../../../tests/fnonce_fields.rs') as f: tests = set(re.findall(r'^    (\w+),$', f.read(), re.M))
        self.assertEqual(set(ledger.values())-tests, set())
        for name, test in ledger.items():
            with open(f'{fnonce.ROUTES}/{test}.bork') as f: self.assertEqual(f.read().split('\n', 1)[1], texts[name] if not name.endswith('| route') else texts[name].split('\n', 1)[1], name)

    def test_the_corpus_takes_no_dead_compiler_for_a_refusal(self):
        os.environ.setdefault('BORK_RUNTIME_LIB', '/dev/null')
        for body, status in ((REFUSE, 'SAME_REFUSAL'), ('kill -9 $$', 'FAIL'), (OTHER_ICE, 'FAIL'), ('echo "p: error: codegen: internal error: x" >&2; exit 1', 'FAIL'), ('exit 1', 'FAIL')):
            c = self.compiler(body); source = self.dir.name+'/p.bork'
            with open(source, 'w') as f: f.write('local f\n')
            self.assertEqual(compare.row(c, c, source)[3].split(':')[0], status, body)

    def test_an_expected_fix_of_the_corpus_ends_as_a_refusal(self):
        os.environ.setdefault('BORK_RUNTIME_LIB', '/dev/null')
        source = self.dir.name+'/p.bork'
        with open(source, 'w') as f: f.write('local f\n')
        said = ":3:5: error: type: binding `f` is not callable (has type i32)\n"; compare.FIXES[source] = (said, said); self.addCleanup(compare.FIXES.pop, source)
        for end, status in (('exit 1', 'EXPECTED_FIX'), ('exit 2', 'FAIL'), ('kill -9 $$', 'FAIL')):
            c = self.compiler(REFUSE.replace('exit 1', end)); self.assertEqual(compare.row(c, c, source)[3].split(':')[0], status, end)

    def test_an_expected_codegen_change_requires_exact_output_and_clean_audit(self):
        import shlex, unittest.mock
        source = self.dir.name+'/cg.bork'
        with open(source, 'w') as f: f.write('local f\n')
        good_bin = self.dir.name+'/good_bin'
        with open(good_bin, 'w') as f: f.write('#!/bin/bash\necho hi\nif [ "${BORK_LEASE_AUDIT:-0}" = "1" ]; then echo "BORK_LEASE_AUDIT ordered_leases=0 adaptive_backward_leases=0 hidden_backward_leases=0 external_leases=0 observation_pins=0 self_lease_attempts=0 scoped_escape_attempts=0 ledger_mismatch=0 unmatched_release=0 live_mismatch=0 invariant_aborts=0 outstanding=0 unowned_handles=0" >&2; fi\nexit 0\n')
        os.chmod(good_bin, 0o755)
        bad_audit_bin = self.dir.name+'/bad_audit_bin'
        with open(bad_audit_bin, 'w') as f: f.write('#!/bin/bash\necho hi\nif [ "${BORK_LEASE_AUDIT:-0}" = "1" ]; then echo "BORK_LEASE_AUDIT ordered_leases=0 adaptive_backward_leases=0 hidden_backward_leases=0 external_leases=0 observation_pins=0 self_lease_attempts=0 scoped_escape_attempts=0 ledger_mismatch=0 unmatched_release=0 live_mismatch=0 invariant_aborts=0 outstanding=1 unowned_handles=0" >&2; fi\nexit 0\n')
        os.chmod(bad_audit_bin, 0o755)
        mk = lambda target: self.dir.name+f'/cg_{os.path.basename(target)}'
        for target in (good_bin, bad_audit_bin):
            p = mk(target)
            with open(p, 'w') as f: f.write(f'#!/bin/bash\nout=""\nwhile [ $# -gt 0 ]; do if [ "$1" = "-o" ]; then out="$2"; shift 2; else shift; fi; done\ncp {shlex.quote(target)} "$out" || exit $?\n')
            os.chmod(p, 0o755)
        def fake_build(compiler, src, out):
            import subprocess
            subprocess.run([compiler, '-o', out, src], check=True)
            return ('exit 0', '', [('text', b'fake')])
        compare.CODEGEN_CHANGES[source] = (0, 'hi\n', '', 'P0-4 test'); self.addCleanup(compare.CODEGEN_CHANGES.pop, source)
        with unittest.mock.patch.object(compare.same, 'build', side_effect=fake_build):
            self.assertEqual(compare.row(mk(good_bin), mk(good_bin), source)[3].split(':')[0], 'EXPECTED_CODEGEN_CHANGE')
            bad_res = compare.row(mk(good_bin), mk(bad_audit_bin), source)[3]
            self.assertTrue(bad_res.startswith('FAIL: audit nonzero:'), bad_res)
            self.assertIn("'outstanding': '1'", bad_res)
            compare.CODEGEN_CHANGES[source] = (0, 'wrong\n', '', 'P0-4 test')
            self.assertEqual(compare.row(mk(good_bin), mk(good_bin), source)[3].split(':')[0], 'FAIL')

    def test_codegen_change_wrapper_handles_spaces_and_cp_failure(self):
        import shlex, subprocess, unittest.mock
        with tempfile.TemporaryDirectory(prefix='bork space ', dir=os.environ.get('TMPDIR')) as sdir:
            source = os.path.join(sdir, 'cg.bork')
            with open(source, 'w') as f: f.write('local f\n')
            good_bin = os.path.join(sdir, 'good bin')
            with open(good_bin, 'w') as f: f.write('#!/bin/bash\necho hi\nif [ "${BORK_LEASE_AUDIT:-0}" = "1" ]; then echo "BORK_LEASE_AUDIT ordered_leases=0 adaptive_backward_leases=0 hidden_backward_leases=0 external_leases=0 observation_pins=0 self_lease_attempts=0 scoped_escape_attempts=0 ledger_mismatch=0 unmatched_release=0 live_mismatch=0 invariant_aborts=0 outstanding=0 unowned_handles=0" >&2; fi\nexit 0\n')
            os.chmod(good_bin, 0o755)
            missing_bin = os.path.join(sdir, 'missing bin')
            mk = lambda target, tag: os.path.join(sdir, f'wrap {tag}')
            for target, tag in ((good_bin, 'ok'), (missing_bin, 'miss')):
                p = mk(target, tag)
                with open(p, 'w') as f: f.write(f'#!/bin/bash\nout=""\nwhile [ $# -gt 0 ]; do if [ "$1" = "-o" ]; then out="$2"; shift 2; else shift; fi; done\ncp {shlex.quote(target)} "$out" || exit $?\n')
                os.chmod(p, 0o755)
            def fake_build(compiler, src, out):
                subprocess.run([compiler, '-o', out, src], check=True)
                return ('exit 0', '', [('text', b'fake')])
            compare.CODEGEN_CHANGES[source] = (0, 'hi\n', '', 'space test'); self.addCleanup(compare.CODEGEN_CHANGES.pop, source)
            with unittest.mock.patch.object(compare.same, 'build', side_effect=fake_build):
                self.assertEqual(compare.row(mk(good_bin, 'ok'), mk(good_bin, 'ok'), source)[3].split(':')[0], 'EXPECTED_CODEGEN_CHANGE')
                with self.assertRaises(subprocess.CalledProcessError):
                    compare.row(mk(good_bin, 'ok'), mk(missing_bin, 'miss'), source)

if __name__ == '__main__': unittest.main()
