#!/usr/bin/env python3
"""Self-check and negative/regression tests for tools/bench_adaptive_helper.py and bench_adaptive.sh (#394)."""
from __future__ import annotations

import argparse
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import time
from contextlib import redirect_stdout
from unittest import mock

TOOLS_DIR = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, TOOLS_DIR)
import bench_adaptive_helper as helper  # noqa: E402

HELPER_PATH = os.path.join(TOOLS_DIR, "bench_adaptive_helper.py")
BENCH_SH = os.path.join(TOOLS_DIR, "bench_adaptive.sh")
MANIFEST_PATH = os.path.join(TOOLS_DIR, "bench_adaptive", "manifest.txt")
HASH_A = "a" * 64
HASH_B = "b" * 64
HASH_C = "c" * 64


def make_meta(alloc: str = "small", ab: int = 0, hb: int = 0) -> dict[str, str]:
    return {
        "peak_controls": "1",
        "controls_capacity": "1",
        "peak_controls_capacity": "1",
        "live_payloads": "0",
        "peak_payloads": "1",
        "class_reserved_bytes": "0",
        "class_live_bytes": "0",
        "drop_capacity_bytes": "0",
        "peak_drop_capacity_bytes": "0",
        "meta_bytes": "0",
        "dynamic_small": "0",
        "dynamic_paged": "0",
        "adaptive_backward": str(ab),
        "hidden_backward": str(hb),
        "allocator": alloc,
    }


def make_astats() -> dict[str, str]:
    return {
        "arenas": "1",
        "allocated_bytes": "0",
        "peak_live_bytes": "0",
        "peak_footprint_bytes": "0",
    }


def make_gc(
    mode: str = "tracing",
    k: str = "1",
    work: str = "0",
    timing: str = "0",
    collections: int = 5,
    blocked: int = 0,
    deferred: int = 0,
    activations: int | None = None,
    cause_active: int | None = None,
    cause_pressure: int = 0,
    cause_pressure_empty: int = 0,
    arenas_destroyed: int = 0,
) -> dict[str, str]:
    if activations is None:
        activations = 1 if (collections > 0 and (work != "0" or k == "1")) else 0
    if cause_active is None:
        cause_active = collections - cause_pressure - cause_pressure_empty
    return {
        "polls": str(collections + deferred + blocked),
        "counted_polls": str(collections + deferred),
        "blocked": str(blocked),
        "skipped": "0",
        "deferred": str(deferred),
        "activations": str(activations),
        "collections": str(collections),
        "arenas_destroyed": str(arenas_destroyed),
        "backward_seen": "1",
        "cause_forced": "0",
        "cause_eager": "0",
        "cause_active": str(cause_active),
        "cause_pressure": str(cause_pressure),
        "cause_pressure_empty": str(cause_pressure_empty),
        "mode": mode,
        "k": k,
        "work": work,
        "timing": timing,
    }


def make_timing(
    collections: int = 5,
    status: str = "ok",
    reclaim_ns: int = 1,
    destroy_ns: int = 2,
    gen_n: int | None = None,
    rlat_sp: str = "none",
    rlat_ns: str = "none",
    first_destroyed: int = 0,
    first_gen_events: int = 0,
    prev_left_pending: int = 0,
    coll_before: int = 0,
) -> dict[str, str]:
    if gen_n is None:
        gen_n = collections
    p = ("3", "4", "5", "6") if collections > 0 else ("none", "none", "none", "none")
    g = ("1", "1.000", "5") if gen_n > 0 else ("none", "none", "none")
    return {
        "status": status,
        "analysis_ns": "1",
        "destroy_ns": str(destroy_ns),
        "reclaim_ns": str(reclaim_ns),
        "pause_p50_ns": p[0],
        "pause_p95_ns": p[1],
        "pause_p99_ns": p[2],
        "pause_max_ns": p[3],
        "pause_n": str(collections),
        "pause_samples_bytes": "0",
        "gen_age_sp_max": g[0],
        "gen_age_sp_mean": g[1],
        "gen_age_ns_max": g[2],
        "gen_n": str(gen_n),
        "rlat_sp": rlat_sp,
        "rlat_ns": rlat_ns,
        "prev_left_pending": str(prev_left_pending),
        "first_gen_events": str(first_gen_events),
        "first_destroyed": str(first_destroyed),
        "coll_before_first_destroy": str(coll_before),
    }


def make_work(analyses: int = 5, kind: str = "full", at: str = "exit", members: int = 2, **over: str) -> dict[str, str]:
    d = {"at": at, "kind": kind, "pending": "0", "status": "ok", **{f: "0" for f in helper.WORK_U64_FIELDS}}
    d.update(analyses=str(analyses), members=str(analyses * members), **over)
    return d


def make_timing_work(analyses: int = 5, kind: str = "full", at: str = "exit", **over: str) -> dict[str, str]:
    d = {"at": at, "kind": kind, "status": "ok", **{f: "0" for f in helper.TIMING_WORK_U64_FIELDS}}
    d.update(new_set_observations=str(analyses), **over)
    return d


def make_epoch(at: str = "exit", timing: bool = False, epoch: int | None = 3, analyses: int = 5, **over: str) -> dict[str, str]:
    """A state the runtime can produce after `analyses` analyses: every one but the first compared, none changed."""
    d = {"at": at, **{f: "0" for f in helper.EPOCH_COUNTERS}, "epoch": "none", "stable_ns": "none", "observed_ns": "none"}
    if epoch is not None:
        d.update(epoch=str(epoch), gate_activations="1", invalidations=str(epoch - 1), invalidations_create=str(epoch - 1))
        d.update(comparable_analyses=str(max(analyses - 1, 0)), unchanged_analyses=str(max(analyses - 1, 0)))
        if timing:
            d.update(stable_ns="1", observed_ns="2")
    d.update(over)
    return d


def make_memo(gc: dict[str, str], at: str = "exit", noops: int = 0, **over: str) -> dict[str, str]:
    """The record that goes with `gc`: every collection a miss for want of a certificate, `noops` settled as Active."""
    times = {f: "none" if gc["timing"] == "0" else "0" for f in (*helper.MEMO_TIMES, *helper.PRUNE_TIMES)}
    d = {"at": at, **{f: "0" for f in (*helper.MEMO_COUNTERS, *helper.PRUNE_COUNTERS, *helper.PROPAGATION_COUNTERS, *helper.HINT_COUNTERS, *helper.BOUNDARY_COUNTERS)}, **times}
    d.update(certified_noop=str(noops), noop_active=str(noops), miss_none=gc["collections"])
    return d | over


def fmt_memo(d: dict[str, str]) -> str:
    """The two runtime lines of a memo record."""
    prune = {k if k in helper.PRUNE_TIMES else k.removeprefix("prune_"): v for k, v in d.items() if k.startswith("prune_")}
    memo = {k: v for k, v in d.items() if not k.startswith("prune_")}
    return fmt_kv("bork gc memo", memo) + "\n" + fmt_kv("bork gc prune", {"at": d["at"], **prune})


def memo_lines(gc: dict[str, str]) -> list[dict[str, str]]:
    return [make_memo(gc)] if gc["mode"] in helper.MEMO_POLICIES else []


def work_lines(gc: dict[str, str]) -> list[dict[str, str]]:
    return [make_work(int(gc.get("collections", "0"))), make_work(0, "incremental")]


def timing_work_lines(gc: dict[str, str]) -> list[dict[str, str]]:
    return [make_timing_work(int(gc.get("collections", "0"))), make_timing_work(0, "incremental")]


def make_snapshot(marker: str = "1001", **over: str) -> dict[str, str]:
    d = {
        "marker": marker,
        "class_pages": "1",
        "paged_active_pages": "0",
        "paged_spare_pages": "0",
        "paged_pool_arenas": "0",
        "large_bytes": "0",
        "live_dynamic_arenas": "0",
        "live_dynamic_bytes": "0",
        "class_live_bytes": "0",
        "allocated_bytes": "0",
        "dynamic_small": "0",
        "dynamic_paged": "0",
    }
    d.update(over)
    return d


def fmt_kv(prefix: str, d: dict[str, str]) -> str:
    return f"{prefix}: " + " ".join(f"{k}={v}" for k, v in d.items())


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
        expect_k="1",
        expect_work="0",
        bork_sha256=HASH_A,
        lib_sha256=HASH_B,
        budget_exhausted=False,
        layout=None,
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


def ok_mem(
    out: str = "ok\n",
    rss: int | None = 1000,
    meta: dict[str, str] | None = None,
    astats: dict[str, str] | None = None,
    gc: dict[str, str] | None = None,
    snaps: list[dict[str, str]] | None = None,
    extra: str = "",
) -> tuple:
    lines = [
        fmt_kv("bork arena meta", meta if meta is not None else make_meta()),
        fmt_kv("bork arena stats", astats if astats is not None else make_astats()),
    ]
    gc = gc if gc is not None else make_gc(timing="0")
    lines.append(fmt_kv("bork gc stats", gc))
    lines.extend(fmt_kv("bork gc work", d) for d in work_lines(gc))
    lines.append(fmt_kv("bork gc epoch", make_epoch(analyses=int(gc.get("collections", "0")))))
    lines.extend(fmt_memo(d) for d in memo_lines(gc))
    for s in snaps or []:
        lines.append(fmt_kv("bork arena snapshot", s))
    if extra:
        lines.append(extra)
    return (0, out, "\n".join(lines) + "\n", 60_000_000, rss)


def ok_timing(
    out: str = "ok\n",
    meta: dict[str, str] | None = None,
    astats: dict[str, str] | None = None,
    gc: dict[str, str] | None = None,
    timing: dict[str, str] | None = None,
    extra: str = "",
) -> tuple:
    gc = gc if gc is not None else make_gc(timing="1")
    lines = [
        *(fmt_kv("bork gc work", d) for d in work_lines(gc)),
        *(fmt_kv("bork gc timing-work", d) for d in timing_work_lines(gc)),
        fmt_kv("bork arena meta", meta if meta is not None else make_meta()),
        fmt_kv("bork arena stats", astats if astats is not None else make_astats()),
        fmt_kv("bork gc stats", gc),
        fmt_kv("bork gc timing", timing if timing is not None else make_timing()),
        fmt_kv("bork gc epoch", make_epoch(timing=True, analyses=int(gc.get("collections", "0")))),
        *(fmt_memo(d) for d in memo_lines(gc)),
    ]
    if extra:
        lines.append(extra)
    return (0, out, "\n".join(lines) + "\n", 60_000_000, None)


def make_layout(layout: str = "default", resolved: str | None = None, **change: object) -> dict:
    resolved = resolved or ("none" if layout == "default" else layout)
    pgo = "pgo" in resolved
    return {
        "requested": layout, "resolved": resolved, "effective": resolved, "strict": "true", "skipped": "none", "pgo_profile_status": "COMPATIBLE", "pgo_profile_sha3_256": HASH_C,
        "runtime_sha256": HASH_B, "runtime_origin": "build.rs, pgo" if pgo else "build.rs", "runtime_codegen_units": "1" if pgo else "default",
        "runtime_rustc": "rustc 1", "target": "x86_64", "target_cpu": "znver5", "compiler_llvm": "23.1.3", "linker": "GNU ld", "artifact_sha256": HASH_A,
        **change,
    }


def make_accept_row(
    wl: str,
    alloc: str,
    policy: str,
    k: str = "1",
    work: str = "0",
    bork_hash: str = HASH_A,
    lib_hash: str = HASH_B,
) -> dict:
    is_steady = wl in helper.STEADY_WORKLOADS
    meta = make_meta(alloc=alloc)
    gc = None if policy == "off" else make_gc(mode=policy, k=k, work=work, timing="0")
    t_meta = None if policy == "off" else make_meta(alloc=alloc)
    t_gc = None if policy == "off" else make_gc(mode=policy, k=k, work=work, timing="1")
    timing = None if policy == "off" else make_timing()
    return {
        "workload": wl,
        "alloc": alloc,
        "policy": policy,
        "steady": is_steady,
        "runs": 5,
        "raw_ns": [60_000_000] * 5,
        **{f: "x" for f in helper.PROVENANCE_FIELDS},
        "schema_version": helper.SCHEMA_VERSION,
        "binary_sha256": HASH_A,
        "layout": make_layout(runtime_sha256=lib_hash),
        "gc_work": [] if policy == "off" else work_lines(gc),
        "timing_work": [] if policy == "off" else timing_work_lines(t_gc),
        "timing_run_work": [] if policy == "off" else work_lines(t_gc),
        "gc_epoch": [] if policy == "off" else [make_epoch(analyses=int(gc["collections"]))],
        "timing_epoch": [] if policy == "off" else [make_epoch(timing=True, analyses=int(t_gc["collections"]))],
        "gc_memo": [] if policy == "off" else memo_lines(gc),
        "timing_memo": [] if policy == "off" else memo_lines(t_gc),
        "median_ns": 60_000_000,
        "min_ns": 55_000_000,
        "max_ns": 65_000_000,
        "mad_ns": 1_000_000,
        "ops_per_s": 1000.0,
        "rss_peak_kb": 4096,
        "rss_steady_kb": 2048 if is_steady else "na",
        "steady_n": 25 if is_steady else 0,
        "steady_duration_ns": 200_000_000 if is_steady else 0,
        "meta": meta,
        "arena_stats": make_astats(),
        "gc_stats": gc,
        "timing_meta": t_meta,
        "timing_gc_stats": t_gc,
        "timing": timing,
        "snapshots": [],
        "bork_sha256": bork_hash,
        "lib_sha256": lib_hash,
        "status": "ok",
    }


def make_full_rows(k: str = "1", work: str = "0") -> list[dict]:
    manifest = helper.load_manifest(MANIFEST_PATH)
    return [
        make_accept_row(wl, alloc, policy, k=k, work=work)
        for wl in manifest
        for alloc in helper.EXPECTED_ALLOCS
        for policy in helper.EXPECTED_POLICIES
    ]


def make_historical(rows: list[dict], schema: int | None = 9) -> list[dict]:
    """The rows as a harness from before the layouts wrote them. Paired differences had no schema."""
    for row in rows:
        row.pop("layout", None)
        row.pop("ctl_layout", None)
        row["schema_version"] = schema
        if "pair" in row:
            del row["schema_version"]
    return rows


def make_paired_rows(resolution: str = "resolved") -> list[dict]:
    out = []
    for pair in helper.EXPECTED_PAIRED_DIFFS:
        for alloc in helper.EXPECTED_ALLOCS:
            for policy in helper.EXPECTED_POLICIES:
                out.append({
                    "pair": pair,
                    "alloc": alloc,
                    "policy": policy,
                    "schema_version": helper.SCHEMA_VERSION,
                    "layout": make_layout(),
                    "ctl_layout": make_layout(),
                    "pairs": helper.PAIRED_DIFF_PAIRS,
                    "raw_diffs_ns": [10.0] * helper.PAIRED_DIFF_PAIRS if resolution == "resolved" else [-1.0] * 10 + [1.0] * 11,
                    "execution_status": "ok",
                    "resolution": resolution,
                    "status": "ok" if resolution == "resolved" else "INCOMPLETE(unresolved)",
                })
    return out


def write_jsonl(path: str, rows: list[dict], header: str | None = None) -> None:
    with open(path, "w", encoding="utf-8") as fh:
        if header:
            fh.write(header + "\n")
        for r in rows:
            fh.write(json.dumps(r) + "\n")


def run_validate_accept(
    rows_path: str,
    expect_k: str = "1",
    expect_work: str = "0",
    bork_hash: str = HASH_A,
    lib_hash: str = HASH_B,
    bork_hash_post: str | None = HASH_A,
    lib_hash_post: str | None = HASH_B,
    paired_path: str | None = None,
    require_paired: bool = False,
    layout: str | None = "default",
) -> subprocess.CompletedProcess[str]:
    cmd = [
        sys.executable, HELPER_PATH, "validate-accept",
        "--manifest", MANIFEST_PATH,
        "--jsonl", rows_path,
        "--expect-k", expect_k,
        "--expect-work", expect_work,
        "--bork-sha256", bork_hash,
        "--lib-sha256", lib_hash,
    ]
    if layout is not None:
        cmd += ["--layout", layout]
    if bork_hash_post is not None:
        cmd += ["--bork-sha256-post", bork_hash_post]
    if lib_hash_post is not None:
        cmd += ["--lib-sha256-post", lib_hash_post]
    if paired_path is not None:
        cmd += ["--paired-diff-jsonl", paired_path]
    if require_paired:
        cmd.append("--require-paired-diff")
    return subprocess.run(cmd, capture_output=True, text=True)


def test_run_cell_invariants() -> None:
    tp = (0, "ok\n", "", 60_000_000, None)

    # 1. Steady RSS failure after markers with >=20 samples must fail.
    rc, obj = run_cell_mocked(
        base_args(steady=True),
        [tp, ok_mem(snaps=[make_snapshot("1001"), make_snapshot("1002")]), ok_timing()],
        steady={"rc": -6, "stdout": "bad\n", "stderr": "", "rss_steady_kb": 100, "steady_n": 20, "steady_duration_ns": 100_000_000},
    )
    assert rc == 1 and "steady exit -6" in obj["status"] and "steady stdout mismatch" in obj["status"], obj

    # 2. Memory and timing stdout mismatch with exit 0 must fail.
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(out="bad\n"), ok_timing()])
    assert rc == 1 and "memory stdout mismatch" in obj["status"], obj
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(), ok_timing(out="bad\n")])
    assert rc == 1 and "timing stdout mismatch" in obj["status"], obj

    # 3. Missing peak RSS in accept must fail.
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(rss=None), ok_timing()])
    assert rc == 1 and "INCOMPLETE(rss_peak)" in obj["status"], obj

    # 4. Missing timing fields when collections > 0 must fail; `none` with collections == 0 passes.
    rc, obj = run_cell_mocked(
        base_args(),
        [tp, ok_mem(), ok_timing(timing={"status": "ok"})],
    )
    assert rc == 1 and "INCOMPLETE(timing_missing:" in obj["status"], obj
    rc, obj = run_cell_mocked(
        base_args(),
        [tp, ok_mem(gc=make_gc(collections=0, timing="0")), ok_timing(gc=make_gc(collections=0, timing="1"), timing=make_timing(collections=0))],
    )
    assert rc == 0 and obj["status"] == "ok", obj

    # 5. Missing timing field when collections == 0 must fail (never treated as na/0).
    t_missing_p50 = make_timing(collections=0)
    del t_missing_p50["pause_p50_ns"]
    rc, obj = run_cell_mocked(
        base_args(),
        [tp, ok_mem(gc=make_gc(collections=0, timing="0")), ok_timing(gc=make_gc(collections=0, timing="1"), timing=t_missing_p50)],
    )
    assert rc == 1 and "INCOMPLETE(timing_missing:pause_p50_ns)" in obj["status"], obj

    # 6. reclaim_ns > destroy_ns must fail.
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(), ok_timing(timing=make_timing(reclaim_ns=10, destroy_ns=5))])
    assert rc == 1 and "reclaim_ns=10 > destroy_ns=5" in obj["status"], obj

    # 7. blocked != 0 must fail in both memory and timing runs.
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(gc=make_gc(blocked=1, timing="0")), ok_timing()])
    assert rc == 1 and "blocked=1 != 0" in obj["status"], obj
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(), ok_timing(gc=make_gc(blocked=2, timing="1"))])
    assert rc == 1 and "blocked=2 != 0" in obj["status"], obj

    # 8. Cause sum mismatch and missing cause field must fail.
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(gc=make_gc(collections=5, cause_active=4, timing="0")), ok_timing()])
    assert rc == 1 and "cause_sum=4" in obj["status"], obj
    bad_gc = make_gc(timing="0")
    del bad_gc["cause_active"]
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(gc=bad_gc), ok_timing()])
    assert rc == 1 and "missing gc_stats.cause_active" in obj["status"], obj

    # 9. Missing backward lease counters in meta must fail (both off and GC).
    bad_meta = make_meta()
    del bad_meta["hidden_backward"]
    rc, obj = run_cell_mocked(base_args(), [tp, ok_mem(meta=bad_meta), ok_timing()])
    assert rc == 1 and "missing meta.hidden_backward" in obj["status"], obj
    bad_meta2 = make_meta()
    del bad_meta2["adaptive_backward"]
    rc, obj = run_cell_mocked(base_args(policy="off"), [tp, (0, "ok\n", f"{fmt_kv('bork arena meta', bad_meta2)}\n{fmt_kv('bork arena stats', make_astats())}\n", 60_000_000, 1000)])
    assert rc == 1 and "missing meta.adaptive_backward" in obj["status"], obj

    # 10. Memory / timing config mismatch must fail.
    rc, obj = run_cell_mocked(
        base_args(expect_k="256", expect_work="64"),
        [tp, ok_mem(gc=make_gc(k="256", work="64", timing="0")), ok_timing(gc=make_gc(k="1", work="64", timing="1"))],
    )
    assert rc == 1 and "memory/timing config mismatch on k" in obj["status"], obj
    rc, obj = run_cell_mocked(
        base_args(),
        [tp, ok_mem(meta=make_meta(ab=2, hb=1)), ok_timing(meta=make_meta(ab=2, hb=0))],
    )
    assert rc == 1 and "memory/timing hidden_backward mismatch" in obj["status"], obj
    rc, obj = run_cell_mocked(
        base_args(),
        [tp, ok_mem(gc=make_gc(timing="1")), ok_timing()],
    )
    assert rc == 1 and "timing flag mismatch" in obj["status"], obj

    # 11. WORK=0 rollback invariants (K=1 vs K>1).
    rc, obj = run_cell_mocked(
        base_args(expect_k="1", expect_work="0"),
        [tp, ok_mem(gc=make_gc(k="1", work="0", cause_pressure_empty=1, cause_active=4, timing="0")), ok_timing()],
    )
    assert rc == 1 and "WORK=0 rollback violation" in obj["status"], obj
    rc, obj = run_cell_mocked(
        base_args(expect_k="1", expect_work="0"),
        [tp, ok_mem(gc=make_gc(k="1", work="0", cause_pressure=1, cause_active=4, timing="0")), ok_timing()],
    )
    assert rc == 1 and "WORK=0 rollback violation (K=1)" in obj["status"], obj
    rc, obj = run_cell_mocked(
        base_args(expect_k="10", expect_work="0"),
        [tp, ok_mem(gc=make_gc(k="10", work="0", activations=1, cause_active=1, cause_pressure=4, timing="0")), ok_timing(gc=make_gc(k="10", work="0", activations=0, cause_active=0, cause_pressure=5, timing="1"))],
    )
    assert rc == 1 and "WORK=0 rollback violation (K=10)" in obj["status"], obj
    rc, obj = run_cell_mocked(
        base_args(expect_k="10", expect_work="0"),
        [tp, ok_mem(gc=make_gc(k="10", work="0", deferred=1, activations=0, cause_active=0, cause_pressure=5, timing="0")), ok_timing(gc=make_gc(k="10", work="0", activations=0, cause_active=0, cause_pressure=5, timing="1"))],
    )
    assert rc == 1 and "deferred=1" in obj["status"], obj
    rc, obj = run_cell_mocked(
        base_args(expect_k="10", expect_work="0"),
        [tp, ok_mem(gc=make_gc(k="10", work="0", activations=0, cause_active=0, cause_pressure=5, timing="0")), ok_timing(gc=make_gc(k="10", work="0", activations=0, cause_active=0, cause_pressure=5, timing="1"))],
    )
    assert rc == 0 and obj["status"] == "ok", obj

    # 12. Missing arenas_destroyed must fail reclaim check explicitly (not default to 0).
    gc_no_dest = make_gc(timing="0")
    del gc_no_dest["arenas_destroyed"]
    rc, obj = run_cell_mocked(base_args(check="reclaim>=0"), [tp, ok_mem(gc=gc_no_dest), ok_timing()])
    assert rc == 1 and "missing gc_stats.arenas_destroyed" in obj["status"], obj

    # 13. Steady marker order / duplicate / missing validation.
    assert helper.validate_steady_markers([(1000, 1), (1001, 2), (1002, 5)])[2] is None
    assert "missing" in (helper.validate_steady_markers([(1001, 2)])[2] or "")
    assert "duplicate_1001" in (helper.validate_steady_markers([(1001, 2), (1001, 3), (1002, 5)])[2] or "")
    assert "order" in (helper.validate_steady_markers([(1002, 2), (1001, 5)])[2] or "")
    assert "order_1000" in (helper.validate_steady_markers([(1001, 2), (1000, 3), (1002, 5)])[2] or "")

    # 14. rlat validates both rlat_sp and rlat_ns strictly.
    for sp, ns in [
        ("-1", "5"), ("abc", "5"), ("none", "5"),
        ("1", "-1"), ("1", "abc"), ("1", "none"),
    ]:
        t = make_timing(rlat_sp=sp, rlat_ns=ns, first_destroyed=2, first_gen_events=1, coll_before=1)
        rc, obj = run_cell_mocked(base_args(check="rlat", rlat=True), [tp, ok_mem(), ok_timing(timing=t)])
        assert rc == 1 and "INCOMPLETE(rlat:" in obj["status"], (sp, ns, obj)
    t_ok = make_timing(rlat_sp="1", rlat_ns="5", first_destroyed=2, first_gen_events=1, coll_before=1)
    rc, obj = run_cell_mocked(base_args(check="rlat", rlat=True), [tp, ok_mem(), ok_timing(timing=t_ok)])
    assert rc == 0 and obj["status"] == "ok", obj


def test_paired_diff_and_retry() -> None:
    # CLI edge cases: bad denom, removed --pairs, exit error, stdout mismatch.
    base_pd = [sys.executable, HELPER_PATH, "paired-diff", "--name", "p", "--op-bin", "/bin/true", "--ctl-bin", "/bin/true", "--alloc", "small", "--policy", "off", "--expect-stdout", ""]
    for bad_denom in ["0", "-1", "nan", "inf"]:
        r = subprocess.run([*base_pd, "--denom", bad_denom], capture_output=True, text=True)
        assert r.returncode == 2, (bad_denom, r.returncode, r.stderr)
    r = subprocess.run([*base_pd, "--denom", "1", "--pairs", "40"], capture_output=True, text=True)
    assert r.returncode == 2, (r.returncode, r.stderr)
    r = subprocess.run([sys.executable, HELPER_PATH, "paired-diff", "--name", "p", "--op-bin", "/bin/false", "--ctl-bin", "/bin/true", "--alloc", "small", "--policy", "off", "--denom", "1", "--expect-stdout", ""], capture_output=True, text=True)
    assert r.returncode == 1 and "FAIL(exit:" in r.stdout and json.loads(r.stdout)["resolution"] == "none", r.stdout
    r = subprocess.run([*base_pd[:-1], "expected", "--denom", "1"], capture_output=True, text=True)
    assert r.returncode == 1 and "FAIL(stdout:" in r.stdout, (r.returncode, r.stdout)

    # Resolved positive interval (6th..16th strictly > 0).
    seq_pos = []
    for i in range(21):
        if i % 2 == 0:
            seq_pos.extend([(0, "10\n", "", 200, None), (0, "10\n", "", 100, None)])
        else:
            seq_pos.extend([(0, "10\n", "", 100, None), (0, "10\n", "", 200, None)])
    with mock.patch.object(helper, "run_once", side_effect=seq_pos):
        rc, res = helper.run_paired_diff("p", "op", "ctl", "small", "off", 10.0, "10")
    assert rc == 0 and res["execution_status"] == "ok" and res["resolution"] == "resolved" and res["status"] == "ok", res
    assert res["median_ns_diff"] == 10.0 and len(res["raw_diffs_ns"]) == 21 and res["ci_lo_ns"] == 10.0 and res["ci_hi_ns"] == 10.0, res

    # Resolved negative interval MUST stay negative (never clamped to 0).
    seq_neg = []
    for i in range(21):
        if i % 2 == 0:
            seq_neg.extend([(0, "10\n", "", 100, None), (0, "10\n", "", 250, None)])
        else:
            seq_neg.extend([(0, "10\n", "", 250, None), (0, "10\n", "", 100, None)])
    with mock.patch.object(helper, "run_once", side_effect=seq_neg):
        rc, res = helper.run_paired_diff("p", "op", "ctl", "small", "off", 10.0, "10")
    assert rc == 0 and res["execution_status"] == "ok" and res["resolution"] == "resolved", res
    assert res["median_ns_diff"] == -15.0 and res["ci_lo_ns"] == -15.0 and res["ci_hi_ns"] == -15.0, res

    # Unresolved interval spanning zero: execution_status=ok, resolution=unresolved, status=INCOMPLETE(unresolved), rc=1.
    seq_unres = []
    for i in range(21):
        dt_op, dt_ctl = (200, 100) if i < 11 else (100, 200)
        if i % 2 == 0:
            seq_unres.extend([(0, "10\n", "", dt_op, None), (0, "10\n", "", dt_ctl, None)])
        else:
            seq_unres.extend([(0, "10\n", "", dt_ctl, None), (0, "10\n", "", dt_op, None)])
    with mock.patch.object(helper, "run_once", side_effect=seq_unres):
        rc, res = helper.run_paired_diff("p", "op", "ctl", "small", "off", 10.0, "10")
    assert rc == 1 and res["execution_status"] == "ok" and res["resolution"] == "unresolved" and res["status"] == "INCOMPLETE(unresolved)", res
    assert res["ci_lo_ns"] < 0.0 < res["ci_hi_ns"] and len(res["raw_diffs_ns"]) == 21, res

    # Retry mechanism: escalates scale on unresolved and succeeds when resolved.
    built_scales: list[int] = []

    def fake_build(_bork: str, _lib: str, _op: str, _ctl: str, l: int, _td: str, _layout: str | None) -> tuple[str, str]:
        built_scales.append(l)
        return ("op", "ctl")

    def fake_pd(_name, _op, _ctl, _alloc, _policy, _denom, _exp, k=None, work=None, scale_l=None):
        if scale_l < 200:
            return 1, {"pair": "p", "alloc": "small", "policy": "off", "scale_l": scale_l, "execution_status": "ok", "resolution": "unresolved", "status": "INCOMPLETE(unresolved)", "median_ns_diff": 0.5, "ci_lo_ns": -1.0, "ci_hi_ns": 2.0}
        return 0, {"pair": "p", "alloc": "small", "policy": "off", "scale_l": scale_l, "execution_status": "ok", "resolution": "resolved", "status": "ok", "median_ns_diff": 5.0, "ci_lo_ns": 4.0, "ci_hi_ns": 6.0}

    args_retry = argparse.Namespace(
        name="p", op_src="a", ctl_src="b", bork="b", runtime_lib="l", alloc="small", policy="off",
        denom_mult=1.0, expect_stdout_expr="@L@", initial_l=100, scale_factor=2, max_l=800, max_attempts=3, k=None, work=None, layout=None,
    )
    buf = io.StringIO()
    with mock.patch.object(helper, "build_pair_binaries", side_effect=fake_build):
        with mock.patch.object(helper, "run_paired_diff", side_effect=fake_pd):
            with redirect_stdout(buf):
                rc = helper.cmd_paired_diff_retry(args_retry)
    out = json.loads(buf.getvalue())
    assert rc == 0 and built_scales == [100, 200] and out["resolution"] == "resolved" and len(out["attempts"]) == 2, (rc, built_scales, out)

    # Retry mechanism: exhausts max_attempts and returns INCOMPLETE(unresolved).
    built_scales.clear()
    buf = io.StringIO()
    args_exhaust = argparse.Namespace(**{**vars(args_retry), "initial_l": 10, "max_l": 100, "max_attempts": 2})
    with mock.patch.object(helper, "build_pair_binaries", side_effect=fake_build):
        with mock.patch.object(helper, "run_paired_diff", side_effect=fake_pd):
            with redirect_stdout(buf):
                rc = helper.cmd_paired_diff_retry(args_exhaust)
    out = json.loads(buf.getvalue())
    assert rc == 1 and built_scales == [10, 20] and out["status"] == "INCOMPLETE(unresolved)" and len(out["attempts"]) == 2, (rc, built_scales, out)


def test_accept_mode_negative_cases() -> None:
    with tempfile.TemporaryDirectory() as td:
        # Valid full 256-cell matrix + valid 16 paired-diff results passes.
        full = make_full_rows()
        ok_path = os.path.join(td, "ok.jsonl")
        pd_ok_path = os.path.join(td, "pd_ok.jsonl")
        pd_unres_path = os.path.join(td, "pd_unres.jsonl")
        header = f"# bench_adaptive mode=accept runs=5 bork_sha256={HASH_A} lib_sha256={HASH_B}"
        write_jsonl(ok_path, full, header=header)
        write_jsonl(pd_ok_path, make_paired_rows("resolved"))
        write_jsonl(pd_unres_path, make_paired_rows("unresolved"))

        r = run_validate_accept(ok_path, paired_path=pd_ok_path, require_paired=True)
        assert r.returncode == 0, r.stderr

        # 1. Missing workload.
        p = os.path.join(td, "missing_wl.jsonl")
        write_jsonl(p, [row for row in full if row["workload"] != "adaptive_chain"])
        r = run_validate_accept(p)
        assert r.returncode == 1 and "missing workloads" in r.stderr, r.stderr

        # 2. Missing single configuration cell.
        p = os.path.join(td, "missing_cell.jsonl")
        write_jsonl(p, full[:-1])
        r = run_validate_accept(p)
        assert r.returncode == 1 and "missing configurations/cells" in r.stderr, r.stderr

        # 3. Duplicate cell (even with total count == 256 by dropping another).
        p = os.path.join(td, "dup.jsonl")
        write_jsonl(p, full[:-1] + [full[0]])
        r = run_validate_accept(p)
        assert r.returncode == 1 and "duplicate cell" in r.stderr, r.stderr

        # 4. Unknown cell.
        p = os.path.join(td, "unknown.jsonl")
        write_jsonl(p, full[:-1] + [make_accept_row("rogue_workload", "small", "off")])
        r = run_validate_accept(p)
        assert r.returncode == 1 and "unknown cell" in r.stderr, r.stderr

        # 5. Missing status.
        p = os.path.join(td, "missing_status.jsonl")
        rows = [dict(x) for x in full]
        del rows[0]["status"]
        write_jsonl(p, rows)
        r = run_validate_accept(p)
        assert r.returncode == 1 and "invalid or missing status" in r.stderr, r.stderr

        # 6. Invalid status.
        p = os.path.join(td, "bad_status.jsonl")
        rows = [dict(x) for x in full]
        rows[0]["status"] = "FAIL(exit:1)"
        write_jsonl(p, rows)
        r = run_validate_accept(p)
        assert r.returncode == 1 and "invalid or missing status" in r.stderr, r.stderr

        # 7. INCOMPLETE marker anywhere.
        p = os.path.join(td, "incomplete.jsonl")
        rows = [dict(x) for x in full]
        rows[0]["rss_steady_kb"] = "INCOMPLETE(steady_samples:5)"
        write_jsonl(p, rows)
        r = run_validate_accept(p)
        assert r.returncode == 1 and "INCOMPLETE" in r.stderr, r.stderr

        # 8. Runtime config mismatch (wrong K/WORK).
        p = os.path.join(td, "bad_k.jsonl")
        write_jsonl(p, make_full_rows(k="256", work="64"))
        r = run_validate_accept(p, expect_k="1", expect_work="0")
        assert r.returncode == 1 and "k mismatch" in r.stderr and "work mismatch" in r.stderr, r.stderr

        # 9. Artifact hash mismatch (post hash, header hash, row hash).
        r = run_validate_accept(ok_path, bork_hash_post=HASH_C)
        assert r.returncode == 1 and "bork_sha256 mismatch" in r.stderr, r.stderr
        p = os.path.join(td, "bad_hdr_hash.jsonl")
        write_jsonl(p, full, header=f"# bench_adaptive mode=accept runs=5 bork_sha256={HASH_C} lib_sha256={HASH_B}")
        r = run_validate_accept(p)
        assert r.returncode == 1 and "header bork_sha256 mismatch" in r.stderr, r.stderr
        p = os.path.join(td, "bad_row_hash.jsonl")
        rows = [dict(x) for x in full]
        rows[0]["lib_sha256"] = HASH_C
        write_jsonl(p, rows)
        r = run_validate_accept(p)
        assert r.returncode == 1 and "row lib_sha256 mismatch" in r.stderr, r.stderr

        # 10. Unresolved paired-diff or missing paired-diff fails accept.
        r = run_validate_accept(ok_path, paired_path=pd_unres_path, require_paired=True)
        assert r.returncode == 1 and "INCOMPLETE(unresolved)" in r.stderr, r.stderr
        r = run_validate_accept(ok_path, require_paired=True)
        assert r.returncode == 1 and "missing required --paired-diff-jsonl" in r.stderr, r.stderr

        # 11. validate-expect rejects missing/malformed K and WORK.
        for bad_k, bad_w in [("0", "0"), ("01", "0"), ("-1", "0"), ("18446744073709551616", "0"), ("1", "-1"), ("1", "01"), ("1", "+0")]:
            r = subprocess.run([sys.executable, HELPER_PATH, "validate-expect", "--expect-k", bad_k, "--expect-work", bad_w], capture_output=True, text=True)
            assert r.returncode == 2, (bad_k, bad_w, r.returncode, r.stderr)

        # 12. bench_adaptive.sh --mode accept requires --expect-k and --expect-work.
        fake_bork = os.path.join(td, "bork")
        fake_lib = os.path.join(td, "libbork_runtime.a")
        open(fake_bork, "w").close()
        os.chmod(fake_bork, 0o755)
        open(fake_lib, "w").close()
        r = subprocess.run(["bash", BENCH_SH, "--mode", "accept", "--bork", fake_bork, "--runtime-lib", fake_lib, "--runs", "5"], capture_output=True, text=True)
        assert r.returncode == 2 and "requires --expect-k and --expect-work" in r.stderr, (r.returncode, r.stderr)
        r = subprocess.run(["bash", BENCH_SH, "--mode", "accept", "--bork", fake_bork, "--runtime-lib", fake_lib, "--runs", "5", "--expect-k", "0", "--expect-work", "0"], capture_output=True, text=True)
        assert r.returncode == 2, (r.returncode, r.stderr)

        # 13. validate-manifest-dir rejects missing/extra workload files.
        r = subprocess.run([sys.executable, HELPER_PATH, "validate-manifest-dir", "--manifest", MANIFEST_PATH, "--dir", os.path.dirname(MANIFEST_PATH)], capture_output=True, text=True)
        assert r.returncode == 0, r.stderr
        fake_dir = os.path.join(td, "wdir")
        os.makedirs(fake_dir)
        open(os.path.join(fake_dir, "extra.bork.in"), "w").close()
        r = subprocess.run([sys.executable, HELPER_PATH, "validate-manifest-dir", "--manifest", MANIFEST_PATH, "--dir", fake_dir], capture_output=True, text=True)
        assert r.returncode == 1 and "missing workload files" in r.stderr and "unknown workload files" in r.stderr, r.stderr

        # 14. validate-survivors --mode accept rejects empty file and ctl-only file.
        empty = os.path.join(td, "empty.jsonl")
        ctl_only = os.path.join(td, "ctl.jsonl")
        open(empty, "w").close()
        with open(ctl_only, "w") as fh:
            fh.write(json.dumps({"workload": "survivors_ctl_1", "alloc": "small", "policy": "off", "status": "ok", "snapshots": [{"marker": "1001", "live_dynamic_arenas": "1", "dynamic_small": "1", "dynamic_paged": "0", "class_live_bytes": "24"}]}) + "\n")
        for p in (empty, ctl_only):
            r = subprocess.run([sys.executable, HELPER_PATH, "validate-survivors", "--mode", "accept", "--jsonl", p], capture_output=True, text=True)
            assert r.returncode == 1, (p, r.returncode, r.stderr)


def test_work_validation() -> None:
    gc = make_gc()
    assert helper.validate_work(work_lines(gc), 5) == []
    assert helper.validate_work([], 5) == ["INCOMPLETE(gc_work_missing)"]
    assert "analyses=5 != collections=6" in helper.validate_work(work_lines(gc), 6)[0]
    over = [make_work(status="INCOMPLETE(work_counter_overflow)"), make_work(0, "incremental")]
    assert "INCOMPLETE(work_counter_overflow)" in helper.validate_work(over, 5)
    assert helper.validate_timing_work(timing_work_lines(gc), work_lines(gc), 5) == []
    broken = [make_timing_work(4), make_timing_work(0, "incremental")]
    assert "classified=4 != analyses=5" in helper.validate_timing_work(broken, work_lines(gc), 5)[0]
    capped = [make_timing_work(status="INCOMPLETE(group_identities)"), make_timing_work(0, "incremental")]
    assert "INCOMPLETE(group_identities)" in helper.validate_timing_work(capped, work_lines(gc), 5)
    assert "timing_coverage" in helper.validate_timing(make_timing(4), gc)[0]


def test_accept_rejects_incomplete_rows() -> None:
    with tempfile.TemporaryDirectory() as td:
        path = os.path.join(td, "rows.jsonl")
        for mutate, want in (
            (lambda r: r.update(status="TIMEOUT(build:1800)"), "TIMEOUT"),
            (lambda r: r.update(status="NOT_RUN(campaign_budget)"), "NOT_RUN"),
            (lambda r: r.update(raw_ns=[1, 2]), "incomplete raw_ns"),
            (lambda r: r.pop("cell_id"), "missing provenance"),
            (lambda r: r.update(src_sha256=None), "missing provenance"),
        ):
            rows = make_full_rows()
            mutate(rows[0])
            write_jsonl(path, rows)
            r = run_validate_accept(path)
            assert r.returncode == 1 and want in r.stderr, (want, r.stderr)


def test_timeout_kills_the_process_group() -> None:
    with tempfile.TemporaryDirectory() as td:
        script = os.path.join(td, "hang.sh")
        with open(script, "w") as fh:
            fh.write("#!/bin/sh\nsleep 60 &\necho $!\necho partial >&2\nwait\n")
        os.chmod(script, 0o755)
        for use_time in (False, True):
            with mock.patch.object(helper, "TIMEOUT_S", 0.5):
                try:
                    helper.run_once(script, dict(os.environ), use_time=use_time)
                    raise AssertionError("no timeout")
                except helper.CellTimeout as exc:
                    child, err = int(exc.stdout.split()[0]), exc.stderr
            assert "partial" in err, err
            # SIGKILL delivery and reaping are asynchronous: allow a moment.
            for _ in range(200):
                try:
                    with open(f"/proc/{child}/stat") as fh:
                        if fh.read().split()[2] == "Z":
                            break
                except (FileNotFoundError, ProcessLookupError):
                    break
                time.sleep(0.01)
            else:
                raise AssertionError("benchmark child survived the timeout")
        args = base_args(binary=script, mode="calib", timeout_s=0.5)
        buf = io.StringIO()
        with redirect_stdout(buf):
            assert helper.cmd_run_cell(args) == 1
        row = json.loads(buf.getvalue())
        assert row["status"] == "TIMEOUT(throughput:0.5)" and row["cell_id"] and "partial" in row["stderr"], row
        helper.TIMEOUT_S = None


def test_resume_and_cell_identity() -> None:
    with tempfile.TemporaryDirectory() as td:
        src = os.path.join(td, "w.bork")
        with open(src, "w") as fh:
            fh.write("a")
        args = base_args(src=src)
        ident = helper.provenance(args)["cell_id"]
        assert helper.provenance(args)["cell_id"] == ident
        assert helper.provenance(base_args(src=src, lib_sha256=HASH_C))["cell_id"] != ident
        assert helper.provenance(base_args(src=src, k="256"))["cell_id"] != ident
        with open(src, "w") as fh:
            fh.write("b")
        assert helper.provenance(args)["cell_id"] != ident

        path = os.path.join(td, "campaign.jsonl")
        ok = {"cell_id": "x", "status": "ok", "raw_ns": [1]}
        write_jsonl(path, [ok, {"cell_id": "t", "status": "TIMEOUT(build:1)", "raw_ns": [1]}])
        with open(path, "a") as fh:
            fh.write('{"cell_id": "cut", "status": "ok", "raw_ns": [1')
        assert helper.find_completed(path, "x", 1) == ok
        assert helper.find_completed(path, "x", 5) is None
        assert helper.find_completed(path, "t", 1) is None
        assert helper.find_completed(path, "cut", 1) is None


def test_ab_verdict_and_phase_contract() -> None:
    assert helper.ab_verdict([1.03] * 21)["verdict"] == "PASS"
    assert helper.ab_verdict([1.031] * 21)["verdict"] == "REGRESSION"
    assert helper.ab_verdict([1.0] * 11 + [1.1] * 10)["verdict"] == "UNRESOLVED"

    n = 10
    at = lambda marker, a: make_work(a, "full", marker, members=n + 1, edges=str(a * 2 * n))
    inc = [make_work(0, "incremental", m) for m in ("1001", "1002", "exit")]
    lines = [at("1001", 3), at("1002", 7), at("exit", 7), *inc]
    work = helper.phase_deltas(lines, helper.WORK_U64_FIELDS)
    assert work["full"]["stable_loop"]["analyses"] == 4
    held = str(n + 1)
    snaps = [make_snapshot(m, live_dynamic_arenas=held) for m in ("1001", "1002")]
    assert helper.check_stable(n, "tracing", snaps, lines, work) == []
    assert "pending_at_1001" in helper.check_stable(n, "tracing", snaps, [{**lines[0], "pending": "1"}], work)[0]
    grown = [snaps[0], make_snapshot("1002", live_dynamic_arenas=held, dynamic_small="1")]
    assert "created" in helper.check_stable(n, "tracing", grown, lines, work)[0]
    assert any(":full:" in e for e in helper.check_stable(n + 1, "tracing", snaps, lines, work))
    for bad, want in (([at("1001", 3), at("exit", 7), *inc], "missing marker"), ([at("1001", 9), *lines[1:]], "non-monotonic"), ([lines[0], *lines], "duplicate")):
        try:
            helper.phase_deltas(bad, helper.WORK_U64_FIELDS)
            raise AssertionError(want)
        except ValueError as exc:
            assert want in str(exc), exc


def test_throughput_env_and_history() -> None:
    envs: list[dict] = []
    tp = (0, "ok\n", "", 60_000_000, None)
    with mock.patch.object(helper, "run_once", side_effect=lambda b, env, use_time=False: envs.append(env) or tp):
        with redirect_stdout(io.StringIO()):
            helper.cmd_run_cell(base_args(runs=2))
    for env in envs[:2]:
        assert not {"BORK_ARENA_STATS", "BORK_ADAPTIVE_GC_TIMING", "BORK_ARENA_SNAPSHOT_ON"} & env.keys(), env

    # A historical runtime prints neither the new lines nor (M8) the gc ones: absent, never zero.
    with tempfile.TemporaryDirectory() as td:
        old, new = os.path.join(td, "m8.a"), os.path.join(td, "new.a")
        with open(old, "wb") as fh:
            fh.write(b"bork arena meta: bork gc stats: ")
        with open(new, "wb") as fh:
            fh.write(b"bork arena meta: bork gc stats: bork gc work: bork gc timing: bork gc timing-work: bork gc epoch: ")
        gc = make_gc(timing="0")
        m8 = f"{fmt_kv('bork arena meta', make_meta())}\n{fmt_kv('bork gc stats', gc)}\n"
        cap = lambda lib, run, policy="tracing": _capture(lib, run, policy)

        got = cap(old, (0, "ok\n", m8, 1, 10))
        assert got["memory_status"] == "ok" and got["gc_work"] == got["gc_timing"] == got["gc_timing_work"] == "not_instrumented", got
        # The same output from a library that can print the lines is missing telemetry, not history.
        got = cap(new, (0, "ok\n", m8, 1, 10))
        assert got["memory_status"].startswith("INCOMPLETE(gc_work_missing"), got
        assert got["timing_status"].startswith("INCOMPLETE(gc_timing_missing"), got
        got = cap(new, ok_mem())
        assert got["memory_status"] == "ok", got
        got = cap(new, ok_timing())
        assert got["timing_status"] == "ok", got
        got = cap(new, ok_timing(timing=make_timing(status="INCOMPLETE(timing_samples)")))
        assert got["timing_status"].startswith("INCOMPLETE(timing_samples"), got
        for bad in ((3, "ok\n", m8, 1, 10), (0, "other\n", m8, 1, 10)):
            got = cap(old, bad)
            assert got["memory_status"].startswith("FAIL(") and "gc_stats" not in got, got
        got = cap(old, helper.CellTimeout("", ""))
        assert got["memory_status"].startswith("TIMEOUT(") and got["timing_status"].startswith("TIMEOUT("), got
        got = cap(new, (0, "ok\n", fmt_kv("bork arena meta", make_meta()), 1, 10), "off")
        assert got == {"memory_exit": 0, "memory_rss_peak_kb": 10, "memory_status": "ok", "arena_meta": got["arena_meta"]}, got


def _capture(lib: str, run: object, policy: str) -> dict:
    kw = {"side_effect": run} if isinstance(run, BaseException) else {"return_value": run}
    with mock.patch.object(helper, "run_once", **kw), mock.patch.object(helper, "TIMEOUT_S", 1.0):
        return helper.capture("bin", lib, "small", policy, None, None, "ok\n")


def test_resume_identity_covers_the_measurement_setup() -> None:
    with tempfile.TemporaryDirectory() as td:
        binary = os.path.join(td, "bin")
        with open(binary, "w") as fh:
            fh.write("a")
        args = base_args(binary=binary, rss_overhead=False)
        row = helper.provenance(args)
        path = os.path.join(td, "campaign.jsonl")
        write_jsonl(path, [{**row, "status": "ok", "raw_ns": [1]}])
        assert helper.find_completed(path, row["cell_id"], 1)

        def reused(changed: argparse.Namespace) -> bool:
            return helper.find_completed(path, helper.provenance(changed)["cell_id"], 1) is not None

        assert reused(args)
        for change in (dict(rss_overhead=True), dict(steady=True), dict(rlat=True), dict(check="noalloc"), dict(expect_exit=1),
                       dict(lib_sha256=HASH_C), dict(bork_sha256=HASH_C), dict(rep="9"), dict(l="9"), dict(k="256"), dict(runs=2)):
            assert not reused(argparse.Namespace(**{**vars(args), **change})), change
        with mock.patch.object(helper.os, "sched_getaffinity", return_value={63}):
            assert not reused(args), "cpu affinity"
        with mock.patch.object(helper, "harness_sha256", return_value=HASH_C):
            assert not reused(args), "harness"
        with open(binary, "w") as fh:
            fh.write("b")
        assert not reused(args), "executed binary"


def test_stable_loop_wants_n_plus_one_arenas() -> None:
    n = 10
    for live, ok in ((n + 1, True), (n, False), (n + 2, False)):
        snaps = [make_snapshot(m, live_dynamic_arenas=str(live)) for m in ("1001", "1002")]
        errs = helper.check_stable(n, "off", snaps, [], {})
        assert (errs == []) is ok, (live, errs)
        if not ok:
            assert f"live_at_1001={live},want={n + 1}" in errs[0], errs


def test_runner_guards() -> None:
    with tempfile.TemporaryDirectory() as td:
        bork, lib, out = (os.path.join(td, n) for n in ("bork", "lib.a", "out.jsonl"))
        with open(bork, "w") as fh:
            fh.write('#!/bin/sh\ncp /bin/true "$3"\n')
        os.chmod(bork, 0o755)
        open(lib, "w").close()
        base = ["bash", BENCH_SH, "--bork", bork, "--runtime-lib", lib, "--runs", "5"]
        for flag in ("--rep", "--l"):
            r = subprocess.run([*base, "--mode", "accept", "--expect-k", "1", "--expect-work", "0", flag, "3"], capture_output=True, text=True)
            assert r.returncode == 2 and "forbids --rep/--l" in r.stderr, r.stderr
        one = [*base, "--mode", "smoke", "--workloads", "^long_cascade$", "--allocs", "small", "--policies", "off", "--out", out]
        r = subprocess.run([*one, "--budget-s", "0"], capture_output=True, text=True)
        assert r.returncode == 1 and "NOT_RUN(campaign_budget)" in r.stdout, (r.stdout, r.stderr)
        with open(out) as fh:
            before = fh.read()
        r = subprocess.run(one, capture_output=True, text=True)
        assert r.returncode == 2 and "refusing to overwrite" in r.stderr, r.stderr
        subprocess.run([*one, "--resume", "--budget-s", "0"], capture_output=True, text=True)
        with open(out) as fh:
            after = fh.read()
        assert after.startswith(before) and len(after) > len(before)


def test_result_equal_to_a_marker_is_not_a_marker() -> None:
    with tempfile.TemporaryDirectory() as td:
        script = os.path.join(td, "p.sh")
        with open(script, "w") as fh:
            fh.write("#!/bin/sh\necho 1001\necho 1002\necho 1000\n")
        os.chmod(script, 0o755)
        r = helper.run_steady_rss(script, dict(os.environ), sample=False)
        assert "loop_ns" in r and r["stdout"] == "1001\n1002\n1000\n", r


def test_epoch_validation() -> None:
    gc = make_gc()  # collections=5, backward_seen=1
    work = [w for at in ("1001", "1002", "exit") for w in (make_work(5, at=at), make_work(0, "incremental", at))]

    def check(lines: list, policy: str = "tracing", timing: bool = False, gc_st: dict | None = gc,
              against: list | None = None, markers: list | None = None) -> str:
        # By default the expected markers are those under test, with both work kinds each.
        markers = markers or list(dict.fromkeys(d["at"] for d in lines))
        if against is None:
            against = [w for w in work if w["at"] in markers]
        return ";".join(helper.validate_epoch(lines, against, gc_st, policy, timing, markers=markers))

    every = ["1001", "1002", "exit"]

    good = [make_epoch(m, epoch=e) for m, e in (("1001", 3), ("1002", 3), ("exit", 5))]
    assert check(good) == ""
    assert check([make_epoch(timing=True)], timing=True) == ""
    assert check([], "off") == ""
    assert check([good[0], good[2]], markers=every) == "INCOMPLETE(gc_epoch_missing:1002)"
    assert check([good[0], good[1]], markers=every) == "INCOMPLETE(gc_epoch_missing:exit)"
    # Required by the measurement even when neither the epoch nor the work lines mention it.
    assert check([good[2]], markers=["1001", "exit"], against=work[-2:]) == "INCOMPLETE(gc_epoch_missing:1001)"
    assert "out of order" in check([good[1], good[0], good[2]], markers=every)
    assert "work lines at unexpected marker 1001" in check([good[2]], against=work[:1] + work[-2:])
    assert "work_kinds:exit" in check([good[2]], against=work[-2:] + [make_work(0, "bogus")])
    assert "work_kinds:exit" in check([good[2]], against=work[-2:] + work[-1:])
    assert "work_kinds:exit" in check([good[2]], against=work[-1:])
    assert "without_work" in check([good[2]], against=["x"]) and "missing" in ";".join(helper.validate_epoch(["x"], work, gc, "rc", False))
    assert "in Off mode" in check([make_epoch()], "off")
    assert "missing" in check([], markers=["exit"]) and "missing:exit" in check([make_epoch("1001")], markers=["exit"])
    assert "duplicate marker" in check([good[0], good[0], good[2]])
    assert "unexpected marker 7" in check([make_epoch("7"), make_epoch()], markers=["exit"])
    for bad, want in (
        (dict(epoch="x"), "epoch"),
        (dict(epoch="0"), "epoch=0"),
        (dict(epoch="none"), "with epoch=none"),
        (dict(gate_activations="2"), "gate_activations=2"),
        (dict(invalidations_store="1"), "causes do not sum"),
        (dict(unchanged_analyses="2", comparable_analyses="1"), "unchanged=2"),
        (dict(comparable_analyses="6", unchanged_analyses="6"), "comparable=6 analyses=5"),
        (dict(missing_tokens="1"), "missing_tokens=1"),
        (dict(stable_ns="1"), "presence"),
    ):
        got = check([make_epoch() | bad])
        assert want in got, (bad, got)
    assert "stable_ns > observed_ns" in check([make_epoch(timing=True, stable_ns="3")], timing=True)
    assert "presence" in check([make_epoch()], timing=True)
    assert "backward_seen" in check([make_epoch(epoch=None)], against=[make_work(0), make_work(0, "incremental")])
    # Invariants of one domain over a whole process; each case breaks exactly one rule.
    def only(want: str, got: str) -> None:
        assert want in got and ";" not in got, (want, got)

    def runs(n: int) -> list:
        return [make_work(n), make_work(0, "incremental")]

    closed = {**gc, "backward_seen": "0"}
    assert check([make_epoch(epoch=None)], gc_st=closed, against=runs(0)) == "", "no analysis before the gate"
    assert check([make_epoch(analyses=0)], against=runs(0)) == "", "no analysis after the gate"
    assert check([make_epoch(analyses=1)], against=runs(1)) == "", "the first analysis compares with nothing"
    assert check([make_epoch(unchanged_analyses="2")]) == "", "two changes, two invalidations"
    for short in ("3", "5"):
        only("!= analyses-1", check([make_epoch(comparable_analyses=short, unchanged_analyses=short)]))
    only("changed analyses", check([make_epoch(epoch=2, unchanged_analyses="2")]))
    only("analyses before the gate", check([make_epoch(epoch=None)], gc_st=closed))
    only("delta unchanged", check([make_epoch("1001", unchanged_analyses="2"), make_epoch(unchanged_analyses="3")]))
    stamped = lambda at, s, o: make_epoch(at, timing=True, stable_ns=str(s), observed_ns=str(o))
    assert check([stamped("1001", 1, 10), stamped("exit", 3, 12)], timing=True) == ""
    only("delta stable_ns", check([stamped("1001", 1, 10), stamped("exit", 5, 12)], timing=True))
    only("observed_ns_saturated", check([stamped("exit", 1, helper.U64_MAX)], timing=True))
    no_status = [{k: v for k, v in make_work().items() if k != "status"}, make_work(0, "incremental")]
    assert helper.validate_work(no_status, 5) == ["INCOMPLETE(gc_work)"]
    assert helper.bad_statuses(no_status) == ["INCOMPLETE(work_status_missing)"]
    assert "INCOMPLETE(phase_snapshots" in helper.check_stable(1, "off", [{"marker": "1001"}, {"marker": "1002"}], [], {})[0]

    assert "not monotonic" in check([make_epoch("1001", epoch=5), make_epoch(epoch=3)])
    assert "not monotonic" in check([make_epoch("1001"), make_epoch(epoch=None)])
    assert "INCOMPLETE(gc_epoch_missing)" == ";".join(helper.validate_epoch(None, work, gc, "rc", False))

    # The stable loop: no invalidation, and analyses that all started from an unchanged topology.
    lines = [make_epoch("1001", comparable_analyses="1", unchanged_analyses="0"), make_epoch("1002", comparable_analyses="5", unchanged_analyses="4"), make_epoch()]
    phases = helper.epoch_phases(lines)
    loop = lambda a: {k: {"stable_loop": {"analyses": a if k == "full" else 0}} for k in helper.WORK_KINDS}
    assert helper.check_stable_epoch(phases, loop(4)) == []
    assert "vacuous" in helper.check_stable_epoch(phases, loop(0))[0]
    settled = helper.epoch_phases([make_epoch(m) for m in ("1001", "1002", "exit")])
    assert helper.check_stable_epoch(settled, loop(0), noops=9) == [], "settled by the certificate, not vacuous"
    assert "unchanged=4" in helper.check_stable_epoch(phases, loop(5))[0]
    moved = helper.epoch_phases([lines[0], make_epoch("1002", epoch=4), make_epoch()])
    assert "phase_epoch_moved" in helper.check_stable_epoch(moved, loop(4))[0]


def test_memo_validation() -> None:
    for timing in (False, True):
        for policy in helper.MEMO_POLICIES:
            gc = make_gc(mode=policy, timing=str(int(timing))) | {"counted_polls": "12"}  # 5 collections + 7 no-ops
            check = lambda lines, gc=gc, policy=policy, **kw: ";".join(helper.validate_memo(lines, gc, policy, timing, **kw))
            ns = {"certified_ns": "70", "certified_max_ns": "20"} if timing else {}
            good = make_memo(gc, noops=7, **ns)
            assert check([good]) == ""
            assert check(None) == check([]) == "INCOMPLETE(gc_memo_missing)"
            assert check([good], markers=("1001", "exit")) == "INCOMPLETE(gc_memo_missing:1001)"
            assert "markers" in check([{**good, "at": "1001"}, good])
            for field in (*helper.MEMO_COUNTERS, *helper.MEMO_TIMES):
                assert check([{k: v for k, v in good.items() if k != field}]) != "", f"missing {field}"
            for bad, want in (
                (dict(certified_noop="x"), "certified_noop"),
                (dict(certified_noop="6"), "R3"),
                (dict(certified_noop="8", noop_active="8"), "R4"),
                (dict(miss_epoch="1"), "R5"),
                (dict(miss_none="0", miss_legacy="5"), "miss_legacy=5"),
                (dict(noop_active="6", noop_pressure_empty="1"), "noop_pressure_empty=1"),
                (dict(noop_active="6", noop_pressure="1"), "noop_pressure=1"),
                (dict(certified_ns="none") if timing else dict(certified_ns="7"), "certified"),
            ):
                assert want in check([good | bad]), (bad, check([good | bad]))
            if timing:
                assert "max=71" in check([good | dict(certified_max_ns="71")])
            pressure = make_gc(mode=policy, k="256", timing=str(int(timing)), cause_pressure=5) | {"counted_polls": "12"}
            assert "noop_active=7" in check([good], gc=pressure)
            assert check([good | dict(noop_active="0", noop_pressure="7")], gc=pressure) == ""
            early = make_memo(gc, "1001", noops=3)
            assert check([early, good], markers=("1001", "exit")) == ""
            assert "not monotonic" in check([make_memo(gc, "1001", noops=8), good], markers=("1001", "exit"))
            # An older compiler or runtime: ordinary polls only, and never a certified one among them.
            ordinary = make_memo(gc, miss_none="0", miss_legacy="5")
            assert check([ordinary], gc=make_gc(mode=policy, timing=str(int(timing))), matched=False) == ""
            assert "miss_legacy" in check([good | dict(miss_none="0", miss_legacy="5")], matched=False)
    for policy in ("tracing", "off"):
        assert helper.validate_memo([], None, policy, False) == []
        assert "memo line" in helper.validate_memo([make_memo(make_gc())], make_gc(), policy, False)[0]
    # A cell and a stored accept row both need it, from both processes.
    gc = lambda t: make_gc(mode="rc", timing=t)
    runs = [(0, "ok\n", "", 60_000_000, None), ok_mem(gc=gc("0")), ok_timing(gc=gc("1"))]
    rc, obj = run_cell_mocked(base_args(policy="rc"), runs)
    assert rc == 0 and obj["gc_memo"] and obj["timing_memo"] and obj["schema_version"] == 10, obj
    for i, label in ((1, "gc_memo"), (2, "timing_memo")):
        text = "\n".join(l for l in runs[i][2].splitlines() if not l.startswith(("bork gc memo:", "bork gc prune:")))
        broken = [*runs[:i], (0, "ok\n", text, 60_000_000, None if i == 2 else 1000), *runs[i + 1:]]
        assert f"INCOMPLETE({label}_missing)" in run_cell_mocked(base_args(policy="rc"), broken)[1]["status"]
        rows = make_full_rows()
        row = next(r for r in rows if r["policy"] == "rc-hybrid")
        row[label] = []
        with tempfile.TemporaryDirectory() as td:
            path = os.path.join(td, "rows.jsonl")
            write_jsonl(path, rows)
            assert f"INCOMPLETE({label}_missing)" in run_validate_accept(path).stderr


def test_prune_records() -> None:
    gc = make_gc()
    ok = dict(prune_original_seeds="9", prune_checked_seeds="8", prune_pruned_seeds="6", prune_remaining_seeds="3", prune_hits="6",
              prune_misses="2", prune_unknown="1", prune_fully_pruned_batches="2", prune_noop_active="2",
              prune_resolved_generations="5", prune_executed_analyses="3")
    gc2 = gc | {"counted_polls": str(int(gc["counted_polls"]) + 2)}
    check = lambda rec, **kw: ";".join(helper.validate_memo([rec], gc2, "rc", False, **kw))
    good = make_memo(gc2) | ok
    assert check(good) == "", check(good)
    assert "R4" in ";".join(helper.validate_memo([good], gc, "rc", False))
    for field, value, rule in (("hits", "5", "R6"), ("unknown", "3", "R6"), ("remaining_seeds", "2", "R6"), ("noop_active", "1", "R7"),
                               ("executed_analyses", "4", "R7"), ("resolved_generations", "4", "R7")):
        assert rule in check(good | {f"prune_{field}": value}), field
    assert "mixed pair" in check(good, matched=False)
    assert "timing off" in check(good | {"prune_ns": "4"})
    untimed = {k: v for k, v in good.items() if k not in helper.PRUNE_TIMES}
    assert check(untimed) == "" and "prune_max_ns" not in helper.memo_records(fmt_memo(untimed))[0], "rows from before the times"
    timed = lambda ns, top, **over: ";".join(helper.validate_memo(
        [good | {"certified_ns": "0", "certified_max_ns": "0", "prune_ns": ns, "prune_max_ns": top} | over], gc2 | {"timing": "1"}, "rc", True))
    assert timed("9", "5") == "" and "prune_ns=4" in timed("4", "5") and timed("none", "none") != "", timed("9", "5")
    old = {k: v for k, v in make_memo(gc).items() if not k.startswith("prune_")}
    assert helper.validate_memo([old], gc, "rc", False, pruning=False) == []
    assert helper.validate_memo([old], gc, "rc", False) != []
    joined = helper.memo_records(fmt_memo(good))
    assert joined == [good], joined
    lone = "\n".join(l for l in fmt_memo(good).splitlines() if "prune:" in l)
    for text in (lone, fmt_memo(good) + "\n" + lone):
        assert helper.validate_memo(helper.memo_records(text), gc2, "rc", False) != [], text
    assert helper.validate_memo(helper.memo_records(lone), gc2, "tracing", False) != []


def test_propagation_records() -> None:
    gc = make_gc()
    gc = gc | {"counted_polls": str(int(gc["counted_polls"]) + 2)}
    ok = {f"prune_{k}": v for k, v in dict(
        original_seeds="9", checked_seeds="8", pruned_seeds="7", remaining_seeds="2", hits="4", misses="4", unknown="1",
        fully_pruned_batches="2", noop_active="2", resolved_generations="5", executed_analyses="3",
        propagated_seeds="3", scanned_units="224", propagation_generations="2", propagation_misses="3").items()}
    check = lambda rec, **kw: ";".join(helper.validate_memo([rec], gc, "rc", False, **kw))
    good = make_memo(gc) | ok
    assert check(good) == "", check(good)
    for field, value, rule in (("pruned_seeds", "4", "R6"), ("propagated_seeds", "2", "R6"), ("scanned_units", "225", "over budget"),
                               ("propagation_misses", "5", "R8"), ("propagation_misses", "2", "R8"), ("propagation_generations", "4", "R8"),
                               ("propagation_generations", "1", "over budget")):
        assert rule in check(good | {f"prune_{field}": value}), (field, value)
    # Without a scan the other three are zero; each violation alone, the rest of the record still adding up.
    idle = good | {f"prune_{f}": "0" for f in ("propagation_generations", "propagation_misses", "propagated_seeds", "scanned_units")} | {
        "prune_pruned_seeds": "4", "prune_remaining_seeds": "5"}
    assert check(idle) == "", check(idle)
    for change, field in (({"propagation_misses": "3"}, "propagation_misses"), ({"scanned_units": "1"}, "scanned_units"),
                          ({"propagated_seeds": "1", "pruned_seeds": "5", "remaining_seeds": "4"}, "propagated_seeds")):
        assert f"R8: {field} without a scan" in check(idle | {f"prune_{k}": v for k, v in change.items()}), field
    # A new record must have every field; only a runtime (or a row) from before #511 may lack them.
    for field in helper.PROPAGATION_COUNTERS:
        assert field in check({k: v for k, v in good.items() if k != field}), field
    old = {k: v for k, v in good.items() if k not in helper.PROPAGATION_COUNTERS} | {"prune_pruned_seeds": "4", "prune_remaining_seeds": "5"}
    assert check(old, propagation=False) == "" and check(old) != ""
    assert helper.memo_records(fmt_memo(good)) == [good]
    phases = helper.memo_phases([good | {"at": at} for at in ("1001", "1002", "exit")])
    assert phases["build"]["prune_scanned_units"] == 224 and phases["stable_loop"]["prune_scanned_units"] == 0, phases
    # Stored rows: the schema says which fields they must have.
    for schema, want in ((6, False), (7, True), (None, True)):
        rows = make_full_rows()
        row = next(r for r in rows if r["policy"] == "rc" and r["workload"] not in helper.STEADY_WORKLOADS)
        if schema:
            make_historical(rows, schema)
        for key in ("gc_memo", "timing_memo"):
            row[key] = [{k: v for k, v in d.items() if k not in helper.PROPAGATION_COUNTERS} for d in row[key]]
        with tempfile.TemporaryDirectory() as td:
            path = os.path.join(td, "rows.jsonl")
            write_jsonl(path, rows)
            found = "prune_propagated_seeds" in run_validate_accept(path).stderr
        assert found == want, schema


def test_hint_records() -> None:
    gc = make_gc()
    gc = gc | {"counted_polls": str(int(gc["counted_polls"]) + 2)}
    # Five generations: one settled by the hint alone, one by the hint and the scan; the hint missed in two of the others.
    ok = {f"prune_{k}": v for k, v in dict(
        original_seeds="9", checked_seeds="8", pruned_seeds="4", remaining_seeds="5", hits="1", misses="7", unknown="1",
        fully_pruned_batches="2", noop_active="2", resolved_generations="5", executed_analyses="3",
        propagated_seeds="1", scanned_units="96", propagation_generations="1", propagation_misses="2",
        hint_attempts="4", hint_hits="2", hint_units="41", hint_miss_limit="1", hint_miss_owner_unproven="1").items()}
    check = lambda rec, **kw: ";".join(helper.validate_memo([rec], gc, "rc", False, **kw))
    good = make_memo(gc) | ok
    assert check(good) == "", check(good)
    for field, value, rule in (("pruned_seeds", "3", "R6"), ("hint_hits", "3", "R9"), ("hint_hits", "0", "R7"), ("hint_attempts", "5", "R9"),
                               ("hint_miss_not_found", "1", "R9"), ("hint_units", "3", "R9: hint_units"), ("hint_units", "137", "R9: hint_units"),
                               ("propagation_generations", "4", "R8")):
        assert rule in check(good | {f"prune_{field}": value}), (field, value, check(good | {f"prune_{field}": value}))
    # No attempt, nothing else; and no more attempts than generations or candidates without a root.
    zero = make_memo(gc) | {"prune_resolved_generations": "3", "prune_executed_analyses": "3", "prune_original_seeds": "3", "prune_checked_seeds": "3",
                            "prune_misses": "3", "prune_remaining_seeds": "3"}
    gc0 = gc | {"counted_polls": str(int(gc["counted_polls"]) - 2)}
    assert helper.validate_memo([zero], gc0, "rc", False) == []
    for field in helper.HINT_COUNTERS:
        assert "R9" in ";".join(helper.validate_memo([zero | {field: "1"}], gc0, "rc", False)), field
    many = zero | {"prune_hint_attempts": "4", "prune_hint_units": "4", "prune_hint_miss_owner_gone": "4"}
    assert "R9: hint_attempts too high" in ";".join(helper.validate_memo([many], gc0, "rc", False))
    # A new record must have every field; only a runtime (or a row) from before #512 may lack them.
    for field in helper.HINT_COUNTERS:
        assert field in check({k: v for k, v in good.items() if k != field}), field
    old = {k: v for k, v in zero.items() if k not in helper.HINT_COUNTERS}
    assert helper.validate_memo([old], gc0, "rc", False, hint=False) == [] and helper.validate_memo([old], gc0, "rc", False) != []
    assert helper.memo_records(fmt_memo(good)) == [good]
    phases = helper.memo_phases([good | {"at": at} for at in ("1001", "1002", "exit")])
    assert phases["build"]["prune_hint_units"] == 41 and phases["stable_loop"]["prune_hint_units"] == 0, phases
    for schema, want in ((6, False), (7, False), (8, True), (None, True)):
        rows = make_full_rows()
        row = next(r for r in rows if r["policy"] == "rc" and r["workload"] not in helper.STEADY_WORKLOADS)
        if schema:
            make_historical(rows, schema)
        for key in ("gc_memo", "timing_memo"):
            row[key] = [{k: v for k, v in d.items() if k not in helper.HINT_COUNTERS} for d in row[key]]
        with tempfile.TemporaryDirectory() as td:
            path = os.path.join(td, "rows.jsonl")
            write_jsonl(path, rows)
            assert ("prune_hint_attempts" in run_validate_accept(path).stderr) == want, schema


def test_boundary_records() -> None:
    gc = make_gc()
    good = make_memo(gc) | {"prune_resolved_generations": "3", "prune_executed_analyses": "3", "prune_boundary_tests": "7", "prune_boundary_stops": "2"}
    check = lambda rec, **kw: ";".join(helper.validate_memo([rec], gc, "rc", False, **kw))
    assert check(good) == "", check(good)
    assert check(good | {"prune_boundary_tests": "0", "prune_boundary_stops": "0"}) == "", "an analysis may meet no new target"
    assert check(good | {"prune_boundary_stops": "7"}) == "", "every target may be a boundary"
    assert "R11: more boundary stops" in check(good | {"prune_boundary_stops": "8"})
    idle = good | {"prune_resolved_generations": "0", "prune_executed_analyses": "0"}
    assert "R11: boundary_tests without an analysis" in check(idle)
    assert "mixed pair" in check(good, matched=False)
    for field in helper.BOUNDARY_COUNTERS:
        assert field in check({k: v for k, v in good.items() if k != field}), field
        assert field in check(good | {field: "-1"}), field
    old = {k: v for k, v in good.items() if k not in helper.BOUNDARY_COUNTERS}
    assert check(old, boundary=False) == "" and check(old) != ""
    assert helper.memo_records(fmt_memo(good)) == [good]
    back = [good | {"at": "1001"}, good | {"at": "exit", "prune_boundary_tests": "6"}]
    assert "not monotonic: ['prune_boundary_tests']" in ";".join(helper.validate_memo(back, gc, "rc", False, markers=("1001", "exit")))
    for schema, want in ((7, False), (8, False), (9, True), (None, True)):
        rows = make_full_rows()
        row = next(r for r in rows if r["policy"] == "rc" and r["workload"] not in helper.STEADY_WORKLOADS)
        if schema:
            make_historical(rows, schema)
        for key in ("gc_memo", "timing_memo"):
            row[key] = [{k: v for k, v in d.items() if k not in helper.BOUNDARY_COUNTERS} for d in row[key]]
        with tempfile.TemporaryDirectory() as td:
            path = os.path.join(td, "rows.jsonl")
            write_jsonl(path, rows)
            assert ("prune_boundary_tests" in run_validate_accept(path).stderr) == want, schema


def test_the_hint_and_the_scan_share_one_budget() -> None:
    gc = make_gc()
    names = [f.removeprefix("prune_") for f in (*helper.PRUNE_COUNTERS, *helper.PROPAGATION_COUNTERS, *helper.HINT_COUNTERS, *helper.BOUNDARY_COUNTERS)]

    def generation(n0: int, hits: int = 0, hint: str | None = None, hint_units: int = 0, scan: int | None = None, propagated: int = 0) -> dict[str, int]:
        """The counters of one generation with `n0` candidates without a root; `scan`: units of the propagation, None if none ran."""
        g = dict.fromkeys(names, 0)
        g.update(checked_seeds=hits + n0, original_seeds=hits + n0, hits=hits, misses=n0, resolved_generations=1)
        if hint:
            g.update({"hint_attempts": 1, hint: 1, "hint_units": hint_units})
        if scan is not None:
            g.update(propagation_generations=1, propagation_misses=n0, scanned_units=scan, propagated_seeds=propagated)
        g["pruned_seeds"] = hits + g["hint_hits"] + propagated
        g["remaining_seeds"] = g["original_seeds"] - g["pruned_seeds"]
        done = g["pruned_seeds"] == g["checked_seeds"]
        g.update(fully_pruned_batches=int(done), noop_active=int(done), executed_analyses=int(not done))
        return g

    def errors(*generations: dict[str, int], **over: int) -> str:
        total = {f: sum(g[f] for g in generations) for f in names} | over
        polls = str(int(gc["counted_polls"]) + total["fully_pruned_batches"])
        return ";".join(helper.validate_memo([make_memo(gc) | {f"prune_{f}": str(n) for f, n in total.items()}], gc | {"counted_polls": polls}, "rc", False))

    over = "gc_memo[exit]: R10: hint and scan over their shared budget"
    # One generation: 64 + 2 * 32 = 128 units for both.
    assert errors(generation(2, hint="hint_hits", hint_units=34, scan=94)) == ""
    assert errors(generation(2, hint="hint_hits", hint_units=34, scan=95)) == over, "R8 and R9 alone accept it"
    # Settled by the hint alone, or missed with nothing to scan from: valid without a propagation, and not charged to one.
    alone, missed = generation(1, hint="hint_hits", hint_units=34), generation(1, hint="hint_miss_limit", hint_units=33)
    full = generation(1, hits=1, scan=96)
    assert errors(alone) == errors(missed) == errors(alone, missed) == ""
    assert errors(full, alone, missed) == ""
    # Sums cannot show every excess: 138 units of 128 pass beside a cheap check. The runtime's own tests look at each generation.
    assert errors(generation(2, hint="hint_hits", hint_units=34, scan=104)) == over
    assert errors(generation(2, hint="hint_hits", hint_units=34, scan=104), generation(1, hint="hint_hits", hint_units=3)) == ""
    # A generation without an unproven candidate, and so without a check, leaves no room for hint units ...
    assert errors(generation(2, hint="hint_hits", hint_units=34, scan=128), generation(0, hits=1)) == over
    # ... nor does an analysed one for a hit, nor a settled one for a miss.
    assert errors(generation(2, hint="hint_hits", hint_units=34, scan=128), generation(1)) == over
    assert errors(generation(2, hits=1, hint="hint_miss_other_target", hint_units=34, scan=128, propagated=2), generation(1, hint="hint_hits", hint_units=3)) == over
    # The outcomes bound the price of the checks.
    for outcome, (least, most) in helper.HINT_COSTS.items():
        for units, ok in ((least, True), (most, True), (least - 1, False), (most + 1, False)):
            assert ("R9: hint_units out of range" not in errors(generation(1, hint=outcome, hint_units=units))) == ok, (outcome, units)


def test_accept_checks_every_stored_memo_record() -> None:
    def errors(policy: str, change: object, snapshots: list | None = None) -> str:
        rows = make_full_rows()
        row = next(r for r in rows if r["policy"] == policy and r["workload"] not in helper.STEADY_WORKLOADS)
        if snapshots is not None:
            row["snapshots"] = snapshots
        change(row)
        with tempfile.TemporaryDirectory() as td:
            path = os.path.join(td, "rows.jsonl")
            write_jsonl(path, rows)
            return "\n".join(l for l in run_validate_accept(path).stderr.splitlines() if "_memo" in l)

    timed = {"gc_memo": "0", "timing_memo": "1"}
    for key, timing in timed.items():
        gc = make_gc(mode="rc", timing=timing)
        for policy in ("off", "tracing"):
            assert errors(policy, lambda r: None) == ""
            for at in ("exit", "1001"):
                got = errors(policy, lambda r: r.update({key: [make_memo(gc, at)]}))
                assert f"{key}: memo line in {policy} mode" in got, (key, policy, at, got)
        for policy in helper.MEMO_POLICIES:
            gc = make_gc(mode=policy, timing=timing)
            assert errors(policy, lambda r: None) == ""
            broken = make_memo(gc) | {"certified_noop": "1"}
            assert "R3" in errors(policy, lambda r: r.update({key: [broken]}))
            assert "R4" in errors(policy, lambda r: r.update({key: [make_memo(gc, noops=1)]}))
            assert "R5" in errors(policy, lambda r: r.update({key: [make_memo(gc, miss_none="4")]}))
            other = make_memo(make_gc(mode=policy, timing="1" if timing == "0" else "0"))
            assert "certified" in errors(policy, lambda r: r.update({key: [other]})), "a record of the other process"
            assert "INCOMPLETE" in errors(policy, lambda r: r.update({key: "not_instrumented"})), "a candidate is instrumented"
    # Intermediate markers: as many as the row has snapshots, in order, and never decreasing.
    gc = make_gc(mode="rc", timing="0")
    snaps = [make_snapshot("1001"), make_snapshot("1002")]
    at = lambda marker, miss: make_memo(gc, marker, miss_none=str(miss))
    good = [at("1001", 2), at("1002", 4), at("exit", 5)]
    assert errors("rc", lambda r: r.update(gc_memo=good), snaps) == ""
    assert "missing:1001" in errors("rc", lambda r: r.update(gc_memo=good[1:]), snaps)
    assert "not monotonic" in errors("rc", lambda r: r.update(gc_memo=[at("1001", 5), at("1002", 4), at("exit", 5)]), snaps)
    assert "R3" in errors("rc", lambda r: r.update(gc_memo=[good[0] | {"certified_noop": "1"}, *good[1:]]), snaps), "a broken middle record"
    assert "markers" in errors("rc", lambda r: r.update(gc_memo=good)), "a record nobody asked for"
    # Rows of before #500 have no memo fields: fine where none may exist.
    assert errors("tracing", lambda r: (r.pop("gc_memo"), r.pop("timing_memo"))) == ""
    assert errors("off", lambda r: r.update(gc_memo="not_instrumented", timing_memo="not_instrumented")) == ""


def test_pause_flag_and_pre_gate() -> None:
    assert helper.pause_flag({"pause_max_ns": "50000000"}) is True
    assert helper.pause_flag({"pause_max_ns": "1"}) is False and helper.pause_flag(None) is None
    # A long pause is information: the cell stays ok.
    long_pause = make_timing() | dict(pause_p50_ns="1", pause_p95_ns="1", pause_p99_ns="1", pause_max_ns="90000000", pause_n="5", samples_total="5", samples_recorded="5")
    gc = make_gc(timing="1")
    rc, obj = run_cell_mocked(base_args(), [(0, "ok\n", "", 60_000_000, None), ok_mem(), ok_timing(gc=gc, timing=long_pause)])
    assert obj["pause_max_ge_50ms"] is True and "pause" not in obj["status"], obj

    ok = {"memory_status": "ok", "gc_stats": [make_gc() | {"backward_seen": "0"}]}
    assert helper.pre_gate(ok, "rc")
    assert not helper.pre_gate({**ok, "gc_stats": [make_gc()]}, "rc")
    assert not helper.pre_gate({"memory_status": "FAIL(exit=1)"}, "rc") and not helper.pre_gate({}, "off")
    assert helper.pre_gate({"memory_status": "ok", "arena_meta": [make_meta()]}, "off")
    assert not helper.pre_gate({"memory_status": "ok", "arena_meta": "not_instrumented"}, "off")
    assert not helper.pre_gate({"memory_status": "ok", "gc_stats": "not_instrumented"}, "rc")
    assert not helper.pre_gate({"memory_status": "ok", "arena_meta": [make_meta(ab=1)]}, "off")


def test_ab_separate_compilers() -> None:
    with tempfile.TemporaryDirectory() as td:
        paths = {n: os.path.join(td, n) for n in ("new", "old", "lib.a", "base.a", "t.bork.in")}
        for name, body in paths.items():
            with open(body, "w") as fh:
                # Each fake compiler builds a program that names it, so a side built by the wrong one is visible.
                fh.write(f'#!/bin/sh\nprintf "#!/bin/sh\\necho 1 # {name}\\n" > "$3"\nchmod +x "$3"\n')
            os.chmod(body, 0o755)
        args = [sys.executable, HELPER_PATH, "ab", "--template", paths["t.bork.in"], "--bork", paths["new"],
                "--baseline-bork", paths["old"], "--baseline-lib", paths["base.a"], "--candidate-lib", paths["lib.a"],
                "--alloc", "small", "--policy", "off", "--max-series", "1", "--timeout-s", "20"]
        row = json.loads(subprocess.run(args, capture_output=True, text=True).stdout)
        assert row["baseline_compiler_sha256"] == helper.file_sha256(paths["old"]), row
        assert row["compiler_sha256"] == helper.file_sha256(paths["new"]), row
        assert row["baseline_binary_sha256"] != row["binary_sha256"], row
        same = json.loads(subprocess.run([a for a in args if a not in ("--baseline-bork", paths["old"])], capture_output=True, text=True).stdout)
        assert same["baseline_compiler_sha256"] == same["compiler_sha256"] and same["cell_id"] != row["cell_id"], same


def test_report_keeps_completed_results() -> None:
    path = os.path.join(TOOLS_DIR, "..", "docs", "mir", "data", "499-m9b", "tables.py")
    spec = importlib.util.spec_from_file_location("m9b_tables", path)
    tables = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(tables)
    row = lambda status, cell="a", schema=4, n=0: {"status": status, "cell_id": cell, "schema_version": schema, "n": n}
    for retry in ("NOT_RUN(campaign_budget)", "TIMEOUT(throughput:20)", "INCOMPLETE(x)"):
        assert tables.pick([row("ok"), row(retry)])["status"] == "ok", retry
        for other in (row(retry, cell="b"), row(retry, schema=5), {"status": retry}):
            assert tables.pick([row("ok"), other]) is other, other
    assert tables.pick([row("INCOMPLETE(x)"), row("ok")])["status"] == "ok"
    assert tables.pick([row("ok", n=1), row("ok", n=2)])["n"] == 2


def test_spent_budget_reuses_a_completed_cell() -> None:
    with tempfile.TemporaryDirectory() as td:
        out = os.path.join(td, "out.jsonl")
        args = base_args(resume=out, budget_exhausted=True)

        def run() -> tuple[int, dict]:
            buf = io.StringIO()
            with mock.patch.object(helper, "run_once", side_effect=AssertionError("measured")), redirect_stdout(buf):
                rc = helper.cmd_run_cell(args)
            return rc, json.loads(buf.getvalue())

        rc, obj = run()
        assert rc == 1 and obj["status"] == "NOT_RUN(campaign_budget)" and obj["cell_id"] and obj["schema_version"], obj
        write_jsonl(out, [{**obj, "status": "ok", "raw_ns": [1]}])
        rc, obj = run()
        assert rc == 0 and obj["status"] == "ok" and obj["resumed"], obj


def test_ab_pre_gate_needs_both_sides() -> None:
    with tempfile.TemporaryDirectory() as td:
        template, lib = os.path.join(td, "t.bork.in"), os.path.join(td, "lib.a")
        for path in (template, lib):
            open(path, "w").close()
        good = {"memory_status": "ok", "gc_stats": [make_gc() | {"backward_seen": "0"}]}
        args = argparse.Namespace(
            template=template, bork=lib, baseline_bork=None, baseline_lib=lib, candidate_lib=lib, rep=None, l=None, n=None,
            alloc="small", policy="rc", k=None, work=None, max_series=1, timeout_s=None, campaign_id=None, require_pre_gate=True, layout=None, baseline_layout=None,
        )
        tp = (0, "1\n", "", 60_000_000, None)
        for bad_side in (0, 1):
            captures = [good, good]
            captures[bad_side] = {"memory_status": "ok", "gc_stats": [make_gc()]}
            buf = io.StringIO()
            with mock.patch.object(helper, "build_template", return_value=(template, "/bin/true")), \
                    mock.patch.object(helper, "run_once", return_value=tp), \
                    mock.patch.object(helper, "capture", side_effect=captures), redirect_stdout(buf):
                rc = helper.cmd_ab(argparse.Namespace(**vars(args)))
            row = json.loads(buf.getvalue())
            assert rc == 1 and row["status"] == "DISQUALIFIED(pre_gate)" and row["verdict"] == "PASS", row
        # An epoch line in Off spoils the capture, so it proves nothing.
        with open(lib, "w") as fh:
            fh.write("bork arena meta: bork gc epoch: ")
        meta = fmt_kv("bork arena meta", make_meta())
        clean = _capture(lib, (0, "ok\n", meta, 1, 10), "off")
        noisy = _capture(lib, (0, "ok\n", meta + "\n" + fmt_kv("bork gc epoch", make_epoch()), 1, 10), "off")
        assert helper.pre_gate(clean, "off"), clean
        assert "in Off mode" in noisy["memory_status"] and not helper.pre_gate(noisy, "off"), noisy


FAKE_BORK = '''#!/usr/bin/env python3
"""A compiler that reports its layout. FAKE says how it misbehaves. A program is its source, its alignment and the bytes of its runtime."""
import os, shutil, sys
here, fake, args = os.path.dirname(os.path.abspath(__file__)), os.environ.get("FAKE", ""), sys.argv[1:]
if args == ["--help"]:
    print("bork build [--layout-report <path>]")
    sys.exit()
value = lambda name: args[args.index(name) + 1]
requested = next((a.split("=", 1)[1] for a in args if a.startswith("--layout=")), "default")
# What `default` stands for is the business of the compiler. DEFAULT plays a later one.
wanted = resolved = (os.environ.get("DEFAULT", "none") if requested == "default" else requested).split(",")
strict, own = "--layout-strict" in args, os.environ.get("BORK_RUNTIME_LIB")
ordinary, profiled = os.path.join(here, "ordinary.a"), os.path.join(here, "pgo.a")
skipped = "none"
if "pgo" in wanted and (own or fake in ("stale", "silent")):
    if strict and fake != "silent":
        sys.exit("error: --layout-strict: pgo (profile STALE: x)")
    wanted, skipped = [w for w in wanted if w != "pgo"] or ["none"], "pgo (profile STALE: x)"
archive = own or (profiled if "pgo" in wanted else ordinary)
linked = ordinary if fake == "links-ordinary" and "pgo" in wanted else archive
with open(value("-o"), "wb") as out:
    out.write(b"#!/bin/true\\n" + open(args[-1], "rb").read() + (b"aligned" if "align" in wanted else b"") + open(linked, "rb").read())
os.chmod(value("-o"), 0o755)
pgo = archive == profiled
with open(value("--layout-report"), "w") if "--layout-report" in args else open(os.devnull, "w") as report:
    for key, val in {
        "requested": requested, "resolved": ",".join(resolved), "effective": ",".join(reversed(wanted)), "strict": str(strict).lower(), "skipped": skipped,
        "pgo_profile_status": "STALE: x" if fake == "says-stale" else "COMPATIBLE", "pgo_profile_sha3_256": "c" * 64, "runtime_archive": archive,
        "runtime_origin": "build.rs, pgo" if pgo else "BORK_RUNTIME_LIB" if own else "build.rs", "runtime_codegen_units": 1 if pgo else "unknown" if own else "default",
        "runtime_rustc": "rustc 1", "ordinary_archive": ordinary, "target": "x86_64", "target_cpu": "znver5", "compiler_llvm": "23.1.3",
    }.items():
        if (fake, key) != ("forgets", "effective"):
            report.write(f"{key} = {val}\\n")
'''


def test_a_program_is_built_with_the_layout_it_is_recorded_with() -> None:
    with tempfile.TemporaryDirectory() as td:
        bork, src, out = (os.path.join(td, n) for n in ("bork", "p.bork", "p"))
        for name, text in (("bork", FAKE_BORK), ("p.bork", "x"), ("ordinary.a", "ordinary"), ("pgo.a", "profiled"), ("mine.a", "mine"), ("copy.a", "profiled")):
            with open(os.path.join(td, name), "w") as fh:
                fh.write(text)
        os.chmod(bork, 0o755)
        lib = lambda name: os.path.join(td, name)

        def build(layout: str | None, runtime: str | None = None, fake: str = "", default: str = "none") -> dict | str:
            with mock.patch.dict(os.environ, {"FAKE": fake, "DEFAULT": default, "BORK_RUNTIME_LIB": lib("mine.a")}):  # a variable of the caller must not leak in
                try:
                    helper.build_program(bork, src, out, runtime, layout)
                except (RuntimeError, KeyError) as exc:
                    assert not os.path.exists(out) and not os.path.exists(out + ".layout.json"), "a refused program must not stay behind"
                    return str(exc)
            assert not [f for f in os.listdir(td) if f.endswith((".tmp", ".check", ".report"))]
            return helper.built(out)

        for layout, effective, archive in ((None, "none", "ordinary.a"), ("none", "none", "ordinary.a"), ("align", "align", "ordinary.a"),
                                           ("pgo", "pgo", "pgo.a"), ("pgo,align", "align,pgo", "pgo.a"), ("align,pgo", "align,pgo", "pgo.a")):
            got = build(layout)
            assert got["runtime_path"] == lib(archive), (layout, got)
            assert got["layout"]["effective"] == got["layout"]["resolved"] == effective and got["layout"]["requested"] == (effective if layout else "default"), got
            assert got["layout"]["strict"] == "true", got
            assert got["layout"]["runtime_sha256"] == helper.file_sha256(lib(archive)) and got["layout"]["artifact_sha256"] == helper.file_sha256(out)
            assert set(got["layout"]) == set(helper.LAYOUT_FIELDS), got
        assert build(None, lib("mine.a"))["layout"]["runtime_origin"] == "BORK_RUNTIME_LIB"
        # Every way to get something else than asked for is an error, also when the compiler does not say so.
        assert "STALE" in build("pgo", fake="stale")
        assert "want pgo, that is pgo, but effective none, skipped pgo (profile STALE: x)" in build("pgo", fake="silent")
        # M7 may give `default` another meaning. The harness learns it from the compiler, and a fallback of the new default is refused as well.
        for request in (None, "default"):
            got = build(request, default="align,pgo")
            assert (got["layout"]["requested"], got["layout"]["resolved"], got["runtime_path"]) == ("default", "align,pgo", lib("pgo.a")), got
            assert "but effective align" in build(request, default="align,pgo", fake="silent")
            assert "STALE" in build(request, default="align,pgo", fake="stale")
            assert "not linked with the PGO runtime" in build(request, default="pgo", fake="links-ordinary")
        got = build("none", default="align,pgo")["layout"]
        assert (got["requested"], got["resolved"], got["effective"]) == ("none", "none", "none"), "`none` is not the default"
        assert "layout mismatch" in build("align,pgo", fake="silent")
        assert "not linked with the PGO runtime" in build("pgo", fake="links-ordinary")
        assert "not linked with the PGO runtime" in build("align,pgo", fake="links-ordinary")
        assert "says pgo, but the profile is STALE" in build("pgo", fake="says-stale")
        assert "layout without ['effective']" in build("align", fake="forgets")
        assert "leave --runtime-lib out" in build("pgo", lib("copy.a"))
        # A program swapped after the build is noticed.
        build("align")
        with open(out, "a") as fh:
            fh.write("other")
        try:
            helper.built(out)
            raise AssertionError("a changed program was accepted")
        except RuntimeError as exc:
            assert "not the program" in str(exc)
        with open(out + ".layout.json", "w") as fh:
            fh.write("{")
        try:
            helper.built(out)
            raise AssertionError("a damaged record was accepted")
        except RuntimeError as exc:
            assert "damaged" in str(exc)

        # Resume: the program of before is used only while it is what a build would give now. It is never rebuilt behind the user's back.
        def keep(layout: str | None, runtime: str | None = None, campaign: str | None = None) -> str:
            cmd = [sys.executable, HELPER_PATH, "build-program", "--bork", bork, "--src", src, "--out", out, "--keep"]
            for flag, val in (("--layout", layout), ("--runtime-lib", runtime), ("--campaign", campaign)):
                cmd += [flag, val] if val else []
            r = subprocess.run(cmd, capture_output=True, text=True)
            assert (r.returncode == 0) == (r.stderr == ""), r.stderr
            return r.stderr
        build("align")
        first = os.stat(out).st_mtime_ns
        assert keep("align") == "" and os.stat(out).st_mtime_ns == first, "used, not rebuilt"
        assert "layout mismatch" in keep("none") and "layout mismatch" in keep(None)
        assert "the runtime changed since" in keep("align", lib("mine.a"))
        with open(lib("ordinary.a"), "a") as fh:
            fh.write("!")
        assert "the runtime changed since" in keep("align")
        with open(lib("ordinary.a"), "w") as fh:
            fh.write("ordinary")
        assert keep("align") == ""
        os.rename(out + ".layout.json", out + ".away")
        assert "without a layout record" in keep("align") and "without a layout record" in keep(None, lib("mine.a"))
        os.rename(out + ".away", out + ".layout.json")
        with open(out, "a") as fh:
            fh.write("other")
        assert "not the program" in keep("align")

        # One campaign file, one schema.
        campaign = lib("campaign.jsonl")
        build("align")
        write_jsonl(campaign, [{"schema_version": helper.SCHEMA_VERSION, "workload": "w"}, {"pair": "p", "status": "NOT_RUN(campaign_budget)"}])
        assert keep("align", campaign=campaign) == ""
        write_jsonl(campaign, [{"schema_version": helper.SCHEMA_VERSION, "workload": "w"}, {"schema_version": 9, "workload": "w"}])
        assert "rows of schema 9" in keep("align", campaign=campaign)

        # A cell whose program is not what was asked for, or runs another runtime than the row would name, is not measured.
        for change in ({"layout": "pgo"}, {"lib_sha256": HASH_C}):
            args = base_args(**{"binary": out, "layout": "align", "lib_sha256": helper.file_sha256(lib("ordinary.a")), **change})
            buf = io.StringIO()
            with mock.patch.object(helper, "run_once", side_effect=AssertionError("measured")), redirect_stdout(buf):
                assert helper.cmd_run_cell(args) == 1
            assert json.loads(buf.getvalue())["status"].startswith("FAIL(layout:"), buf.getvalue()

        # An older compiler: as before with a library, refused with a layout.
        old = lib("old")
        with open(old, "w") as fh:
            fh.write('#!/bin/sh\ncp /bin/true "$3"\n')
        os.chmod(old, 0o755)
        helper.build_program(old, src, out, lib("mine.a"), None)
        assert helper.built(out) == {}
        for args in ((lib("mine.a"), "align"), (None, None)):
            try:
                helper.build_program(old, src, out, *args)
                raise AssertionError("accepted")
            except RuntimeError as exc:
                assert "cannot report" in str(exc)

        # The whole runner: the header, the rows and the hash of the runtime agree, and a fallback measures nothing.
        run = lambda *extra, fake="": subprocess.run(
            ["bash", BENCH_SH, "--mode", "smoke", "--bork", bork, "--runs", "1", "--workloads", "^long_cascade$", "--allocs", "small", "--policies", "off", *extra],
            capture_output=True, text=True, env={**os.environ, "FAKE": fake})
        r = run("--layout", "pgo", "--budget-s", "0")
        row = json.loads(next(l for l in r.stdout.splitlines() if l.startswith("{")))
        want = helper.file_sha256(lib("pgo.a"))
        assert f"lib_sha256={want} layout=pgo" in r.stdout and row["lib_sha256"] == row["layout"]["runtime_sha256"] == want, r.stdout + r.stderr
        for fake in ("stale", "silent", "links-ordinary"):
            r = run("--layout", "pgo", fake=fake)
            assert r.returncode == 2 and "{" not in r.stdout, (fake, r.stdout, r.stderr)
        assert run("--layout", "pgo", "--runtime-lib", lib("copy.a")).returncode == 2


def test_accept_checks_the_layout_of_every_row() -> None:
    def errors(change=None, layout: str | None = "default", pairs=None, base: dict | None = None) -> str:
        rows, paired = make_full_rows(), make_paired_rows()
        for row in rows:
            row["layout"] = base or make_layout()
        for row in paired:
            row["layout"], row["ctl_layout"] = base or make_layout(), base or make_layout()
        if change:
            change(rows)
        if pairs:
            pairs(paired)
        with tempfile.TemporaryDirectory() as td:
            a, b = os.path.join(td, "rows.jsonl"), os.path.join(td, "pairs.jsonl")
            write_jsonl(a, rows)
            write_jsonl(b, paired)
            err = io.StringIO()
            args = argparse.Namespace(manifest=MANIFEST_PATH, jsonl=a, expect_k="1", expect_work="0", bork_sha256=HASH_A, lib_sha256=HASH_B, bork_sha256_post=None,
                                      lib_sha256_post=None, layout=layout, paired_diff_jsonl=b, require_paired_diff=True)
            with mock.patch.object(sys, "stderr", err):
                rc = helper.cmd_validate_accept(args)
            assert (rc == 0) == (err.getvalue() == ""), err.getvalue()
            return err.getvalue()

    one = lambda **change: lambda rows: rows[7].update(layout={**rows[7]["layout"], **change})
    every = lambda **change: lambda rows: [row.update(layout={**row["layout"], **change}) for row in rows]
    pgo = {"layout": "pgo", "base": make_layout("pgo")}
    assert errors() == "" and errors(**pgo) == "" and errors(layout="none", base=make_layout("none")) == ""
    assert errors(layout="pgo,align", base=make_layout("align,pgo")) == ""
    # The request, what it stands for, and what was applied.
    assert "want align, requested default" in errors(layout="align")
    assert "want none, requested default" in errors(layout="none"), "`default` does not show that `none` was asked for"
    assert "want default, requested none" in errors(base=make_layout("none"))
    assert errors(base=make_layout("default", "align")) == "", "a later default"
    assert "resolved align" in errors(one(resolved="align", effective="align"), layout="none", base=make_layout("none"))
    assert "but effective none" in errors(one(effective="none"), **pgo)
    assert "skipped pgo (x)" in errors(one(skipped="pgo (x)"), **pgo)
    assert "not built with --layout-strict" in errors(one(strict="false")) and "not built with --layout-strict" in errors(one(strict="false"), **pgo)
    assert "need --layout" in errors(layout=None)
    # PGO is what it says.
    assert "profile is STALE" in errors(one(pgo_profile_status="STALE: x"), **pgo)
    assert "the runtime build.rs" in errors(one(runtime_origin="build.rs", runtime_codegen_units="default"), **pgo)
    assert "without pgo in the layout" in errors(one(runtime_origin="build.rs, pgo", runtime_codegen_units="1"))
    assert "codegen units 'default'" in errors(one(runtime_codegen_units="default"), **pgo)
    # Hashes.
    for field in ("runtime_sha256", "artifact_sha256", "pgo_profile_sha3_256"):
        for bad in ("x", "A" * 64, "a" * 63):
            assert f"{field}={bad!r} is not a hash" in errors(one(**{field: bad})), (field, bad)
    assert "is not a hash" in errors(one(pgo_profile_sha3_256="none"), **pgo)
    assert errors(every(pgo_profile_sha3_256="none", pgo_profile_status="MISSING: x"), pairs=lambda rows: [
        row.update({side: {**row[side], "pgo_profile_sha3_256": "none", "pgo_profile_status": "MISSING: x"}}) for row in rows for side in ("layout", "ctl_layout")]) == ""
    assert "another runtime than lib_sha256" in errors(one(runtime_sha256=HASH_C))
    assert "another program than binary_sha256" in errors(one(artifact_sha256=HASH_C))
    assert "another program than binary_sha256" in errors(lambda rows: rows[7].update(binary_sha256=HASH_C))
    # One campaign: each of these is a valid layout of its own.
    for field, other in (("pgo_profile_sha3_256", HASH_A), ("runtime_rustc", "rustc 2"), ("compiler_llvm", "24"), ("target_cpu", "znver4"), ("target", "y"), ("linker", "LLD")):
        found = errors(one(**{field: other}), **pgo)
        assert "not of the same campaign" in found and field in found and found.count("ERROR") == 1, found
    assert "not of the same campaign" in errors(one(resolved="align", effective="align")), "two meanings of default"
    found = errors(pairs=lambda rows: rows[3].update(ctl_layout=make_layout(linker="LLD")))
    assert "ctl_layout: not of the same campaign" in found, found
    # No record, or half of one.
    assert "layout without ['linker']" in errors(one(linker=None)) and "layout without ['strict']" in errors(one(strict=True))
    assert "layout not recorded" in errors(lambda rows: rows[7].pop("layout"))
    assert "ctl_layout: layout mismatch" in errors(pairs=lambda rows: rows[0].update(ctl_layout=make_layout("align")))
    assert "ctl_layout: linked with another runtime" in errors(pairs=lambda rows: rows[0].update(ctl_layout=make_layout(runtime_sha256=HASH_C)))

    # History (schema 1-9): valid as what it is, and no proof of any layout, `none` and `default` included.
    for schema in (5, 9):
        assert errors(lambda rows: make_historical(rows, schema), layout=None, pairs=make_historical) == "", schema
    for layout in ("none", "default", "pgo"):
        assert f"the layout is unknown, which does not show `{layout}`" in errors(make_historical, layout=layout, pairs=make_historical)
    # History and new rows are not one campaign, whichever is the odd one out.
    for layout in (None, "default"):
        assert "1 rows from before schema 10 and 255 new ones" in errors(lambda rows: make_historical(rows[7:8]), layout=layout)
        assert "255 rows from before schema 10 and 1 new ones" in errors(lambda rows: make_historical(rows[1:]), layout=layout)
    assert "a new row beside a matrix of historical ones" in errors(make_historical, layout=None)
    assert "the matrix is new" in errors(pairs=make_historical)
    for schema in (None, "10", True, 0, helper.SCHEMA_VERSION + 1):
        assert "unknown schema_version" in errors(lambda rows: rows[7].update(schema_version=schema)), schema


def main() -> int:
    test_resume_identity_covers_the_measurement_setup()
    test_stable_loop_wants_n_plus_one_arenas()
    test_result_equal_to_a_marker_is_not_a_marker()
    test_throughput_env_and_history()
    test_runner_guards()
    test_work_validation()
    test_accept_rejects_incomplete_rows()
    test_timeout_kills_the_process_group()
    test_resume_and_cell_identity()
    test_ab_verdict_and_phase_contract()
    test_run_cell_invariants()
    test_paired_diff_and_retry()
    test_accept_mode_negative_cases()
    test_epoch_validation()
    test_memo_validation()
    test_prune_records()
    test_propagation_records()
    test_hint_records()
    test_boundary_records()
    test_the_hint_and_the_scan_share_one_budget()
    test_accept_checks_every_stored_memo_record()
    test_pause_flag_and_pre_gate()
    test_ab_separate_compilers()
    test_ab_pre_gate_needs_both_sides()
    test_report_keeps_completed_results()
    test_spent_budget_reuses_a_completed_cell()
    test_a_program_is_built_with_the_layout_it_is_recorded_with()
    test_accept_checks_the_layout_of_every_row()
    print("test_bench_adaptive_helper: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
