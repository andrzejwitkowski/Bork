"""python3 -m unittest docs/mir/data/526/m1a/test_differ.py : differ.py against compilers that are shell scripts. Each test breaks one thing in NEW and wants exit 1."""
import os, pathlib, stat, subprocess, sys, tempfile, unittest
DIFFER = pathlib.Path(__file__).with_name('differ.py')
# What a compiler does: writes the IR and a program. `{build}` runs first, `{ir}` is the IR, `{program}` the body of the program.
COMPILER = '#!/bin/bash\n# build -o OUT SOURCE\nout=$3; src=$4\n{build}\nprintf "%b" "{ir}" > "$BORK_DUMP_IR"\ncat > "$out" <<\'END\'\n#!/bin/bash\n{program}\nEND\nchmod +x "$out"\n'
IR = lambda rehomes, drops, stores=2, clones=2: ''.join(n*f'call void @{c}(\\n' for n, c in ((rehomes, 'bork_ref_rehome_adaptive_out'), (drops, 'bork_ref_drop_value_ptr'), (stores, 'bork_ref_store_take_adaptive_ptr'), (clones, 'bork_ref_clone_same_owner_out')))
PROGRAM = 'echo hello; echo "bork gc stats: polls=5 collections=3 epoch=40 table_capacity=$RANDOM pause_ns=$RANDOM" >&2; exit 7'
class Differ(unittest.TestCase):
    def go(self, files=('one.bork', 'two.bork'), base=None, env=None, git=False, **new):
        with tempfile.TemporaryDirectory() as t:
            t = pathlib.Path(t); (t/'rt.a').write_text('runtime'); parts = {'build': '', 'ir': IR(3, 4), 'program': PROGRAM}
            for name, change in ('base', base or {}), ('new', {'ir': IR(1, 2), **new}):
                p = t/name; p.write_text(COMPILER.format(**{**parts, **change})); p.chmod(p.stat().st_mode | stat.S_IXUSR)
            for f in files: (t/f).write_text('')
            if git: subprocess.run(['git', 'init', '-q', t], check=True)
            r = subprocess.run([sys.executable, DIFFER, t/'base', t/'new', t/'out.tsv', *files], capture_output=True, text=True, cwd=t, env={**os.environ, 'BORK_RUNTIME_LIB': str(t/'rt.a'), 'DIFFER_LIMIT': '1', **(env or {})})
            return r.returncode, r.stdout+r.stderr, (t/'out.tsv').read_text() if (t/'out.tsv').exists() else ''
    def fails(self, says, **k):
        code, out, table = self.go(**k); self.assertEqual(code, 1, out); self.assertIn(says, out+table); return out, table
    def test_the_same_programs_pass(self):
        code, out, table = self.go(); self.assertEqual(code, 0, out); self.assertIn('corpus 2: BASE builds 2, NEW builds 2, same 2, FAIL 0, missing 0; 4 rehomes with their drops left out in 2 programs', out); self.assertEqual(table.count('\tok\tok\t2\tsame\n'), 2)
    def test_a_lower_epoch_is_allowed_and_a_higher_one_is_not(self):
        self.assertEqual(self.go(program=PROGRAM.replace('epoch=40', 'epoch=31'))[0], 0); self.fails('epoch: 40 and 41', program=PROGRAM.replace('epoch=40', 'epoch=41'))
    def test_new_does_not_build(self):
        _, table = self.fails('only one of them builds it', build='echo broken >&2; exit 3'); self.assertIn('\tok\texit 3: broken\t-\tFAIL', table)
    def test_new_fails_for_one_program_of_the_corpus(self):
        out, _ = self.fails('only one of them builds it', build='[[ $src == two.bork ]] && exit 3'); self.assertIn('same 1, FAIL 1', out)
    def test_new_makes_no_program_and_says_nothing(self): self.fails('only one of them builds it', build='exit 0')
    def test_only_new_builds(self): self.fails('only one of them builds it', base={'build': 'exit 1'})
    def test_neither_builds(self): self.fails('nothing was compared', base={'build': 'exit 1'}, build='exit 1')
    def test_another_exit(self): self.fails('exit:', program=PROGRAM.replace('exit 7', 'exit 8'))
    def test_other_output(self): self.fails('stdout:', program=PROGRAM.replace('hello', 'hullo'))
    def test_another_counter(self): self.fails('collections: 3 and 4', program=PROGRAM.replace('collections=3', 'collections=4'))
    def test_a_lower_counter_that_is_not_in_the_list(self): self.fails('collections: 3 and 2', program=PROGRAM.replace('collections=3', 'collections=2'))
    def test_a_counter_that_is_gone(self): self.fails('lines on stderr', program=PROGRAM.replace('collections=3 ', ''))
    def test_another_line_on_stderr(self): self.fails('lines on stderr', program='echo oops >&2; '+PROGRAM)
    def test_other_words_after_a_value(self): self.fails('lines on stderr', base={'program': 'echo "error: item=7 original message" >&2'}, program='echo "error: item=7 changed message" >&2')
    def test_a_key_twice_in_a_line(self): self.fails('n: 1 and 2', base={'program': 'echo "bork gc stats: n=1 n=3" >&2'}, program='echo "bork gc stats: n=2 n=3" >&2')
    def test_only_statistics_have_values_that_do_not_count(self):
        for name in 'table_capacity', 'epoch': self.fails('lines on stderr', files=('one.bork',), base={'program': f'echo "error: {name}=2" >&2'}, program=f'echo "error: {name}=1" >&2')
    def test_only_in_one_mode(self): self.fails('rc/1: stdout', program='[[ $BORK_ADAPTIVE_GC$BORK_ADAPTIVE_GC_EAGER == rc1 ]] && echo x; '+PROGRAM)
    def test_a_time_out_of_both(self): self.fails('BASE and NEW', files=('one.bork',), base={'program': 'sleep 5'}, program='sleep 5')
    def test_a_drop_without_its_rehome(self): self.fails('calls less in NEW', ir=IR(1, 1))
    def test_a_store_less(self): self.fails('calls less in NEW', ir=IR(1, 2, stores=1))
    def test_more_rehomes(self): self.fails('calls less in NEW', ir=IR(4, 5))
    def test_k_and_work_do_not_come_from_the_caller(self):
        show = 'echo "$BORK_ADAPTIVE_GC_K/$BORK_ADAPTIVE_GC_WORK/$BORK_ADAPTIVE_GC_TIMING"; [[ $BORK_ADAPTIVE_GC_K/$BORK_ADAPTIVE_GC_WORK == 1/0 ]] || echo $RANDOM$RANDOM'
        self.assertEqual(self.go(base={'program': show}, program=show, env={'BORK_ADAPTIVE_GC_K': '256', 'BORK_ADAPTIVE_GC_WORK': '64'})[0], 0)
    def test_no_corpus(self):
        self.fails('FAIL: no corpus', files=(), git=True)
    def test_a_program_twice(self): self.fails('or a program twice', files=('one.bork', 'one.bork'))
if __name__ == '__main__': unittest.main()
