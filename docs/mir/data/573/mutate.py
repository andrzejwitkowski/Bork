"""mutate.py [number..]: #573 PR 1 mutations 1-9. Each mutation breaks one rule in src/mir/escape.rs and must turn the named test red.
Run in the root of a worktree whose tracked files are committed, as one guarded job:
  scripts/guarded.sh python3 docs/mir/data/573/mutate.py
The mutants run sequentially in one copy of the tracked files under `target/mutate/0`, never in the worktree itself."""
import os, pathlib, re, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate/0", 420
ESC = "src/mir/escape.rs"
FIXTURES = "closure_environment_fixtures_are_refused_with_their_diagnostic"
CONTROLS = "closure_environment_controls_stay_accepted"
PAYLOAD_TEST = "mir::escape::tests::copied_payload_requires_copy_into_same_owner_and_clean_lifetime"
COPY_INTO_TEST = "mir::escape::tests::copy_into_does_not_excuse_unproven_callable_capture"
MUTATIONS = [
    (
        "rule 1 removed: ObjectArena closure captures not held by owner",
        ESC,
        "                                if let Some(l) = into_obj {\n                                    for o in f.of(l) {\n                                        f.holds(o, &v);\n                                    }\n                                }",
        "                                if false { let _ = into_obj; }",
        ("test", "mir_escape", FIXTURES, "closure_env_refused/"),
    ),
    (
        "rule 2 removed: callable pair judged via known instead of Facts",
        ESC,
        "let dies = violation(&self.of(&self.cx.val(&self.f, dst), true), &self.of(&self.cx.val(&self.f, src), false));",
        "let dies = self.known(dst.local, src.local);",
        ("test", "mir_escape", FIXTURES, "closure_env_refused/"),
    ),
    (
        "rule 3 removed: ObjectArena closure does not check captured callables",
        ESC,
        "if matches!(arena, ArenaTarget::ObjectArena(_)) && !cx.copied_payload.contains(&(id.0, si as u32)) {",
        "if false && matches!(arena, ArenaTarget::ObjectArena(_)) && !cx.copied_payload.contains(&(id.0, si as u32)) {",
        ("test", "mir_escape", FIXTURES, "closure_env_refused/"),
    ),
    (
        "payload skip removed: copied_payload_sites always returns empty",
        ESC,
        "    let mut surviving: Vec<(usize, PayloadCand)> = Vec::new();",
        "    if true { return HashSet::new(); }\n    let mut surviving: Vec<(usize, PayloadCand)> = Vec::new();",
        ("test", "mir_escape", CONTROLS, "pr1_"),
    ),
    (
        "payload CopyInto owner check removed",
        ESC,
        "if d.local == p.local || st.cands[id].owner != *owner {",
        "if d.local == p.local {",
        ("lib", "", PAYLOAD_TEST, "copy_into other owner"),
    ),
    (
        "payload ByAddress copyability check removed",
        ESC,
        "let ok = !modes.contains(&CaptureMode::ByAddress)",
        "let ok = true",
        ("lib", "", PAYLOAD_TEST, "ByAddress closure"),
    ),
    (
        "payload owner redefinition invalidation removed",
        ESC,
        "        for id in self.owner_sites.remove(&l).into_iter().flatten() {\n            if !self.cands[id].copied {\n                self.cands[id].alive = false;\n            }\n        }",
        "        self.owner_sites.remove(&l);",
        ("lib", "", PAYLOAD_TEST, "owner redefined"),
    ),
    (
        "payload cross-block escape check removed",
        ESC,
        "if surviving.is_empty() {\n        return HashSet::new();\n    }",
        "if true { return surviving.into_iter().filter(|(_, c)| c.alive).map(|(_, c)| c.site).collect(); }",
        ("lib", "", PAYLOAD_TEST, "cross-block alias use"),
    ),
    (
        "blanket CopyInto skip re-introduced in rule 3",
        ESC,
        "                        for p in captures.iter().filter_map(Operand::place).filter(|p| place_ty(body, tcx, p).is_some_and(|t| tcx.is_callable(t))) {\n                            if let Some(l) = violation(&env, &judge.of(&cx.val(&judge.f, p), false)) {",
        "                        for p in captures.iter().filter_map(Operand::place).filter(|p| place_ty(body, tcx, p).is_some_and(|t| tcx.is_callable(t))) {\n                            if p.is_bare() && matches!(last_def(block, si, p.local).and_then(does), Some(Does::Hands { how: How::CopyInto, .. })) { continue; }\n                            if let Some(l) = violation(&env, &judge.of(&cx.val(&judge.f, p), false)) {",
        ("lib", "", COPY_INTO_TEST, "ByAddress into r0"),
    ),
]


def run(kind, target, test):
    env = dict(os.environ, CARGO_TARGET_DIR=str(WORK / "target"), CARGO_BUILD_JOBS="2")
    cmd = ["cargo", "test", "--profile", "ci", "--features", "codegen"]
    cmd += ["--lib"] if kind == "lib" else ["--test", target]
    cmd += ["--", "--exact", test]
    try:
        r = subprocess.run(cmd, cwd=WORK, env=env, capture_output=True, text=True, timeout=LIMIT)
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
    for spec in [("test", "mir_escape", FIXTURES), ("test", "mir_escape", CONTROLS), ("lib", "", PAYLOAD_TEST), ("lib", "", COPY_INTO_TEST)]:
        said, _ = run(*spec)
        ok = said == "ok"
        ok_all &= ok
        print(f"0 {'ok' if ok else 'FAIL'}: baseline {spec[2]}: {said}")
    if not ok_all:
        sys.exit(1)

    for n in picked:
        name, file, old, new, (kind, target, test, needle) = MUTATIONS[n - 1]
        path = WORK / file
        source = path.read_text()
        assert source.count(old) == 1, f"{n}: expected 1 match, found {source.count(old)}"
        try:
            path.write_text(source.replace(old, new))
            said, out = run(kind, target, test)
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
