import subprocess
import tempfile
import unittest
from pathlib import Path

from codex_review import review_payload


class CodexReviewTests(unittest.TestCase):
    def test_worker_rejects_non_commit_arguments(self):
        worker = Path(__file__).with_name("codex_review_worker.sh")
        result = subprocess.run(
            ["bash", str(worker)], input="--help HEAD\n", text=True, capture_output=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("Invalid review revisions", result.stderr)

    def test_only_changed_lines_become_threads(self):
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory)

            def git(*args):
                return subprocess.check_output(
                    ["git", "-C", directory, "-c", "user.name=Test",
                     "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false",
                     *args],
                    text=True,
                ).strip()

            git("init", "--quiet")
            source = repo / "some source.rs"
            source.write_text("unchanged\nold\nlast\n")
            git("add", source.name)
            git("commit", "--quiet", "-m", "base")
            base = git("rev-parse", "HEAD")
            source.write_text("unchanged\nnew\nadded\r@@ -500 +500 @@\nlast\n")
            git("commit", "--quiet", "-am", "head")
            head = git("rev-parse", "HEAD")
            findings = [
                {"path": source.name, "line": 3, "side": "RIGHT", "body": "Added line"},
                {"path": source.name, "line": 2, "side": "LEFT", "body": "Removed line"},
                {"path": source.name, "line": 1, "side": "RIGHT", "body": "Unchanged line"},
                {"path": source.name, "line": 500, "side": "RIGHT", "body": "Outside the hunk"},
                {"path": "../outside", "line": 1, "side": "RIGHT", "body": "Outside"},
            ]
            payload = review_payload(repo, base, head, findings)
            self.assertEqual(payload["commit_id"], head)
            self.assertEqual(payload["event"], "COMMENT")
            self.assertEqual(payload["comments"], findings[:2])
            self.assertIn("Unchanged line", payload["body"])
            self.assertIn("Outside the hunk", payload["body"])
            self.assertIn("Outside", payload["body"])


if __name__ == "__main__":
    unittest.main()
