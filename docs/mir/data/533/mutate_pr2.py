"""mutate_pr2.py [number..]: #533, PR 2. Each mutation breaks one rule and has to turn the named test red.
Run in the root of a worktree whose tracked files are committed, sequentially under the guard:
  `scripts/guarded.sh python3 docs/mir/data/533/mutate_pr2.py`.
Runs one copy under `target/mutate_pr2` with `CARGO_BUILD_JOBS=2` to stay well below the 6 GiB limit.
Caught: the named test ran and failed. Build errors, passes, missing tests, and timeouts fail this script."""
import os, pathlib, re, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate_pr2", 420
LEASE = "src/mir/lease.rs"
REHOME_TEST = ("--test", "block_values", "rehome_to_home_of_a_local_keeps_that_locals_region")
POISON_TEST = ("--lib", None, "mir::lease::tests::a_poisoned_field_keeps_its_lexical_and_scoped_obligations")
OLDER_TEST = ("--lib", None, "mir::lease::tests::an_order_known_on_one_path_ends_with_its_region_and_its_instance")
BRANCH_TEST = ("--test", "object_contents", "content_chosen_by_a_branch_in_the_wrong_arena_is_not_seen_yet")
HOLDER_TEST = ("--test", "object_contents", "older_content_is_not_asked_for_a_root")

MUTATIONS = [
    (
        "Rehome with home(t) drops t's region",
        LEASE,
        "carrier.insert(End::Arena(self.eff(d.region)));",
        "// mutated",
        REHOME_TEST,
    ),
    (
        "tracked_targets drops obligations after poison",
        LEASE,
        "lost.extend(self.ref_obligations(&out));",
        "// mutated",
        POISON_TEST,
    ),
    (
        "holder_ref_targets drops obligations after poison",
        LEASE,
        "if incomplete { Err(self.ref_obligations(&out)) } else { Ok(out) }",
        "if incomplete { Err(Tg::new()) } else { Ok(out) }",
        POISON_TEST,
    ),
    (
        "close collects gone arenas only from created",
        LEASE,
        "let gone: BTreeSet<Own> = st\n            .created\n            .iter()\n            .chain(st.older.keys())\n            .chain(st.older.values().flat_map(|s| s.iter()))\n            .copied()\n            .filter(|o| self.dies_with(*o, r))\n            .collect();",
        "let gone: BTreeSet<Own> = st.created.iter().copied().filter(|o| self.dies_with(*o, r)).collect();",
        OLDER_TEST,
    ),
    (
        "conf skips created.contains for older exemption",
        LEASE,
        "if owner.is_some_and(|o| st.created.contains(&o) && st.older.get(&o).is_some_and(|x| x.contains(&t))) {",
        "if owner.is_some_and(|o| st.older.get(&o).is_some_and(|x| x.contains(&t))) {",
        OLDER_TEST,
    ),
    (
        "counted_order skips created.contains for older",
        LEASE,
        "let older = st.created.contains(&target) && st.older.get(&target).is_some_and(|x| x.contains(&o));",
        "let older = st.older.get(&target).is_some_and(|x| x.contains(&o));",
        OLDER_TEST,
    ),
    (
        "join_older drops one-sided older entries",
        LEASE,
        "for (side, other) in [(a, b), (b, a)] {\n        out.extend(side.older.iter().filter(|(k, _)| !other.older.contains_key(*k) && !other.maybe.contains(*k)).map(|(k, x)| (*k, x.clone())));\n    }",
        "// mutated",
        OLDER_TEST,
    ),
    (
        "content_kept checks only the first pv way",
        LEASE,
        "for n in arenas {",
        "for n in arenas.into_iter().take(1) {",
        BRANCH_TEST,
    ),
    (
        "content_kept treats missing proof as refusal",
        LEASE,
        "for n in arenas {",
        "if arenas.is_empty() { rep(Some(si), format!(\"Conf: unproven object stored into `{dst:?}` can end before the object that holds it\")); }\n        for n in arenas {",
        HOLDER_TEST,
    ),
]


def run(at, spec):
    kind, name, test = spec
    cmd = ["cargo", "test", "--profile", "ci", kind]
    if name:
        cmd.append(name)
    cmd += ["--", "--exact", test]
    env = dict(os.environ, CARGO_TARGET_DIR=str(at / "target"), CARGO_BUILD_JOBS="2")
    try:
        r = subprocess.run(cmd, cwd=at, env=env, capture_output=True, text=True, timeout=LIMIT)
    except subprocess.TimeoutExpired:
        return "timeout"
    said = re.search(rf"^test {re.escape(test)} \.\.\. (\w+)", r.stdout, re.M)
    return said.group(1) if said else "no result: " + "\n".join(l for l in r.stderr.splitlines() if l.startswith("error"))[:300]


def main():
    picked = [int(a) for a in sys.argv[1:]] or list(range(1, len(MUTATIONS) + 1))
    at = WORK / "0"
    at.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(["git", "archive", "HEAD"], check=True, cwd=ROOT, capture_output=True).stdout
    # `-m`: with the time of the commit, cargo would take what an earlier run built from a mutant for up to date.
    subprocess.run(["tar", "-x", "-m", "-C", str(at)], input=archive, check=True)
    if (ROOT / "target/ci").exists() and not (at / "target/ci").exists():
        (at / "target").mkdir(exist_ok=True)
        subprocess.run(["cp", "-a", "--reflink=auto", str(ROOT / "target/ci"), str(at / "target/")], check=True)

    results = []
    # Baseline: every distinct target test must pass without mutations.
    seen_specs = []
    for _, _, _, _, spec in MUTATIONS:
        if spec not in seen_specs:
            seen_specs.append(spec)
    base_ok = all(run(at, s) == "ok" for s in seen_specs)
    results.append((0, "no mutation", base_ok))

    for n in picked:
        name, file, old, new, spec = MUTATIONS[n - 1]
        source = (at / file).read_text()
        assert source.count(old) == 1, f"{n}: expected 1 match, found {source.count(old)}"
        (at / file).write_text(source.replace(old, new))
        try:
            said = run(at, spec)
        finally:
            (at / file).write_text(source)
        results.append((n, f"{name}: {said}", said == "FAILED"))

    for n, name, ok in results:
        print(f"{n} {'ok' if not n and ok else 'caught' if ok else 'NOT CAUGHT'}: {name}")
    sys.exit(not all(ok for _, _, ok in results))


main()
