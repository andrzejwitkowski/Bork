"""mutate.py [number..]: #533, PR 1. Each mutation breaks one rule and has to turn the named test red.
Run in the root of a worktree whose tracked files are committed, as one guarded job: `scripts/guarded.sh python3 docs/mir/data/533/mutate.py`.
The mutants run in two copies of the tracked files under `target/mutate`, never in the worktree itself. Caught: the named test ran and failed. A build that fails, a
test that passes or does not run, and a timeout are each a failure of this script."""
import concurrent.futures, os, pathlib, queue, re, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate", 420
EVENT, QUERY, LOWER = "src/mir/event.rs", "src/ty/query.rs", "src/codegen/llvm/lower.rs"
ORACLE = "mir::event::tests::the_oracle_agrees_with_every_statement"
LOWERED = "codegen::llvm::lower::tests::a_capture_by_address_brings_the_home_its_event_names"
HOME = "home: c.place().map(|p| (p.local, When::Homed(p)))"
PUSH = "homes.push(self.arena_target_ptr(&ArenaTarget::Home(c.place().expect(\"checked capture place\").local), stmt.region)?);"
MUTATIONS = [
    ("a capture by address says nothing of its home", EVENT, HOME, "home: None", ORACLE),
    ("the home is there whatever the type", EVENT, HOME, "home: c.place().map(|p| (p.local, When::Always))", ORACLE),
    ("the home of another variable", EVENT, HOME, "home: c.place().map(|p| (Local(p.local.0 + 1), When::Homed(p)))", ORACLE),
    ("a callable has no home of its own", QUERY, "self.is_text(id) || self.is_callable(id) ||", "self.is_text(id) ||", LOWERED),
    ("an object has the home of its slot", QUERY, "self.is_managed_ref(id) || self.is_text(id) ||", "self.is_managed_ref(id) || self.holds_object(id) || self.is_text(id) ||", LOWERED),
    ("the homes are in the wrong order", LOWER, PUSH, PUSH.replace("homes.push(", "homes.insert(0, "), LOWERED),
    ("the environment gets the arena of the closure's region", LOWER, PUSH, "homes.push(self.arena_target_ptr(&ArenaTarget::Current, stmt.region)?);", LOWERED),
    ("a nested closure swaps its captures' homes", LOWER, PUSH, "let h = self.arena_target_ptr(&ArenaTarget::Home(c.place().expect(\"checked capture place\").local), stmt.region)?; if self.function.env_modes.is_empty() { homes.push(h); } else { homes.insert(0, h); }", LOWERED),
]


def run(at, test):
    env = dict(os.environ, CARGO_TARGET_DIR=str(at / "target"), CARGO_BUILD_JOBS="4")
    try:
        r = subprocess.run(["cargo", "test", "--profile", "ci", "--features", "codegen", "--lib", "--", "--exact", test], cwd=at, env=env, capture_output=True, text=True, timeout=LIMIT)
    except subprocess.TimeoutExpired:
        return "timeout"
    said = re.search(rf"^test {re.escape(test)} \.\.\. (\w+)", r.stdout, re.M)
    return said.group(1) if said else "no result: " + "\n".join(l for l in r.stderr.splitlines() if l.startswith("error"))[:300]


def main():
    picked = [int(a) for a in sys.argv[1:]] or list(range(1, len(MUTATIONS) + 1))
    free = queue.Queue()
    for i in range(2):
        at = WORK / str(i)
        at.mkdir(parents=True, exist_ok=True)
        archive = subprocess.run(["git", "archive", "HEAD"], check=True, cwd=ROOT, capture_output=True).stdout
        # `-m`: with the time of the commit, cargo would take what an earlier run built from a mutant for up to date.
        subprocess.run(["tar", "-x", "-m", "-C", str(at)], input=archive, check=True)
        if (ROOT / "target/ci").exists() and not (at / "target/ci").exists():
            (at / "target").mkdir(exist_ok=True)
            subprocess.run(["cp", "-a", "--reflink=auto", str(ROOT / "target/ci"), str(at / "target/")], check=True)
        free.put(at)

    def one(n):
        name, file, old, new, test = MUTATIONS[n - 1] if n else ("no mutation", None, "", "", "")
        at = free.get()
        try:
            if not n:
                return n, name, [run(at, t) for t in (ORACLE, LOWERED)] == ["ok", "ok"]
            source = (at / file).read_text()
            assert source.count(old) == 1, f"{n}: the text is there {source.count(old)} times"
            (at / file).write_text(source.replace(old, new))
            said = run(at, test)
            (at / file).write_text(source)
            return n, f"{name}: {said}", said == "FAILED"
        finally:
            free.put(at)

    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        results = list(pool.map(one, [0] + picked))
    for n, name, ok in results:
        print(f"{n} {'ok' if not n and ok else 'caught' if ok else 'NOT CAUGHT'}: {name}")
    sys.exit(not all(ok for _, _, ok in results))


main()
