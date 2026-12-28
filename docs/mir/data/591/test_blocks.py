"""What blocks.py takes for right. No compiler: `python3 -m unittest docs/mir/data/591/test_blocks.py`."""
import contextlib
import io
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import blocks  # noqa: E402
from blocks import LIMITS, PASS, expected, judge, judge_all, kind_of, known_refusal  # noqa: E402

FAILURES = {
    'use after free': 'USE AFTER FREE', "abort ['assertion failed']": 'ABORT', "audit [('outstanding', '1')]": 'AUDIT', 'compiler': 'COMPILER', 'compiler timeout': 'COMPILER',
    'timeout': 'TIMEOUT', "differs by mode ['0', '7']": 'DIFFERS BY MODE', 'something new': 'UNKNOWN',
}
SAFE = 'kept||call|val|ArenaRef|if'


class Judge(unittest.TestCase):
    def test_the_expected_end_is_right(self):
        self.assertEqual(judge('7', '7', twin='7'), 'right')
        self.assertEqual(judge('rhs 7', 'rhs 7'), 'right')

    def test_a_wrong_end_is_wrong_with_a_twin_that_has_it_too(self):
        self.assertEqual(judge('0', '7', twin='0'), 'WRONG END')
        self.assertEqual(judge('7', '7', twin='0'), 'WRONG TWIN')
        self.assertEqual(judge('rhs 7', '7', twin='rhs 7'), 'WRONG END')

    def test_every_failure_has_a_verdict_of_its_own_whatever_the_twin_did(self):
        for end, verdict in FAILURES.items():
            for limit, refusal in ((None, None), (end, None), (None, end)):
                self.assertEqual(judge(end, end, twin=end, limit=limit, refusal=refusal, base=end), verdict)
            self.assertNotIn(verdict, PASS)
            self.assertEqual(judge('7', '7', twin=end), 'WRONG TWIN')

    def test_a_limit_has_one_end(self):
        self.assertEqual(judge('rhs 7', '7', twin='7', limit='rhs 7'), 'known limit')
        for other in ('0', 'rhs 0', 'rhs rhs 7', '5'):
            self.assertEqual(judge(other, '7', twin='7', limit='rhs 7'), 'WRONG END')
        # One that was repaired is taken off the list.
        self.assertEqual(judge('7', '7', twin='7', limit='rhs 7'), 'LISTED LIMIT IS GONE')
        self.assertEqual(judge('verifier', '7', twin='7', limit='rhs 7'), 'UNEXPECTED REFUSAL')

    def test_a_refusal_is_right_only_if_it_is_listed(self):
        self.assertEqual(judge('verifier', '7', twin='7', refusal='verifier'), 'known refusal')
        for got, refusal in (('verifier', None), ('refused', None), ('refused', 'verifier')):
            # One compiler, as with `--modes`; and a twin that is refused as well.
            self.assertEqual(judge(got, '7', twin=got, refusal=refusal), 'UNEXPECTED REFUSAL')
            self.assertEqual(judge(got, '7', twin='7', refusal=refusal, base=got), 'UNEXPECTED REFUSAL')
        self.assertEqual(judge('verifier', '7', refusal='verifier', base='7'), 'NEWLY REFUSED')
        self.assertEqual(judge('7', '7', twin='7', refusal='verifier'), 'LISTED REFUSAL IS GONE')


class Sets(unittest.TestCase):
    names = [n for group in (blocks.kept, blocks.handed, blocks.elvis) for n, _ in group()]

    def test_every_program_has_a_twin_and_an_end(self):
        self.assertEqual(len(self.names), len(set(self.names)))
        for n in self.names:
            self.assertIn(n.rsplit('|', 1)[0] + '|twin', self.names)
            self.assertEqual(kind_of(expected(n)), 'end')

    def test_what_is_listed_exists_and_is_not_right(self):
        self.assertEqual(sum(n.startswith('elvis') for n in LIMITS), 8)
        self.assertLessEqual(LIMITS.keys(), set(self.names))
        self.assertTrue(all(LIMITS[n] != expected(n) for n in LIMITS))
        self.assertEqual(sum(known_refusal(n) is not None for n in self.names), 126)
        self.assertFalse(any(known_refusal(n) for n in self.names if n in LIMITS or n.endswith('|twin')))

    def test_a_missing_twin_and_an_empty_run_are_not_right(self):
        self.assertEqual(judge_all({SAFE: '7'}), {SAFE: 'WRONG TWIN'})
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(blocks.report([], {'new': {}}), 1)

    def test_the_report_fails_on_each_of_them(self):
        good = {n: LIMITS.get(n) or known_refusal(n) or expected(n) for n in self.names}
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(blocks.report(self.names, {'new': good}), 0)
            for bad in ('0', 'verifier', *FAILURES):
                self.assertEqual(blocks.report(self.names, {'new': {**good, SAFE: bad}}), 1, bad)


if __name__ == '__main__':
    unittest.main()
