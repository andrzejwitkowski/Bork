#!/usr/bin/env python3
"""Standard-library helper for tools/bench_adaptive.sh (monotonic timing, steady RSS, stats & validation)."""
from __future__ import annotations

import argparse
import json
import os
import re
import statistics
import subprocess
import sys
import threading
import time


KV_RE = re.compile(r"([a-zA-Z_][a-zA-Z0-9_]*)=([^\s]+)")
SCRUB_ENV = (
    "BORK_ARENA_PAGED",
    "BORK_ADAPTIVE_GC",
    "BORK_ADAPTIVE_GC_EAGER",
    "BORK_ADAPTIVE_GC_K",
    "BORK_ADAPTIVE_GC_WORK",
    "BORK_ADAPTIVE_GC_TIMING",
    "BORK_ARENA_STATS",
    "BORK_ARENA_SNAPSHOT_ON",
    "BORK_LEASE_AUDIT",
)


def parse_prefixed_kv(text: str, prefix: str) -> list[dict[str, str]]:
    out = []
    for line in text.splitlines():
        if line.startswith(prefix):
            rest = line[len(prefix):]
            out.append(dict(KV_RE.findall(rest)))
    return out


def read_vmrss_kb(pid: int) -> int | None:
    try:
        with open(f"/proc/{pid}/status", "r", encoding="utf-8") as fh:
            for line in fh:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1])
    except (FileNotFoundError, ProcessLookupError, ValueError, OSError):
        return None
    return None


def median_mad(values: list[int | float]) -> tuple[float, float]:
    med = statistics.median(values)
    mad = statistics.median([abs(v - med) for v in values])
    return med, mad


def build_env(alloc: str, policy: str, k: str | None, work: str | None, stats: bool, timing: bool, snapshots: str | None) -> dict[str, str]:
    env = {key: val for key, val in os.environ.items() if key not in SCRUB_ENV}
    if alloc == "paged":
        env["BORK_ARENA_PAGED"] = "1"
    env["BORK_ADAPTIVE_GC"] = policy
    env["BORK_ADAPTIVE_GC_EAGER"] = "0"
    if k is not None:
        env["BORK_ADAPTIVE_GC_K"] = str(k)
    if work is not None:
        env["BORK_ADAPTIVE_GC_WORK"] = str(work)
    if timing:
        env["BORK_ADAPTIVE_GC_TIMING"] = "1"
    if stats:
        env["BORK_ARENA_STATS"] = "1"
    if snapshots:
        env["BORK_ARENA_SNAPSHOT_ON"] = snapshots
    return env


def run_once(binary: str, env: dict[str, str], use_time: bool = False) -> tuple[int, str, str, int, int | None]:
    t0 = time.perf_counter_ns()
    if use_time and os.path.exists("/usr/bin/time"):
        cmd = ["/usr/bin/time", "-f", "TIME_RSS_KB=%M", binary]
    else:
        cmd = [binary]
    proc = subprocess.run(cmd, env=env, capture_output=True, text=True)
    dt = time.perf_counter_ns() - t0
    rss = None
    stderr_lines = []
    for line in proc.stderr.splitlines():
        if line.startswith("TIME_RSS_KB="):
            try:
                rss = int(line.split("=", 1)[1])
            except ValueError:
                pass
        else:
            stderr_lines.append(line)
    return proc.returncode, proc.stdout, "\n".join(stderr_lines), dt, rss


def run_steady_rss(binary: str, env: dict[str, str]) -> dict:
    """Samples /proc/<pid>/status:VmRSS strictly between markers 1001 and 1002."""
    t_start = time.perf_counter_ns()
    proc = subprocess.Popen(
        [binary],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        bufsize=1,
    )
    events: dict[int, int] = {}
    samples: list[tuple[int, int]] = []
    stderr_buf: list[str] = []
    stdout_buf: list[str] = []
    done = threading.Event()

    def read_stdout() -> None:
        assert proc.stdout is not None
        for line in proc.stdout:
            stdout_buf.append(line)
            s = line.strip()
            if s in ("1000", "1001", "1002"):
                ts = time.perf_counter_ns()
                events[int(s)] = ts

    def read_stderr() -> None:
        assert proc.stderr is not None
        for line in proc.stderr:
            stderr_buf.append(line)

    def sampler() -> None:
        while not done.is_set():
            ts = time.perf_counter_ns()
            rss = read_vmrss_kb(proc.pid)
            if rss is not None:
                samples.append((ts, rss))
            time.sleep(0.005)

    t_out = threading.Thread(target=read_stdout, daemon=True)
    t_err = threading.Thread(target=read_stderr, daemon=True)
    t_smp = threading.Thread(target=sampler, daemon=True)
    t_out.start()
    t_err.start()
    t_smp.start()
    rc = proc.wait()
    done.set()
    t_out.join(timeout=2)
    t_err.join(timeout=2)
    t_smp.join(timeout=2)
    total_ns = time.perf_counter_ns() - t_start

    stderr_text = "".join(stderr_buf)
    stdout_text = "".join(stdout_buf)
    if 1001 not in events or 1002 not in events or events[1002] <= events[1001]:
        return {
            "rc": rc,
            "stdout": stdout_text,
            "stderr": stderr_text,
            "rss_steady_kb": "INCOMPLETE(steady_markers)",
            "steady_n": 0,
            "steady_duration_ns": 0,
            "total_ns": total_ns,
        }
    t1, t2 = events[1001], events[1002]
    margin = 1_000_000  # 1 ms margin inside marker boundaries
    inner = [rss for ts, rss in samples if (t1 + margin) <= ts <= (t2 - margin)]
    steady_dur = t2 - t1
    if len(inner) < 20:
        return {
            "rc": rc,
            "stdout": stdout_text,
            "stderr": stderr_text,
            "rss_steady_kb": f"INCOMPLETE(steady_samples:{len(inner)})",
            "steady_n": len(inner),
            "steady_duration_ns": steady_dur,
            "total_ns": total_ns,
        }
    return {
        "rc": rc,
        "stdout": stdout_text,
        "stderr": stderr_text,
        "rss_steady_kb": int(statistics.median(inner)),
        "steady_n": len(inner),
        "steady_duration_ns": steady_dur,
        "total_ns": total_ns,
    }


def validate_runtime(meta: dict[str, str], gc_stats: dict[str, str] | None, alloc: str, policy: str, expect_k: str | None, expect_work: str | None) -> list[str]:
    errs = []
    if meta.get("allocator") != alloc:
        errs.append(f"allocator mismatch: got {meta.get('allocator')!r}, want {alloc!r}")
    if policy == "off":
        if gc_stats is not None:
            errs.append("off mode printed bork gc stats")
    else:
        if gc_stats is None:
            errs.append("missing bork gc stats")
        else:
            if gc_stats.get("mode") != policy:
                errs.append(f"mode mismatch: got {gc_stats.get('mode')!r}, want {policy!r}")
            if expect_k is not None and gc_stats.get("k") != str(expect_k):
                errs.append(f"k mismatch: got {gc_stats.get('k')!r}, want {expect_k!r}")
            if expect_work is not None and gc_stats.get("work") != str(expect_work):
                errs.append(f"work mismatch: got {gc_stats.get('work')!r}, want {expect_work!r}")
            try:
                total = int(gc_stats["collections"])
                csum = sum(int(gc_stats[c]) for c in ("cause_forced", "cause_eager", "cause_active", "cause_pressure", "cause_pressure_empty"))
                if total != csum:
                    errs.append(f"collections={total} != cause_sum={csum}")
            except (KeyError, ValueError) as exc:
                errs.append(f"bad cause counters: {exc}")
    return errs


def cmd_run_cell(args: argparse.Namespace) -> int:
    # 1. Throughput runs (no timing, no snapshots)
    env_norm = build_env(args.alloc, args.policy, args.k, args.work, stats=False, timing=False, snapshots=None)
    times = []
    first_stdout = None
    for _ in range(args.runs):
        rc, out, err, dt, _ = run_once(args.binary, env_norm, use_time=False)
        if rc != args.expect_exit:
            print(json.dumps({"status": f"FAIL(exit:{rc})", "stderr": err}))
            return 1
        if first_stdout is None:
            first_stdout = out
        elif out != first_stdout:
            print(json.dumps({"status": "FAIL(stdout_variance)"}))
            return 1
        times.append(dt)
    med_ns, mad_ns = median_mad(times)
    ops_per_s = (args.ops * 1e9 / med_ns) if med_ns > 0 else 0.0

    # 2. Memory run (stats + snapshots + peak RSS, NO timing)
    snaps = "1000,1001,1002" if (args.steady or args.rlat or args.check in ("noalloc", "small_dead_cycle") or args.check.startswith("live_at_1002==")) else None
    env_mem = build_env(args.alloc, args.policy, args.k, args.work, stats=True, timing=False, snapshots=snaps)
    rc, _, mem_err, _, rss_peak_kb = run_once(args.binary, env_mem, use_time=True)
    if rc != args.expect_exit:
        print(json.dumps({"status": f"FAIL(mem_exit:{rc})", "stderr": mem_err}))
        return 1
    metas = parse_prefixed_kv(mem_err, "bork arena meta:")
    stats_lines = parse_prefixed_kv(mem_err, "bork arena stats:")
    gc_lines = parse_prefixed_kv(mem_err, "bork gc stats:")
    snap_lines = parse_prefixed_kv(mem_err, "bork arena snapshot:")
    if not metas or not stats_lines:
        print(json.dumps({"status": "FAIL(missing_arena_stats)"}))
        return 1
    meta = metas[-1]
    astats = stats_lines[-1]
    gc_st = gc_lines[-1] if gc_lines else None
    errs = validate_runtime(meta, gc_st, args.alloc, args.policy, args.expect_k, args.expect_work)

    # Validate timing absent in memory run
    if "bork gc timing:" in mem_err:
        errs.append("memory run emitted timing line")

    # Optional steady RSS run
    steady_info = {"rss_steady_kb": "na", "steady_n": 0, "steady_duration_ns": 0}
    if args.steady:
        env_st = build_env(args.alloc, args.policy, args.k, args.work, stats=True, timing=False, snapshots="1000,1001,1002")
        sres = run_steady_rss(args.binary, env_st)
        steady_info = {
            "rss_steady_kb": sres["rss_steady_kb"],
            "steady_n": sres["steady_n"],
            "steady_duration_ns": sres["steady_duration_ns"],
        }
        if args.mode == "accept" and isinstance(sres["rss_steady_kb"], str) and sres["rss_steady_kb"].startswith("INCOMPLETE"):
            errs.append(sres["rss_steady_kb"])

    # 3. Timing run (GC modes only)
    timing_st = None
    if args.policy != "off":
        env_t = build_env(args.alloc, args.policy, args.k, args.work, stats=True, timing=True, snapshots=None)
        rc_t, _, t_err, _, _ = run_once(args.binary, env_t, use_time=False)
        if rc_t != args.expect_exit:
            errs.append(f"timing exit {rc_t}")
        t_lines = parse_prefixed_kv(t_err, "bork gc timing:")
        if not t_lines:
            errs.append("missing bork gc timing")
        else:
            timing_st = t_lines[-1]
            if timing_st.get("status") != "ok":
                errs.append(timing_st.get("status", "INCOMPLETE(timing)"))

    # Workload-specific checks
    if args.check.startswith("reclaim>=") and args.policy != "off" and gc_st is not None:
        want = int(args.check.split(">=", 1)[1])
        got = int(gc_st.get("arenas_destroyed", "0"))
        if got < want:
            errs.append(f"reclaim {got} < {want}")
    elif args.check.startswith("live_at_1002==") and args.policy != "off":
        want = int(args.check.split("==", 1)[1])
        m2 = next((s for s in snap_lines if s.get("marker") == "1002"), None)
        if m2 is None:
            errs.append("INCOMPLETE(live_at_1002_snapshot)")
        else:
            got = int(m2["live_dynamic_arenas"])
            if got != want:
                errs.append(f"live_at_1002 {got} != {want}")
    elif args.check == "small_dead_cycle" and args.policy != "off":
        m2 = next((s for s in snap_lines if s.get("marker") == "1002"), None)
        if m2 is None:
            errs.append("INCOMPLETE(live_at_1002_snapshot)")
        elif int(m2["live_dynamic_arenas"]) != 100001:
            errs.append(f"live_at_1002 {m2['live_dynamic_arenas']} != 100001")
        if timing_st is None:
            errs.append("INCOMPLETE(small_dead_cycle_timing)")
        elif timing_st.get("first_destroyed") != "2":
            errs.append(f"first_destroyed {timing_st.get('first_destroyed')} != 2")
    elif args.check == "destroyed==0" and args.policy != "off" and gc_st is not None:
        got = int(gc_st.get("arenas_destroyed", "0"))
        if got != 0:
            errs.append(f"destroyed {got} != 0")
    elif args.check == "destroyed==2" and args.policy != "off" and gc_st is not None:
        got = int(gc_st.get("arenas_destroyed", "0"))
        if got != 2:
            errs.append(f"destroyed {got} != 2")
    elif args.check == "noalloc":
        m1 = next((s for s in snap_lines if s.get("marker") == "1001"), None)
        m2 = next((s for s in snap_lines if s.get("marker") == "1002"), None)
        if m1 and m2:
            delta = int(m2["allocated_bytes"]) - int(m1["allocated_bytes"])
            if delta != 0:
                errs.append(f"noalloc delta_allocated_bytes={delta}")
        else:
            errs.append("INCOMPLETE(noalloc_snapshots)")
    elif args.check.startswith("retention>="):
        want = int(args.check.split(">=", 1)[1])
        m1 = next((s for s in snap_lines if s.get("marker") == "1001"), None)
        m2 = next((s for s in snap_lines if s.get("marker") == "1002"), None)
        if m1 and m2:
            for s in (m1, m2):
                if int(s["live_dynamic_bytes"]) < want:
                    errs.append(f"retention marker {s['marker']} live_dynamic_bytes={s['live_dynamic_bytes']} < {want}")
        else:
            errs.append("INCOMPLETE(retention_snapshots)")
    elif args.check == "rlat" and args.policy != "off":
        if timing_st is None:
            errs.append("INCOMPLETE(rlat)")
        else:
            rlat_sp = timing_st.get("rlat_sp", "none")
            k_eff = int(gc_st["k"]) if gc_st else 0
            if (
                timing_st.get("prev_left_pending") != "0"
                or timing_st.get("first_gen_events") != "1"
                or timing_st.get("first_destroyed") != "2"
                or int(timing_st.get("coll_before_first_destroy", "0")) < 1
                or rlat_sp == "none"
            ):
                errs.append(
                    f"INCOMPLETE(rlat:prev={timing_st.get('prev_left_pending')},ev={timing_st.get('first_gen_events')},d={timing_st.get('first_destroyed')},before={timing_st.get('coll_before_first_destroy')},sp={rlat_sp})"
                )
            elif int(rlat_sp) > k_eff:
                errs.append(f"rlat_sp={rlat_sp} > K={k_eff}")

    expect_out = args.expect_off_stdout if args.policy == "off" else args.expect_gc_stdout
    if expect_out is not None and first_stdout is not None:
        want_out = expect_out.replace("\\n", "\n").strip()
        got_out = first_stdout.strip()
        if got_out != want_out:
            errs.append(f"stdout mismatch: got {got_out!r}, want {want_out!r}")

    if args.mode == "accept" and med_ns < 50_000_000:
        errs.append(f"INCOMPLETE(median_lt_50ms:{int(med_ns)})")

    result = {
        "workload": args.workload,
        "alloc": args.alloc,
        "policy": args.policy,
        "runs": args.runs,
        "median_ns": int(med_ns),
        "min_ns": min(times),
        "max_ns": max(times),
        "mad_ns": int(mad_ns),
        "ops_per_s": round(ops_per_s, 2),
        "rss_peak_kb": rss_peak_kb if rss_peak_kb is not None else "na",
        **steady_info,
        "meta": meta,
        "arena_stats": astats,
        "gc_stats": gc_st,
        "timing": timing_st,
        "snapshots": snap_lines,
        "status": "ok" if not errs else ";".join(errs),
    }
    print(json.dumps(result))
    return 0 if not errs else 1


def cmd_paired_diff(args: argparse.Namespace) -> int:
    env = build_env(args.alloc, args.policy, args.k, args.work, stats=False, timing=False, snapshots=None)
    diffs = []
    for i in range(args.pairs):
        if i % 2 == 0:
            _, _, _, t_op, _ = run_once(args.op_bin, env)
            _, _, _, t_ctl, _ = run_once(args.ctl_bin, env)
        else:
            _, _, _, t_ctl, _ = run_once(args.ctl_bin, env)
            _, _, _, t_op, _ = run_once(args.op_bin, env)
        diffs.append((t_op - t_ctl) / args.denom)
    sdiffs = sorted(diffs)
    med = statistics.median(sdiffs)
    lo = sdiffs[5] if len(sdiffs) >= 21 else sdiffs[0]
    hi = sdiffs[15] if len(sdiffs) >= 21 else sdiffs[-1]
    print(json.dumps({
        "pair": args.name,
        "alloc": args.alloc,
        "policy": args.policy,
        "pairs": args.pairs,
        "median_ns_diff": round(med, 3),
        "ci_lo_ns": round(lo, 3),
        "ci_hi_ns": round(hi, 3),
        "min_ns": round(sdiffs[0], 3),
        "max_ns": round(sdiffs[-1], 3),
    }))
    return 0


def cmd_validate_survivors(args: argparse.Namespace) -> int:
    rows: dict[tuple[str, str, str], dict] = {}
    with open(args.jsonl, "r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            obj = json.loads(line)
            if "workload" in obj and "alloc" in obj and "policy" in obj:
                rows[(obj["workload"], obj["alloc"], obj["policy"])] = obj

    errs = []
    for (wl, alloc, policy), s_row in sorted(rows.items()):
        m = re.fullmatch(r"survivors_(\d+)", wl)
        if not m:
            continue
        n = int(m.group(1))
        c_row = rows.get((f"survivors_ctl_{n}", alloc, policy))
        if c_row is None:
            if args.mode == "accept":
                errs.append(f"{wl}/{alloc}/{policy}: missing survivors_ctl_{n}")
            continue
        s1 = next((s for s in s_row.get("snapshots", []) if s.get("marker") == "1001"), None)
        c1 = next((s for s in c_row.get("snapshots", []) if s.get("marker") == "1001"), None)
        if not s1 or not c1:
            errs.append(f"{wl}/{alloc}/{policy}: INCOMPLETE(survivors_snapshot_1001)")
            continue
        d_live = int(s1["live_dynamic_arenas"]) - int(c1["live_dynamic_arenas"])
        if d_live != n:
            errs.append(f"{wl}/{alloc}/{policy}: d_live_dynamic_arenas={d_live} != {n}")
        if alloc == "small":
            d_small = int(s1["dynamic_small"]) - int(c1["dynamic_small"])
            d_paged = int(s1["dynamic_paged"]) - int(c1["dynamic_paged"])
            d_cls = int(s1["class_live_bytes"]) - int(c1["class_live_bytes"])
            if d_small != 10 * n or d_paged != 0 or d_cls != 16 * n:
                errs.append(f"{wl}/{alloc}/{policy}: d_small={d_small} d_paged={d_paged} d_class_live={d_cls} (want {10*n}, 0, {16*n})")
        else:
            d_paged = int(s1["dynamic_paged"]) - int(c1["dynamic_paged"])
            if d_paged != 10 * n:
                errs.append(f"{wl}/{alloc}/{policy}: d_paged={d_paged} != {10*n}")
    for e in errs:
        print(f"ERROR: {e}", file=sys.stderr)
    return 1 if errs else 0


def main() -> int:
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("run-cell")
    c.add_argument("--mode", required=True, choices=["smoke", "calib", "accept"])
    c.add_argument("--workload", required=True)
    c.add_argument("--binary", required=True)
    c.add_argument("--alloc", required=True, choices=["paged", "small"])
    c.add_argument("--policy", required=True, choices=["off", "rc", "rc-hybrid", "tracing"])
    c.add_argument("--runs", type=int, required=True)
    c.add_argument("--ops", type=float, required=True)
    c.add_argument("--expect-exit", type=int, default=0)
    c.add_argument("--expect-off-stdout", default=None)
    c.add_argument("--expect-gc-stdout", default=None)
    c.add_argument("--steady", action="store_true")
    c.add_argument("--rlat", action="store_true")
    c.add_argument("--check", default="none")
    c.add_argument("--k", default=None)
    c.add_argument("--work", default=None)
    c.add_argument("--expect-k", default=None)
    c.add_argument("--expect-work", default=None)
    c.set_defaults(func=cmd_run_cell)

    d = sub.add_parser("paired-diff")
    d.add_argument("--name", required=True)
    d.add_argument("--op-bin", required=True)
    d.add_argument("--ctl-bin", required=True)
    d.add_argument("--alloc", required=True, choices=["paged", "small"])
    d.add_argument("--policy", required=True, choices=["off", "rc", "rc-hybrid", "tracing"])
    d.add_argument("--pairs", type=int, default=21)
    d.add_argument("--denom", type=float, required=True)
    d.add_argument("--k", default=None)
    d.add_argument("--work", default=None)
    d.set_defaults(func=cmd_paired_diff)

    v = sub.add_parser("validate-survivors")
    v.add_argument("--mode", required=True, choices=["smoke", "calib", "accept"])
    v.add_argument("--jsonl", required=True)
    v.set_defaults(func=cmd_validate_survivors)

    args = p.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
