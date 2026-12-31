"""mutate.py [number..]: #573 PR 1 mutations 1-4. Each mutation breaks one rule in src/mir/escape.rs and must turn the named test red.
Run in the root of a worktree whose tracked files are committed, as one guarded job:
  scripts/guarded.sh python3 docs/mir/data/573/mutate.py
The mutants run sequentially in one copy of the tracked files under `target/mutate/0`, never in the worktree itself."""
import os, pathlib, re, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate/0", 420
ESC = "src/mir/escape.rs"
FIXTURES = "closure_environment_fixtures_are_refused_with_their_diagnostic"
CONTROLS = "closure_environment_controls_stay_accepted"
MUTATIONS = [
    (
        "rule 1 removed: ObjectArena closure captures not held by owner",
        ESC,
        "                                if let Some(l) = into_obj {\n                                    for o in f.of(l) {\n                                        f.holds(o, &v);\n                                    }\n                                }",
        "                                if false { let _ = into_obj; }",
        FIXTURES,
        "closure_env_refused/",
    ),
    (
        "rule 2 removed: callable pair judged via known instead of Facts",
        ESC,
        "let dies = violation(&self.of(&self.cx.val(&self.f, dst), true), &self.of(&self.cx.val(&self.f, src), false));",
        "let dies = self.known(dst.local, src.local);",
        FIXTURES,
        "closure_env_refused/",
    ),
    (
        "rule 3 removed: ObjectArena closure does not check captured callables",
        ESC,
        "if matches!(arena, ArenaTarget::ObjectArena(_)) && !into_payload(body, id.0 as usize, si, to.local) {",
        "if false && matches!(arena, ArenaTarget::ObjectArena(_)) && !into_payload(body, id.0 as usize, si, to.local) {",
        FIXTURES,
        "closure_env_refused/",
    ),
    (
        "payload skip removed: into_payload always returns false",
        ESC,
        "    let mut held = HashSet::from([l]);",
        "    if true { return false; }\n    let mut held = HashSet::from([l]);",
        CONTROLS,
        "null_fn",
    ),
]


def run(test):
    env = dict(os.environ, CARGO_TARGET_DIR=str(WORK / "target"), CARGO_BUILD_JOBS="2")
    try:
        r = subprocess.run(
            ["cargo", "test", "--profile", "ci", "--features", "codegen", "--test", "mir_escape", "--", "--exact", test],
            cwd=WORK, env=env, capture_output=True, text=True, timeout=LIMIT,
        )
    except subprocess.TimeoutExpired:
        return "timeout", ""
    said = re.search(rf"^test {re.escape(test)} \.\.\. (\w+)", r.stdout, re.M)
    if said:
        return said.group(1), r.stdout + r.stderr
    return "no result: " + "\n".join(l for l in r.stderr.splitlines() if l.startswith("error"))[:300], ""


def main():
    picked = [int(a) for a in sys.argv[1:]] or list(range(1, len(MUTATIONS) + 1))
    WORK.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(["git", "archive", "HEAD"], check=True, cwd=ROOT, capture_output=True).stdout
    subprocess.run(["tar", "-x", "-m", "-C", str(WORK)], input=archive, check=True)
    if (ROOT / "target/ci").exists() and not (WORK / "target/ci").exists():
        (WORK / "target").mkdir(exist_ok=True)
        subprocess.run(["cp", "-a", "--reflink=auto", str(ROOT / "target/ci"), str(WORK / "target/")], check=True)

    ok_all = True
    for t in (FIXTURES, CONTROLS):
        said, _ = run(t)
        ok = said == "ok"
        ok_all &= ok
        print(f"0 {'ok' if ok else 'FAIL'}: baseline {t}: {said}")
    if not ok_all:
        sys.exit(1)

    for n in picked:
        name, file, old, new, test, needle = MUTATIONS[n - 1]
        path = WORK / file
        source = path.read_text()
        assert source.count(old) == 1, f"{n}: expected 1 match, found {source.count(old)}"
        try:
            path.write_text(source.replace(old, new))
            said, out = run(test)
        finally:
            path.write_text(source)
        caught = said == "FAILED" and needle in out
        ok_all &= caught
        hit = re.search(r"closure_env_refused/[^\s:]+", out)
        where = hit.group(0) if hit else needle
        detail = f"{said} ({where})" if said == "FAILED" else said
        print(f"{n} {'caught' if caught else 'NOT CAUGHT'}: {name}: {detail}")
    sys.exit(not ok_all)


main()
