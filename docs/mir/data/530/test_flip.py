"""python3 test_flip.py : the checks of flip.py itself. Each case breaks one thing in a complete pair of files, and wants the exit code and the words."""
import contextlib, io, os, tempfile, unittest
import flip

A, B = 'programs/build/one/same.bork', 'programs/check/two/same.bork'
def record(path, *cases):
    return [f'PROGRAM\t{path}\tarenas\t{len(cases)}', f'CASE\t{path}\t-\tunedited\t-\taccepted', *(f'CASE\t{path}\t{body}\t{arena}\tN\t{verdict}' for body, arena, verdict in cases)]
def closed(lines): return [*lines, f'END\t{sum(l.startswith("PROGRAM") for l in lines)}\t{sum(l.startswith("CASE") for l in lines)}']
NO = 'refused\tmain: bb0[1]: Conf: x\tmain: bb0[2]: Conf: y'
GOOD = [*record(A, ('main', '_1', NO), ('main', '_2', 'accepted')), *record(B, ('main', '_1', NO)), 'PROGRAM\tprograms/check/bad.bork\tfrontend\t0']
LINE = f'{A}\tmain\t_1\tN\trefused -> accepted\tnothing points there'

class Flip(unittest.TestCase):
    def ask(self, base, new, expected=''):
        with tempfile.TemporaryDirectory() as d:
            names = [os.path.join(d, n) for n in ('base', 'new', 'expected')]
            for name, text in zip(names, (base, new, expected)):
                with open(name, 'w') as f: f.write(text if isinstance(text, str) else '\n'.join(text)+'\n')
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err): code = flip.main(names)
        return code, out.getvalue(), err.getvalue()
    def fails(self, words, base, new, expected=''):
        code, _, err = self.ask(base, new, expected)
        self.assertEqual(code, 1, err); self.assertIn(words, err)
    def both(self, words, lines):
        """The same fault in either file is an error."""
        self.fails(words, lines, closed(GOOD)); self.fails(words, closed(GOOD), lines); self.fails(words, lines, lines)

    def test_equal_files(self):
        code, out, err = self.ask(closed(GOOD), closed(GOOD))
        self.assertEqual((code, err), (0, '')); self.assertIn('3 edited arenas', out); self.assertIn('1 refused by the front end', out)
    def test_1_two_programs_with_one_file_name(self):
        changed = [l.replace(NO, 'accepted') if l.startswith(f'CASE\t{A}') else l for l in GOOD]
        code, out, _ = self.ask(closed(GOOD), closed(changed), LINE)
        self.assertEqual(code, 0); self.assertIn(f'{A} main _1 N: refused -> accepted', out); self.assertNotIn(f'{B} main', out)
        self.both('not a path in the repository', closed([l.replace(A, 'same.bork').replace(B, 'same.bork') for l in GOOD]))
        self.both('not a path in the repository', closed([l.replace(A, '/home/x/'+A) for l in GOOD]))
    def test_2_the_same_case_twice(self):
        self.both('is there twice', closed([*GOOD[:3], GOOD[2], *GOOD[3:]]))
        self.both('is there twice', closed([*GOOD[:3], GOOD[2].replace(NO, 'accepted'), *GOOD[3:]]))
        self.both('is there twice', closed([*GOOD[:3], GOOD[2].replace('\tN\t', '\tK\t'), *GOOD[3:]]))
        self.both('is there twice', closed([*GOOD, GOOD[0]]))
    def test_3_an_arena_is_missing(self):
        self.both('has 2 arenas and 1 cases', closed(GOOD[:3]+GOOD[4:]))
        less = [GOOD[0].replace('\t2', '\t1'), *GOOD[1:3], *GOOD[4:]]
        self.fails('only in one version', closed(GOOD), closed(less)); self.fails('only in one version', closed(less), closed(GOOD))
    def test_4_a_record_is_missing(self):
        self.both('END says', [l for l in closed(GOOD) if not l.startswith(f'PROGRAM\t{B}')])
        self.both('cases of programs that are not there', closed([l for l in GOOD if not l.startswith(f'PROGRAM\t{B}')]))
        self.both('its unedited case is missing', closed([l for l in GOOD if l != GOOD[1]]))
        self.both('no END', GOOD); self.both('no END', closed(GOOD)[:3])
        self.fails('None', closed(GOOD), closed([l for l in GOOD if 'bad.bork' not in l]))
        self.fails("('mono', 0)", closed(GOOD), closed([l.replace('frontend', 'mono') for l in GOOD]))
    def test_5_an_empty_file(self):
        self.both('empty', ''); self.both('empty', '\n\n'); self.both('no arena was edited', closed([GOOD[-1]]))
        with contextlib.redirect_stderr(io.StringIO()) as err: self.assertEqual(flip.main(['/no/such', '/no/such', '/no/such']), 1)
        self.assertIn('No such file', err.getvalue())
    def test_6_a_verdict_nobody_expected(self):
        changed = closed([l.replace(NO, 'accepted') if l.startswith(f'CASE\t{A}') else l for l in GOOD])
        self.fails('not expected', closed(GOOD), changed); self.fails('not expected', changed, closed(GOOD))
        self.fails('not expected', changed, closed(GOOD), LINE)
        self.fails('not expected', closed(GOOD), closed([l.replace('unedited\t-\taccepted', 'unedited\t-\t'+NO) for l in GOOD]))
    def test_7_a_change_that_is_described(self):
        changed = closed([l.replace(NO, 'accepted') if l.startswith(f'CASE\t{A}') else l for l in GOOD])
        code, out, err = self.ask(closed(GOOD), changed, '# why\n'+LINE+'\n')
        self.assertEqual((code, err), (0, '')); self.assertIn('nothing points there', out)
        for finding in NO.split('\t')[1:]: self.assertIn(f'BASE: {finding}', out)
        self.fails('did not happen', closed(GOOD), closed(GOOD), LINE)
        self.fails('there twice', closed(GOOD), changed, LINE+'\n'+LINE)
        self.fails('wants path', closed(GOOD), changed, LINE.rsplit('\t', 1)[0]); self.fails('wants path', closed(GOOD), changed, LINE.replace('nothing points there', ' '))
        self.fails('unknown change', closed(GOOD), changed, LINE.replace('refused -> accepted', 'better'))
    def test_8_a_line_that_cannot_be_read(self):
        for line, words in (('CASE\tprograms/a.bork', 'wants a path'), (GOOD[2].replace('refused', 'maybe'), 'wants a path'), (GOOD[3]+'\tfinding', 'accepted with 1'), (GOOD[2].split('\tmain:')[0], 'refused with 0'),
                            ('test flip ... ok', 'unknown record'), (GOOD[0].replace('arenas', 'fine'), 'wants a path'), (GOOD[0].replace('\t2', '\ttwo'), 'not a number'), (GOOD[0].replace('\t2', '\t0'), 'with 0 arenas')):
            self.both(words, closed([line, *GOOD]))
        self.both('END wants', [*GOOD, 'END\t1']); self.both('after END', [*closed(GOOD), GOOD[0]])
    def test_9_another_order(self):
        changed = [l.replace(NO, 'accepted') for l in GOOD]; expected = LINE+'\n'+LINE.replace(A, B)
        one, other = self.ask(closed(GOOD), closed(changed), expected), self.ask(closed(GOOD[::-1]), closed(changed[3:]+changed[:3]), '\n'.join(expected.split('\n')[::-1]))
        self.assertEqual(one[0], 0, one[2]); self.assertEqual(one, other)

if __name__ == '__main__': unittest.main()
