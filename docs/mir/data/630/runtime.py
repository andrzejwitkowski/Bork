#!/usr/bin/env python3
"""#630, R1-R4 of plan section 13: what a group costs at run time against the last version that built these programs.

runtime.py REF_BORK HEAD_BORK OUT [--quick]   in the root of the head worktree, both compilers built with the same profile,
under `scripts/guarded.sh bench` with nothing else building. Both programs are linked with the runtime of HEAD (`crates/`
is the same in both versions). Writes the raw numbers to OUT/runtime.tsv; exit 1 on a gate that fails, 75 (BLOCKED) on noise."""
import os
import pathlib
import re
import statistics
import subprocess
import sys
import time

ref, head, out = sys.argv[1], sys.argv[2], pathlib.Path(sys.argv[3])
quick = "--quick" in sys.argv
out.mkdir(parents=True, exist_ok=True)
root = pathlib.Path.cwd()
env = dict(os.environ)
# One runtime for both compilers.
for name, variable in (("libbork_runtime.a", "BORK_RUNTIME_LIB"), ("libbork_runtime_debug.a", "BORK_RUNTIME_DEBUG_LIB")):
    found = sorted((root / "target/release/build").glob(f"bork-*/out/{name}"), key=os.path.getmtime)
    assert found, f"no {name} below target/release: build the head compiler with --release first"
    env[variable] = str(found[-1])

HEAD = """class P { v: i32 }
class H { cb: () -> i32 }
fun wrap_r(r: ArenaRef<H>): () -> i32 { return move (r) { -> if val h = r { h.cb() } else { 0 } } }
"""


def mk(blocks):
    """`mk` whose group has `blocks` blocks in its arena: the objects, the environment and the holder."""
    names = "abcde"[: blocks - 2]
    objects = "".join(f"    val {n} = P({i + 1})\n" for i, n in enumerate(names))
    total = " + ".join(f"{n}.v" for n in names)
    return (f"fun mk(): () -> i32 {{\n{objects}    val g: () -> i32 = move ({', '.join(names)}) {{ -> {total} }}\n"
            "    val r: ArenaRef<H> = H(g)\n    return wrap_r(r)\n}\n")


def scalar(wrapped):
    value = "move (g) { -> g() }" if wrapped else "move g"
    return ("fun mk(): () -> i32 {\n    val k = 7\n    val g: () -> i32 = move (k) { -> k }\n"
            f"    val r: ArenaRef<H> = H({value})\n    return wrap_r(r)\n}}\n")


def value(blocks):
    """What one call of `mk(blocks)` gives: the sum of its objects."""
    return sum(range(1, blocks - 1))


def printed(calls, each):
    return f"{calls * each}\n"


def loop(body, calls):
    return (HEAD + body + "fun main(): i32 {\n    var i = 0\n    var s = 0\n"
            f"    while (i < {calls}) {{\n        val f = mk()\n        s = s + f()\n        i = i + 1\n    }}\n    println(s)\n    return 0\n}}\n")


def build(compiler, source, name, debug=False):
    src, exe = out / f"{name}.bork", out / name
    src.write_text(source)
    r = subprocess.run([compiler, "build", *(["-g"] if debug else []), "-o", str(exe), str(src)], env=env, capture_output=True, text=True, timeout=300)
    assert r.returncode == 0, f"{name}: {r.stderr}"
    return exe


def run(exe, expect, **variables):
    """(stdout, stderr, peak RSS in KiB, seconds). The output has to be `expect`, checked after the clock stops."""
    e = {k: v for k, v in env.items() if not k.startswith(("BORK_ARENA", "BORK_LEASE", "BORK_ADAPTIVE"))}
    with open(out / "stdout", "w+") as o, open(out / "stderr", "w+") as err:
        start = time.perf_counter()
        p = subprocess.Popen([str(exe)], env={**e, **variables}, stdout=o, stderr=err)
        _, status, usage = os.wait4(p.pid, 0)
        seconds = time.perf_counter() - start
        p.returncode = os.waitstatus_to_exitcode(status)
        o.seek(0), err.seek(0)
        stdout, stderr = o.read(), err.read()
    assert p.returncode == 0, f"{exe}: {p.returncode}\n{stderr}"
    assert stdout == expect, f"{exe}: printed {stdout!r}, expected {expect!r}"
    return stdout, stderr, usage.ru_maxrss, seconds


def fields(text):
    return {k: v for k, v in re.findall(r"(\w+)=(\S+)", text)}


rows, failed, blocked = [], [], []


def row(*values):
    rows.append("\t".join(map(str, values)))
    print(rows[-1], flush=True)


# R1: dynamic arenas, allocated bytes and leases of 1000 calls.
for name, source, each in [("3", mk(3), value(3)), ("7", mk(7), value(7)), ("p25", scalar(False), 7), ("p26", scalar(True), 7)]:
    seen = {}
    for version, compiler in (("ref", ref), ("head", head)):
        _, stats, _, _ = run(build(compiler, loop(source, 1000), f"r1-{name}-{version}"), printed(1000, each), BORK_ARENA_STATS="1")
        _, audit, _, _ = run(build(compiler, loop(source, 1000), f"r1g-{name}-{version}", debug=True), printed(1000, each), BORK_LEASE_AUDIT="1")
        s, a = fields(stats), fields(audit)
        seen[version] = {"arenas": s["dynamic_small"] + "+" + s["dynamic_paged"], "allocated_bytes": int(s["allocated_bytes"]),
                         **{k: a[k] for k in ("ordered_leases", "external_leases", "hidden_backward_leases", "outstanding")}}
        row("R1", name, version, *(f"{k}={v}" for k, v in seen[version].items()))
    before, after = seen["ref"], seen["head"]
    # The gate counts dynamic arenas: a group of seven blocks is a paged arena where H's alone was a small one (plan section 13).
    before, after = ({**v, "arenas": sum(map(int, v["arenas"].split("+")))} for v in (before, after))
    if name.startswith("p"):
        # One environment less per call.
        saved = before["allocated_bytes"] - after["allocated_bytes"]
        row("R1", name, "saved_bytes_per_call", saved / 1000)
        if not (saved > 0 and saved % 1000 == 0 and {k: v for k, v in before.items() if k != "allocated_bytes"} == {k: v for k, v in after.items() if k != "allocated_bytes"}):
            failed.append(f"R1 {name}: {before} -> {after}")
    elif before != after:
        failed.append(f"R1 {name}: {before} -> {after}")

# R2: time of 3 million calls, 9 rounds in turns; `again` is the reference run twice.
CALLS = 100_000 if quick else 3_000_000
for blocks in (3, 7):
    exes = {v: build(c, loop(mk(blocks), CALLS), f"r2-{blocks}-{v}") for v, c in (("ref", ref), ("head", head))}
    exes["again"] = exes["ref"]
    times = {v: [] for v in exes}
    for i in range(9):
        order = list(exes) if i % 2 == 0 else list(exes)[::-1]
        for v in order:
            times[v].append(run(exes[v], printed(CALLS, value(blocks)))[3])
            row("R2", blocks, v, i, f"{times[v][-1]:.4f}")
    m = {v: statistics.median(t) for v, t in times.items()}
    noise, change = 100 * (m["again"] / m["ref"] - 1), 100 * (m["head"] / m["ref"] - 1)
    row("R2", blocks, "median_s", f"ref={m['ref']:.4f}", f"head={m['head']:.4f}", f"head/ref={change:+.1f}%", f"A/A={noise:+.1f}%")
    if abs(noise) > 2.5:
        blocked.append(f"R2 {blocks}: A/A {noise:+.1f}%")
    elif change > 5:
        failed.append(f"R2 {blocks}: {change:+.1f}%")

# R3: retention does not grow with the number of calls.
KEYS = ("peak_controls", "peak_payloads", "live_payloads", "class_reserved_bytes")
for blocks in (3, 4, 5, 7):
    seen = {}
    for calls in (10, 1000, 100_000):
        rss = {}
        for version, compiler in (("ref", ref), ("head", head)):
            exe = build(compiler, loop(mk(blocks), calls), f"r3-{blocks}-{calls}-{version}")
            _, stats, _, _ = run(exe, printed(calls, value(blocks)), BORK_ARENA_STATS="1")
            rss[version] = statistics.median(run(exe, printed(calls, value(blocks)))[2] for _ in range(3))
            s = fields(stats)
            if version == "head":
                seen[calls] = tuple(s[k] for k in KEYS)
            row("R3", blocks, calls, version, *(f"{k}={s[k]}" for k in KEYS), f"rss_kib={rss[version]}")
        if rss["head"] > rss["ref"] * 1.10:
            failed.append(f"R3 {blocks}/{calls}: RSS {rss['ref']} -> {rss['head']}")
    if len(set(seen.values())) != 1:
        failed.append(f"R3 {blocks}: {seen}")

# R4: the arena lives while the closure does and goes with its region.
for blocks in (3, 7):
    source = HEAD + mk(blocks) + "fun main(): i32 {\n    if (true) {\n        val f = mk()\n        println(1001)\n        println(f())\n    }\n    println(1002)\n    return 0\n}\n"
    _, stderr, _, _ = run(build(head, source, f"r4-{blocks}"), f"1001\n{value(blocks)}\n1002\n", BORK_ARENA_SNAPSHOT_ON="1001,1002")
    live = {m: n for m, n in re.findall(r"marker=(\d+) .*?live_dynamic_arenas=(\d+)", stderr)}
    row("R4", blocks, f"alive={live.get('1001')}", f"after={live.get('1002')}")
    if live != {"1001": "1", "1002": "0"}:
        failed.append(f"R4 {blocks}: {live}")

(out / "runtime.tsv").write_text("\n".join(rows) + "\n")
print("FAILED:", failed)
print("BLOCKED:", blocked)
sys.exit(75 if blocked else bool(failed))
