"""mutate_worklist.py [number..]: #625 certify::solve RPO+dedup mutations.
Each breaks one worklist invariant and must turn its named test FAILED (never a compile error or timeout).
Run in the root of a worktree whose tracked files are committed, under scripts/guarded.sh:
  LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu scripts/guarded.sh python3 docs/mir/data/625/mutate_worklist.py"""
import os, pathlib, re, signal, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate_worklist/0", 420
CERT = "src/mir/lease/certify.rs"
TEST = "mir::lease::scale_tests::solve_worklist_variants_agree_and_handle_edge_cases"

MUTATIONS = [
    ("in_queue never cleared on dequeue (breaks self-loop and back-edge requeue)", CERT,
     "        if use_dedup && bi < w.in_queue.len() {\n            w.in_queue[bi] = false;\n        }",
     "        if false && use_dedup && bi < w.in_queue.len() {\n            w.in_queue[bi] = false;\n        }",
     TEST),
    ("dedup check skipped on enqueue", CERT,
     "                if w.in_queue[n] {",
     "                if false && w.in_queue[n] {",
     TEST),
    ("RPO priority flattened to 0 (restores redundant waves)", CERT,
     "                let r = rank.get(n).copied().unwrap_or(usize::MAX);",
     "                let r = 0usize;",
     TEST),
    ("compute_rpo uses postorder instead of reverse postorder", CERT,
     "        rank[bi] = total - 1 - pos;",
     "        rank[bi] = pos;",
     TEST),
    ("self-loop requeue skipped", CERT,
     "            if use_dedup {\n                if n >= w.in_queue.len() {",
     "            if n == bi { continue; }\n            if use_dedup {\n                if n >= w.in_queue.len() {",
     TEST),
]


def run(test):
    env = dict(os.environ, CARGO_TARGET_DIR=str(WORK / "target"), CARGO_BUILD_JOBS="2")
    cmd = ["cargo", "test", "--profile", "ci", "--features", "codegen", "--lib", "--", "--exact", test]
    proc = subprocess.Popen(cmd, cwd=WORK, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
    try:
        stdout, stderr = proc.communicate(timeout=LIMIT)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait()
        return "timeout", ""
    said = re.search(rf"^test {re.escape(test)} \.\.\. (\w+)", stdout, re.M)
    if said:
        return said.group(1), stdout + stderr
    return "no result: " + "\n".join(l for l in stderr.splitlines() if l.startswith("error"))[:300], ""


def main():
    picked = [int(a) for a in sys.argv[1:]] or list(range(1, len(MUTATIONS) + 1))
    WORK.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(["git", "archive", "HEAD"], check=True, cwd=ROOT, capture_output=True).stdout
    subprocess.run(["tar", "-x", "-m", "-C", str(WORK)], input=archive, check=True)
    if (ROOT / "target/ci").exists() and not (WORK / "target/ci").exists():
        (WORK / "target").mkdir(exist_ok=True)
        subprocess.run(["cp", "-a", "--reflink=auto", str(ROOT / "target/ci"), str(WORK / "target/")], check=True)

    ok_all = True
    said, _ = run(TEST)
    ok = said == "ok"
    ok_all &= ok
    print(f"0 {'ok' if ok else 'FAIL'}: baseline {TEST}: {said}", flush=True)
    if not ok_all:
        sys.exit(1)

    for n in picked:
        name, file, old, new, test = MUTATIONS[n - 1]
        path = WORK / file
        source = path.read_text()
        assert source.count(old) == 1, f"{n}: expected 1 match in {file}, found {source.count(old)}"
        try:
            path.write_text(source.replace(old, new))
            said, _ = run(test)
        finally:
            path.write_text(source)
        caught = said == "FAILED"
        ok_all &= caught
        print(f"{n} {'caught' if caught else 'NOT CAUGHT'}: {name}: {said}", flush=True)
    sys.exit(not ok_all)


if __name__ == "__main__":
    main()
