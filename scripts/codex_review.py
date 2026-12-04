import json
import re
import subprocess
import sys
from pathlib import Path


HUNK = re.compile(rb"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")


def review_payload(repo, base, head, findings):
    def diff(*args):
        return subprocess.check_output(
            ["git", "-C", str(repo), "diff", "--no-ext-diff", "--no-textconv",
             "--find-renames", *args],
        )

    comparison = f"{base}...{head}"
    names = iter(diff("--name-status", "-z", comparison, "--").rstrip(b"\0").split(b"\0"))
    paths = {}
    for status in filter(None, names):
        old = next(names).decode("utf-8", "surrogateescape")
        if status.startswith(b"R"):
            new = next(names).decode("utf-8", "surrogateescape")
            paths[new] = [old, new]
        else:
            paths[old] = [old]

    body = ["Codex review."]
    comments = []
    hunks = {}
    for finding in findings:
        path, line, side, message = (finding[key] for key in ("path", "line", "side", "body"))
        if type(line) is not int or line < 1 or side not in ("LEFT", "RIGHT") or not message.strip():
            raise ValueError("Invalid Codex finding")
        if path in paths and path not in hunks:
            patch = diff("--unified=0", comparison, "--", *[f":(literal){p}" for p in paths[path]])
            hunks[path] = [match.groups() for row in patch.split(b"\n") if (match := HUNK.match(row))]
        offset = 0 if side == "LEFT" else 2
        if any(int(hunk[offset]) <= line < int(hunk[offset]) + int(hunk[offset + 1] or 1)
               for hunk in hunks.get(path, ())):
            comments.append({"path": path, "line": line, "side": side, "body": message})
        else:
            body.append(f"**{path}:{line} ({side})**\n\n{message}")
    if not findings:
        body.append("No actionable findings.")
    return {"commit_id": head, "event": "COMMENT", "body": "\n\n".join(body), "comments": comments}


if __name__ == "__main__":
    base, head, response = sys.argv[1:]
    findings = json.loads(Path(response).read_text(encoding="utf-8"))["findings"]
    json.dump(review_payload(Path.cwd(), base, head, findings), sys.stdout)
