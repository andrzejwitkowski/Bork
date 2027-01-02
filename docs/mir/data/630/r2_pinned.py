#!/usr/bin/env python3
"""#630: one controlled run of R2 on the executables `runtime.py` built last, every timed program pinned to one logical CPU.

r2_pinned.py EXECUTABLES OUT    under `scripts/guarded.sh bench`, nothing else building.
Loop, order, rounds, output check and limits are those of R2 in `runtime.py`; nothing is built and no system setting changes.
Fixed before the run:
* CPU: the first logical CPU of the lowest-numbered physical core of the fastest kind that is not the core of CPU 0. Only the
  timed program is put there (`sched_setaffinity`, as `taskset -c`); this harness keeps off that core and off its SMT sibling.
* BLOCKED, without measuring, if that CPU or its sibling is more than 5 % busy over 10 s.
* BLOCKED if over the timed runs the sibling is busy, or the CPU is busy with something else than the timed program, more than
  5 % of the time, or if |A/A| > 2.5 %. FAIL if head is more than 5 % slower than ref. No round is dropped or repeated."""
import hashlib
import os
import pathlib
import platform
import statistics
import subprocess
import sys
import time

CALLS, ROUNDS = 3_000_000, 9
LIMIT, NOISE, BUSY = 5, 2.5, 5

binaries, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
SYS = pathlib.Path("/sys/devices/system/cpu")
HZ = os.sysconf("SC_CLK_TCK")


def read(path):
    return path.read_text().strip() if path.exists() else "?"


def cpus_of(text):
    ends = [part.split("-") for part in text.split(",")]
    return tuple(c for e in ends for c in range(int(e[0]), int(e[-1]) + 1))


def busy():
    """Seconds each CPU has been busy since boot."""
    rows = (line.split() for line in open("/proc/stat") if line.startswith("cpu") and line[3] != " ")
    return {int(r[0][3:]): (sum(map(int, r[1:9])) - int(r[4]) - int(r[5])) / HZ for r in rows}


allowed = os.sched_getaffinity(0)
speed = {c: int(read(SYS / f"cpu{c}/cpufreq/cpuinfo_max_freq")) for c in allowed}
cores = {c: cpus_of(read(SYS / f"cpu{c}/topology/thread_siblings_list")) for c in allowed}
core = min(cores[c] for c in allowed if speed[c] == max(speed.values()) and 0 not in cores[c])
cpu, siblings = core[0], core[1:]
os.sched_setaffinity(0, allowed - set(core))

rows, text = [], []


def say(*values):
    text.append(" ".join(map(str, values)))
    print(text[-1], flush=True)


def finish(verdict, code):
    say("VERDICT:", verdict)
    (out / "runtime-r2-pinned.tsv").write_text("".join(r + "\n" for r in rows))
    (out / "runtime-r2-pinned.txt").write_text("".join(t + "\n" for t in text))
    sys.exit(code)


say("# command: scripts/guarded.sh bench timeout 1200 python3 -B docs/mir/data/630/r2_pinned.py target/630/runtime docs/mir/data/630")
say("date:", time.strftime("%FT%T%z"), "kernel:", platform.release())
say("cpu model:", next(l.split(":", 1)[1].strip() for l in open("/proc/cpuinfo") if l.startswith("model name")))
for kind in sorted(set(speed.values()), reverse=True):
    say(f"cores with max {kind} kHz:", sorted({cores[c] for c in allowed if speed[c] == kind}))
say("pinned to CPU:", cpu, "SMT siblings:", list(siblings), "harness on:", f"the {len(allowed) - len(core)} other CPUs")
freq = SYS / f"cpu{cpu}/cpufreq"
say("driver:", read(freq / "scaling_driver"), "governor:", read(freq / "scaling_governor"), "epp:", read(freq / "energy_performance_preference"), "boost:", read(SYS / "cpufreq/boost"))
say("load average before:", *os.getloadavg())
for name in ("r2-3-ref", "r2-3-head", "r2-7-ref", "r2-7-head"):
    say("sha256", name, hashlib.sha256((binaries / name).read_bytes()).hexdigest())

before = busy()
time.sleep(10)
after = busy()
idle = {c: 100 * (after[c] - before[c]) / 10 for c in core}
say("busy over 10 s before, %:", {c: round(v, 1) for c, v in idle.items()})
if max(idle.values()) > BUSY:
    finish("BLOCKED: the core is not idle before the run", 75)

env = {k: v for k, v in os.environ.items() if not k.startswith(("BORK_ARENA", "BORK_LEASE", "BORK_ADAPTIVE"))}


def run(exe, expect):
    """(seconds, CPU seconds of the program, busy seconds of the CPU and of its siblings while it ran)."""
    with open(out / "r2-pinned.out", "w+") as o, open(out / "r2-pinned.err", "w+") as err:
        a = busy()
        start = time.perf_counter()
        p = subprocess.Popen([str(exe)], env=env, stdout=o, stderr=err, preexec_fn=lambda: os.sched_setaffinity(0, {cpu}))
        _, status, usage = os.wait4(p.pid, 0)
        seconds = time.perf_counter() - start
        b = busy()
        p.returncode = os.waitstatus_to_exitcode(status)
        o.seek(0), err.seek(0)
        stdout, stderr = o.read(), err.read()
    assert p.returncode == 0, f"{exe}: {p.returncode}\n{stderr}"
    assert stdout == expect, f"{exe}: printed {stdout!r}, expected {expect!r}"
    return seconds, usage.ru_utime + usage.ru_stime, b[cpu] - a[cpu], sum(b[c] - a[c] for c in siblings)


def value(blocks):
    return sum(range(1, blocks - 1))


rows.append("gate\tblocks\tversion\tround\tseconds\tprogram_cpu_s\tcpu_busy_s\tsibling_busy_s")
medians, wall, other, beside = {}, 0.0, 0.0, 0.0
for blocks in (3, 7):
    exes = {v: binaries / f"r2-{blocks}-{v}" for v in ("ref", "head")}
    exes["again"] = exes["ref"]
    times = {v: [] for v in exes}
    for i in range(ROUNDS):
        order = list(exes) if i % 2 == 0 else list(exes)[::-1]
        for v in order:
            seconds, own, on_cpu, on_siblings = run(exes[v], f"{CALLS * value(blocks)}\n")
            times[v].append(seconds)
            wall, other, beside = wall + seconds, other + on_cpu - own, beside + on_siblings
            rows.append(f"R2\t{blocks}\t{v}\t{i}\t{seconds:.4f}\t{own:.4f}\t{on_cpu:.2f}\t{on_siblings:.2f}")
            print(rows[-1], flush=True)
    medians[blocks] = {v: statistics.median(t) for v, t in times.items()}

(out / "r2-pinned.out").unlink()
(out / "r2-pinned.err").unlink()
other_pct, beside_pct = 100 * max(other, 0) / wall, 100 * beside / (wall * max(len(siblings), 1))
say(f"over the timed runs: other work on CPU {cpu} {other_pct:.2f} %, siblings busy {beside_pct:.2f} % (limit {BUSY} % each)")
say("load average after:", *os.getloadavg())
blocked = [f"interference {max(other_pct, beside_pct):.1f} %"] if max(other_pct, beside_pct) > BUSY else []
failed = []
for blocks, m in medians.items():
    noise, change = 100 * (m["again"] / m["ref"] - 1), 100 * (m["head"] / m["ref"] - 1)
    say(f"R2 {blocks} blocks: median ref={m['ref']:.4f}s head={m['head']:.4f}s again={m['again']:.4f}s head/ref={change:+.1f}% A/A={noise:+.1f}%")
    if abs(noise) > NOISE:
        blocked.append(f"{blocks} blocks: A/A {noise:+.1f}%")
    elif change > LIMIT:
        failed.append(f"{blocks} blocks: {change:+.1f}%")
if blocked:
    finish(f"BLOCKED: {blocked}" + (f"; over the limit: {failed}" if failed else ""), 75)
if failed:
    finish(f"FAIL: {failed}", 1)
finish("PASS", 0)
