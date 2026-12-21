#!/usr/bin/env python3
"""Self-check for tools/bench_adaptive_helper.py validation edge cases (#394)."""
from __future__ import annotations

import argparse
import io
import json
import os
import subprocess
import sys
import tempfile
from contextlib import redirect_stdout
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench_adaptive_helper as helper  # noqa: E402


META_LINE = "bork arena meta: allocator=small"
STATS_LINE = "bork arena stats: arenas=1 allocated_bytes=0 peak_live_bytes=0 peak_footprint_bytes=0"
GC_ZERO = "bork gc stats: mode=tracing k=1 work=0 collections=0 cause_forced=0 cause_eager=0 cause_active=0 cause_pressure=0 cause_pressure_empty=0"
GC_FIVE = "bork gc stats: mode=tracing k=1 work=0 collections=5 cause_forced=0 cause_eager=0 cause_active=5 cause_pressure=0 cause_pressure_empty=0"
TIMING_ZERO = "bork gc timing: status=ok analysis_ns=0 destroy_ns=0 reclaim_ns=0 pause_p50_ns=none pause_p95_ns=none pause_p99_ns=none pause_max_ns=none"
TIMING_FULL = "bork gc timing: status=ok analysis_ns=1 destroy_ns=2 reclaim_ns=1 pause_p50_ns=3 pause_p95_ns=4 pause_p99_ns=5 pause_max_ns=6"
RLAT_BASE = "bork gc timing: status=ok analysis_ns=1 destroy_ns=2 reclaim_ns=1 pause_p50_ns=3 pause_p95_ns=4 pause_p99_ns=5 pause_max_ns=6 prev_left_pending=0 first_gen_events=1 first_destroyed=2 coll_before_first_destroy=1"


def base_args(**kw: object) -> argparse.Namespace:
    d = dict(
        mode="accept",
        workload="w",
        binary="/bin/true",
        alloc="small",
        policy="tracing",
        runs=1,
        ops=1,
        expect_exit=0,
        expect_off_stdout=None,
        expect_gc_stdout=None,
        steady=False,
        rlat=False,
        check="none",
        k=None,
        work=None,
        expect_k=None,
        expect_work=None,
    )
    d.update(kw)
    return argparse.Namespace(**d)


def run_cell_mocked(args: argparse.Namespace, runs: list[tuple], steady: dict | None = None) -> tuple[int, dict]:
    buf = io.StringIO()
    with mock.patch.object(helper, "run_once", side_effect=runs):
        with mock.patch.object(helper, "run_steady_rss", return_value=steady):
            with redirect_stdout(buf):
                rc = helper.cmd_run_cell(args)
    return rc, json.loads(buf.getvalue())


def ok_mem(out: str = "ok\n", rss: int | None = 1000, gc: str = GC_FIVE) -> tuple:
    return (0, out, f"{META_LINE}\n{STATS_LINE}\n{gc}\n", 60_000_000, rss)


def ok_timing(out: str = "ok\n", gc: str = GC_FIVE, timing: str = TIMING_FULL) -> tuple:
    return (0, out, f"{gc}\n{timing}\n", 60_000_000, None)


def main() -> int:
    tp = (0, "ok\n", "", 60_000_000, None)

    # 1. Steady RSS failure after markers with >=20 samples must fail.
    rc, obj = run_cell_mocked(
        base_args(steady=True),
        [tp, ok_mem(), ok_timing()],
        steady={"rc": -6, "stdout": "bad\n", "stderr": "", "rss_steady_kb": 100, "steady_n": 20, "steady_duration_ns": 100_000_000},
    )
    assert rc == 1 and "steady exit -6" in obj["status"] and "steady stdout mismatch" in obj["status"], obj

    # 2. Memory run stdout mismatch with exit 0 must fail.
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(out="bad\n"), ok_timing()])
    assert rc == 1 and "memory stdout mismatch" in obj["status"], obj

    # 3. Timing run stdout mismatch with exit 0 must fail.
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(), ok_timing(out="bad\n")])
    assert rc == 1 and "timing stdout mismatch" in obj["status"], obj

    # 4. Missing peak RSS in accept must fail.
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(rss=None), ok_timing()])
    assert rc == 1 and "INCOMPLETE(rss_peak)" in obj["status"], obj

    # 5. Missing timing fields when collections > 0 must fail; `none` with collections == 0 passes.
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(), ok_timing(timing="bork gc timing: status=ok")])
    assert rc == 1 and "INCOMPLETE(timing_fields:" in obj["status"], obj
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(gc=GC_ZERO), ok_timing(gc=GC_ZERO, timing=TIMING_ZERO)])
    assert rc == 0 and obj["status"] == "ok", obj

    # 6. rlat validates both rlat_sp and rlat_ns strictly.
    for bad in [
        "rlat_sp=-1 rlat_ns=5",
        "rlat_sp=abc rlat_ns=5",
        "rlat_sp=none rlat_ns=5",
        "rlat_ns=5",
        "rlat_sp=1 rlat_ns=-1",
        "rlat_sp=1 rlat_ns=abc",
        "rlat_sp=1 rlat_ns=none",
        "rlat_sp=1",
    ]:
        rc, obj = run_cell_mocked(base_args(check="rlat", rlat=True), [tp, ok_mem(), ok_timing(timing=f"{RLAT_BASE} {bad}")])
        assert rc == 1 and "INCOMPLETE(rlat:" in obj["status"], (bad, obj)
    rc, obj = run_cell_mocked(base_args(check="rlat", rlat=True), [tp, ok_mem(), ok_timing(timing=f"{RLAT_BASE} rlat_sp=1 rlat_ns=5")])
    assert rc == 0 and obj["status"] == "ok", obj

    # 7. paired-diff: exit failure, wrong stdout, bad --denom, and removed --pairs.
    helper_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "bench_adaptive_helper.py")
    base_pd = [sys.executable, helper_path, "paired-diff", "--name", "p", "--op-bin", "/bin/true", "--ctl-bin", "/bin/true", "--alloc", "small", "--policy", "off", "--expect-stdout", ""]
    for bad_denom in ["0", "-1", "nan", "inf"]:
        r = subprocess.run([*base_pd, "--denom", bad_denom], capture_output=True, text=True)
        assert r.returncode == 2, (bad_denom, r.returncode, r.stderr)
    r = subprocess.run([*base_pd, "--denom", "1", "--pairs", "40"], capture_output=True, text=True)
    assert r.returncode == 2, (r.returncode, r.stderr)
    r = subprocess.run([sys.executable, helper_path, "paired-diff", "--name", "p", "--op-bin", "/bin/false", "--ctl-bin", "/bin/true", "--alloc", "small", "--policy", "off", "--denom", "1", "--expect-stdout", ""], capture_output=True, text=True)
    assert r.returncode == 1 and "FAIL(exit:" in r.stdout, (r.returncode, r.stdout)
    r = subprocess.run([*base_pd[:-1], "expected", "--denom", "1"], capture_output=True, text=True)
    assert r.returncode == 1 and "FAIL(stdout:" in r.stdout, (r.returncode, r.stdout)

    # 8. validate-survivors --mode accept rejects empty file and ctl-only file.
    with tempfile.TemporaryDirectory() as td:
        empty = os.path.join(td, "empty.jsonl")
        ctl_only = os.path.join(td, "ctl.jsonl")
        open(empty, "w").close()
        with open(ctl_only, "w") as fh:
            fh.write(json.dumps({"workload": "survivors_ctl_1", "alloc": "small", "policy": "off", "status": "ok", "snapshots": [{"marker": "1001", "live_dynamic_arenas": "1", "dynamic_small": "1", "dynamic_paged": "0", "class_live_bytes": "24"}]}) + "\n")
        for p in (empty, ctl_only):
            r = subprocess.run([sys.executable, helper_path, "validate-survivors", "--mode", "accept", "--jsonl", p], capture_output=True, text=True)
            assert r.returncode == 1, (p, r.returncode, r.stderr)

    print("test_bench_adaptive_helper: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
