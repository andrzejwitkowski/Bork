"""The rules of mutate.py for what counts as a caught mutant. `python3 -m unittest docs/mir/data/565/test_mutate.py`."""
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).parent))
from mutate import verdict  # noqa: E402

NAMED = "the_named_test"
FAILED = "test mir::the_named_test ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n"
PASSED = "test mir::the_named_test ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored\n"


class Verdict(unittest.TestCase):
    def test_only_a_failure_of_the_named_test_is_caught(self):
        self.assertEqual(verdict(101, FAILED, NAMED), "caught")

    def test_a_passing_named_test_survives(self):
        self.assertEqual(verdict(0, PASSED, NAMED), "SURVIVED")

    def test_nothing_else_counts_as_caught(self):
        cases = {
            "TIMEOUT": (None, FAILED),
            "BLOCKED": (75, "guarded: BLOCKED: 3 GiB of memory available\n"),
            "DID NOT COMPILE": (101, "error[E0425]: cannot find value\nerror: could not compile `bork`\n"),
            "NO RESULT": (127, "error while loading shared libraries: libz3.so.4\n"),
            "NOT RUN": (0, "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored\n"),
            "OTHER FAILURE": (101, PASSED + "test other ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n"),
        }
        for said, (code, log) in cases.items():
            self.assertEqual(verdict(code, log, NAMED), said, log)

    def test_a_crash_before_the_result_line_is_not_caught(self):
        self.assertEqual(verdict(101, "test mir::the_named_test ... FAILED\nsignal: 6, SIGABRT\n", NAMED), "NO RESULT")

    def test_another_test_failing_alone_is_not_the_named_one(self):
        log = "test other ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n"
        self.assertEqual(verdict(101, log, NAMED), "NOT RUN")


if __name__ == "__main__":
    unittest.main()
