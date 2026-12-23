#!/usr/bin/env python3
"""Standard-library helper for tools/bench_adaptive.sh (monotonic timing, steady RSS, stats & validation)."""
from __future__ import annotations

import argparse
import hashlib
import itertools
import json
import math
import os
import re
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time


KV_RE = re.compile(r"([a-zA-Z_][a-zA-Z0-9_]*)=([^\s]+)")
STRICT_U64_RE = re.compile(r"^(?:0|[1-9][0-9]*)$")
STRICT_I64_RE = re.compile(r"^-?(?:0|[1-9][0-9]*)$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
U64_MAX = (1 << 64) - 1
I64_MIN = -(1 << 63)
I64_MAX = (1 << 63) - 1

EXPECTED_ALLOCS = ("paged", "small")
EXPECTED_POLICIES = ("off", "rc", "rc-hybrid", "tracing")
EXPECTED_WORKLOAD_COUNT = 32
EXPECTED_CELL_COUNT = EXPECTED_WORKLOAD_COUNT * len(EXPECTED_ALLOCS) * len(EXPECTED_POLICIES)
EXPECTED_PAIRED_DIFFS = ("alloc_ref_lifecycle_ns_diff", "ref_update_ns_diff")
STEADY_WORKLOADS = frozenset({
    "adaptive_large_group_retention",
    "last_root_then_idle_loop",
    "survivors_1",
    "survivors_1000",
    "survivors_10000",
    "survivors_ctl_1",
    "survivors_ctl_1000",
    "survivors_ctl_10000",
})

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

ARENA_STATS_U64_FIELDS = ("arenas", "allocated_bytes", "peak_live_bytes", "peak_footprint_bytes")
ARENA_META_U64_FIELDS = (
    "peak_controls",
    "controls_capacity",
    "peak_controls_capacity",
    "live_payloads",
    "peak_payloads",
    "class_reserved_bytes",
    "class_live_bytes",
    "drop_capacity_bytes",
    "peak_drop_capacity_bytes",
    "meta_bytes",
    "dynamic_small",
    "dynamic_paged",
    "adaptive_backward",
    "hidden_backward",
)
GC_CAUSE_FIELDS = (
    "cause_forced",
    "cause_eager",
    "cause_active",
    "cause_pressure",
    "cause_pressure_empty",
)
GC_STATS_U64_FIELDS = (
    "polls",
    "counted_polls",
    "blocked",
    "skipped",
    "deferred",
    "activations",
    "collections",
    "arenas_destroyed",
    *GC_CAUSE_FIELDS,
    "k",
    "work",
)
TIMING_ALWAYS_U64_FIELDS = (
    "analysis_ns",
    "destroy_ns",
    "reclaim_ns",
    "pause_n",
    "pause_samples_bytes",
    "gen_n",
    "prev_left_pending",
    "first_gen_events",
    "first_destroyed",
    "coll_before_first_destroy",
)
TIMING_PAUSE_OPT_FIELDS = ("pause_p50_ns", "pause_p95_ns", "pause_p99_ns", "pause_max_ns")
TIMING_GEN_OPT_FIELDS = ("gen_age_sp_max", "gen_age_sp_mean", "gen_age_ns_max")
TIMING_RLAT_OPT_FIELDS = ("rlat_sp", "rlat_ns")
SNAPSHOT_U64_FIELDS = (
    "class_pages",
    "paged_active_pages",
    "paged_spare_pages",
    "paged_pool_arenas",
    "large_bytes",
    "live_dynamic_arenas",
    "live_dynamic_bytes",
    "class_live_bytes",
    "allocated_bytes",
    "dynamic_small",
    "dynamic_paged",
)


def parse_strict_u64(name: str, raw: object, min_val: int = 0) -> int:
    if not isinstance(raw, str) or not STRICT_U64_RE.fullmatch(raw):
        raise ValueError(f"{name}={raw!r}: expected strict decimal u64")
    val = int(raw)
    if val < min_val or val > U64_MAX:
        raise ValueError(f"{name}={val}: out of range [{min_val}, {U64_MAX}]")
    return val


def parse_strict_i64(name: str, raw: object) -> int:
    if not isinstance(raw, str) or not STRICT_I64_RE.fullmatch(raw):
        raise ValueError(f"{name}={raw!r}: expected strict decimal i64")
    val = int(raw)
    if val < I64_MIN or val > I64_MAX:
        raise ValueError(f"{name}={val}: out of range [{I64_MIN}, {I64_MAX}]")
    return val


def parse_nonneg_float(name: str, raw: object) -> float:
    if not isinstance(raw, str):
        raise ValueError(f"{name}={raw!r}: expected decimal float")
    try:
        val = float(raw)
    except ValueError as exc:
        raise ValueError(f"{name}={raw!r}: invalid float") from exc
    if not math.isfinite(val) or val < 0.0:
        raise ValueError(f"{name}={raw!r}: must be finite and >= 0")
    return val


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


def load_manifest(path: str) -> list[str]:
    names: list[str] = []
    seen: set[str] = set()
    with open(path, "r", encoding="utf-8") as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            if not re.fullmatch(r"[a-zA-Z0-9_]+", line):
                raise ValueError(f"{path}:{lineno}: invalid workload name {line!r}")
            if line in seen:
                raise ValueError(f"{path}:{lineno}: duplicate workload {line!r}")
            seen.add(line)
            names.append(line)
    if not names:
        raise ValueError(f"{path}: empty manifest")
    return names


# 10 (#517): `layout`, how the measured program was built. Rows of an earlier schema do not have it, which means unknown, not `none`.
SCHEMA_VERSION = 10
EPOCH_CAUSES = tuple(f"invalidations_{c}" for c in ("create", "destroy", "attribute", "register", "store", "move_drop", "callback"))
# Cumulative within one process; `epoch`, `stable_ns` and `observed_ns` may be `none`.
EPOCH_COUNTERS = ("invalidations", "gate_activations", *EPOCH_CAUSES, "unchanged_analyses", "comparable_analyses", "missing_tokens")
EPOCH_OPTIONAL = ("epoch", "stable_ns", "observed_ns")
# `bork gc memo:` (#500), R policies only: cumulative; the two times are `none` with timing off.
MEMO_POLICIES = ("rc", "rc-hybrid")
MEMO_NOOPS = ("noop_active", "noop_pressure", "noop_pressure_empty")
MEMO_MISSES = ("miss_none", "miss_epoch", "miss_below", "miss_overflow", "miss_legacy")
MEMO_COUNTERS = ("certified_noop", *MEMO_NOOPS, *MEMO_MISSES)
MEMO_TIMES = ("certified_ns", "certified_max_ns")
# `bork gc prune:` (#501), stored in the memo record of the same marker with this prefix. Population: tracked generations
# that no certificate settled and for which no Full was due.
PRUNE_COUNTERS = tuple(f"prune_{f}" for f in (
    "original_seeds", "checked_seeds", "pruned_seeds", "remaining_seeds", "hits", "misses", "unknown",
    "fully_pruned_batches", "noop_active", "noop_pressure", "resolved_generations", "executed_analyses",
))
# The same record since #511 (schema 7): the propagation inside a batch. Budget of one generation: BASE + PER_MISS * its misses.
PROPAGATION_COUNTERS = tuple(f"prune_{f}" for f in ("propagated_seeds", "scanned_units", "propagation_generations", "propagation_misses"))
PROPAGATION_BASE_BUDGET, PROPAGATION_BUDGET_PER_MISS = 64, 32
# The same record since #512 (schema 8): the owner hint, checked at most once per generation, before the propagation and from its budget.
HINT_MISSES = ("hint_miss_owner_gone", "hint_miss_owner_unproven", "hint_miss_not_found", "hint_miss_limit", "hint_miss_other_target")
HINT_COUNTERS = tuple(f"prune_{f}" for f in ("hint_attempts", "hint_hits", "hint_units", *HINT_MISSES))
# Units of one check by its outcome, (least, most): the owner, the entries looked at (32 at most) and the slot if one was found.
HINT_COSTS = {"hint_hits": (3, 34), "hint_miss_owner_gone": (1, 1), "hint_miss_owner_unproven": (1, 1), "hint_miss_not_found": (1, 33),
              "hint_miss_limit": (33, 33), "hint_miss_other_target": (3, 34)}
# The same record since #502 (schema 9): targets a truncated analysis tested as a boundary, and those at which it stopped.
BOUNDARY_COUNTERS = ("prune_boundary_tests", "prune_boundary_stops")
PAUSE_FLAG_NS = 50_000_000
WORK_KINDS = ("full", "incremental")
WORK_U64_FIELDS = (
    "analyses", "empty_analyzed_sets", "no_garbage_analyses", "seeds", "members", "edges",
    "registry_entries", "visited_slots", "enum_entries",
)
TIMING_WORK_U64_FIELDS = (
    "analysis_ns", "destroy_ns", "empty_sets", "new_set_observations", "revisited_sets",
    "revisited_members", "revisited_edges", "unidentified_sets",
)
PROVENANCE_FIELDS = (
    "schema_version", "campaign_id", "cell_id", "runtime_sha256", "compiler_sha256", "binary_sha256",
    "src_sha256", "harness_sha256", "host", "ops", "rep", "l", "k", "work",
)

# Per-process limit of one benchmark process, and the stage it is in (for TIMEOUT rows).
TIMEOUT_S: float | None = None
STAGE = "unknown"


class CellTimeout(Exception):
    def __init__(self, stdout: str, stderr: str) -> None:
        super().__init__("timeout")
        self.stdout, self.stderr = stdout, stderr


def kill_group(proc: subprocess.Popen) -> None:
    """Kills the whole process group, so a child of `/usr/bin/time` cannot survive as an orphan."""
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def watched(proc: subprocess.Popen, wait):
    """Runs the blocking `wait()` under a watchdog and returns `(result, timed_out)`.

    Not `wait(timeout=...)`: CPython polls there with sleeps doubling up to 50 ms, which quantises every timing.
    """
    fired = threading.Event()

    def expire() -> None:
        fired.set()
        kill_group(proc)

    timer = threading.Timer(TIMEOUT_S, expire) if TIMEOUT_S is not None else None
    if timer:
        timer.start()
    try:
        return wait(), fired.is_set()
    except BaseException:
        kill_group(proc)
        raise
    finally:
        if timer:
            timer.cancel()


# From this schema on a row says how its program was built.
LAYOUT_SCHEMA = 10
LAYOUT_FIELDS = (
    "requested", "resolved", "effective", "strict", "skipped", "pgo_profile_status", "pgo_profile_sha3_256", "runtime_sha256", "runtime_origin",
    "runtime_codegen_units", "runtime_rustc", "target", "target_cpu", "compiler_llvm", "linker", "artifact_sha256",
)
# What is known about a runtime by where it comes from.
RUNTIME_UNITS = {"build.rs": "default", "build.rs, pgo": "1", "BORK_RUNTIME_LIB": "unknown"}


def layout_names(layout: str | None) -> str:
    """One spelling per request: `pgo,align` and `align,pgo` are the same build. `default` stays `default`: only the compiler knows what it stands for."""
    return ",".join(sorted(layout.split(","))) if layout else "default"


def layout_errors(layout: object, want: str | None) -> list[str]:
    """Why a row or a build does not show that it was built as `want` (no `want` is `default`). No record is an error, never a pass."""
    if not isinstance(layout, dict):
        return ["layout not recorded"]
    if wrong := [f for f in LAYOUT_FIELDS if not isinstance(layout.get(f), str) or not layout[f]]:
        return [f"layout without {wrong}"]
    errs = [f"layout: {f}={layout[f]!r} is not a hash" for f in ("runtime_sha256", "artifact_sha256") if not HEX64_RE.fullmatch(layout[f])]
    want, resolved, effective = layout_names(want), layout["resolved"], layout["effective"]
    # An alias resolves to what the compiler says; anything else resolves to itself.
    if layout["requested"] != want or (want != "default" and resolved != want) or resolved == "default":
        errs.append(f"layout mismatch: want {want}, requested {layout['requested']}, resolved {resolved}")
    if effective != resolved or layout["skipped"] != "none":
        errs.append(f"layout mismatch: want {want}, that is {resolved}, but effective {effective}, skipped {layout['skipped']}")
    if layout["strict"] != "true":
        errs.append("not built with --layout-strict")
    if RUNTIME_UNITS.get(layout["runtime_origin"]) != layout["runtime_codegen_units"]:
        errs.append(f"a runtime from {layout['runtime_origin']!r} with codegen units {layout['runtime_codegen_units']!r}")
    status, profile = layout["pgo_profile_status"], layout["pgo_profile_sha3_256"]
    if not HEX64_RE.fullmatch(profile) and (profile != "none" or status == "COMPATIBLE"):
        errs.append(f"layout: pgo_profile_sha3_256={profile!r} is not a hash, the profile is {status}")
    pgo = "pgo" in effective.split(",")
    if pgo and (status != "COMPATIBLE" or layout["runtime_origin"] != "build.rs, pgo"):
        errs.append(f"layout says pgo, but the profile is {status} and the runtime {layout['runtime_origin']}")
    if not pgo and layout["runtime_origin"] == "build.rs, pgo":
        errs.append("the PGO runtime was linked without pgo in the layout")
    return errs


def campaign_errors(rows: list[tuple[str, object]]) -> list[str]:
    """`rows`: (name, layout). The programs of one campaign differ in themselves only: one request, one profile, one runtime, one toolchain, one target."""
    errs, first = [], None
    for name, layout in rows:
        if not isinstance(layout, dict):
            continue  # layout_errors has it
        common = {f: layout.get(f) for f in LAYOUT_FIELDS if f != "artifact_sha256"}
        first = first or (name, common)
        if differ := [f for f in common if common[f] != first[1][f]]:
            errs.append(f"{name}: not of the same campaign as {first[0]}: {', '.join(f'{f} {common[f]!r}, there {first[1][f]!r}' for f in differ)}")
    return errs


def linker_version() -> str:
    try:
        name = subprocess.run(["clang", "-print-prog-name=ld"], capture_output=True, text=True, timeout=30).stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        return "unavailable"
    return tool_version(name) if name else "unavailable"


def reports_layout(bork: str) -> bool:
    return "--layout-report" in subprocess.run([bork, "--help"], capture_output=True, text=True).stdout


def build_program(bork: str, src: str, binary: str, runtime_lib: str | None, layout: str | None) -> None:
    """Builds `src` and stores what was really built in `binary + ".layout.json"`. Raises rather than leave a program with another layout.

    Always strict. Without a `layout` the default of the compiler is built, which may be a compiler too old to report.
    """
    if runtime_lib and "pgo" in layout_names(layout).split(","):
        raise RuntimeError("pgo chooses the runtime itself: leave --runtime-lib out")
    reports = reports_layout(bork)
    if not reports and (layout or not runtime_lib):
        raise RuntimeError("this compiler cannot report its layout and its runtime: no --layout, and --runtime-lib is needed")
    env = {k: v for k, v in os.environ.items() if k != "BORK_RUNTIME_LIB"}

    def build(out: str, args: list[str], lib: str | None) -> None:
        proc = subprocess.run([bork, "build", *args, "-o", out, src], env={**env, "BORK_RUNTIME_LIB": lib} if lib else env, capture_output=True, text=True)
        if proc.returncode != 0:
            raise RuntimeError(f"bork build failed for {src}: {proc.stderr.strip()}")

    report, sidecar, tmp = binary + ".report", binary + ".layout.json", binary + ".tmp"
    for stale in (report, sidecar, binary):
        if os.path.exists(stale):
            os.remove(stale)
    build(tmp, [f"--layout={layout or 'default'}", "--layout-strict", "--layout-report", report] if reports else [], runtime_lib)
    if reports:
        with open(report, "r", encoding="utf-8") as fh:
            said = dict(line.rstrip("\n").split(" = ", 1) for line in fh)
        os.remove(report)
        archive, ordinary = said.pop("runtime_archive", ""), said.pop("ordinary_archive", "")
        result = {
            **said, **{f: layout_names(said[f]) for f in ("requested", "resolved", "effective") if f in said},
            "runtime_sha256": file_sha256(archive), "linker": linker_version(), "artifact_sha256": file_sha256(tmp),
        }
        errs = layout_errors(result, layout)
        if runtime_lib and result["runtime_sha256"] != file_sha256(runtime_lib):
            errs.append(f"linked {archive}, not {runtime_lib}")
        if not errs and "pgo" in result["effective"].split(","):
            # The word of the compiler is not enough: a build that names the archive itself must give the same program.
            rest = ",".join(name for name in result["effective"].split(",") if name != "pgo") or "none"
            check = binary + ".check"
            build(check, [f"--layout={rest}", "--layout-strict"], archive)
            if result["runtime_sha256"] == file_sha256(ordinary) or file_sha256(check) != file_sha256(tmp):
                errs.append("reported pgo, but the program is not linked with the PGO runtime")
            os.remove(check)
        if errs:
            os.remove(tmp)
            raise RuntimeError("; ".join(errs))
        with open(sidecar, "w", encoding="utf-8") as fh:
            json.dump({"layout": result, "runtime_path": archive}, fh)
    os.replace(tmp, binary)


def built(binary: str) -> dict:
    """What `build_program` stored: `layout` and `runtime_path`; empty for a compiler that does not report. A program changed since is an error."""
    try:
        with open(binary + ".layout.json", "r", encoding="utf-8") as fh:
            stored = json.load(fh)
        layout, _ = stored["layout"], stored["runtime_path"]
        artifact = layout["artifact_sha256"]
    except FileNotFoundError:
        return {}
    except (ValueError, KeyError, TypeError) as exc:
        raise RuntimeError(f"{binary}: damaged layout record ({exc!r})") from exc
    if artifact != file_sha256(binary):
        raise RuntimeError(f"{binary} is not the program its layout record describes")
    return stored


def check_reused(bork: str, binary: str, runtime_lib: str | None, layout: str | None) -> None:
    """A resumed campaign measures the program it built before, so that one has to be what a build would give now. Raises if not; it is never rebuilt."""
    stored = built(binary)
    if not stored:
        if layout or not runtime_lib or reports_layout(bork):
            raise RuntimeError(f"{binary} was built before without a layout record; start a new campaign file")
        return
    errs = layout_errors(stored["layout"], layout)
    if stored["layout"].get("runtime_sha256") != file_sha256(runtime_lib or stored["runtime_path"]):
        errs.append("the runtime changed since")
    if errs:
        raise RuntimeError(f"{binary}, built before: {'; '.join(errs)}")


def check_same_campaign(path: str) -> None:
    """A campaign file holds rows of one schema. Raises if `path` already has rows from before: their layout is unknown, and they must not mix with new ones."""
    # Failed paired differences carry no schema; they never stand alone.
    rows = [row for row in read_jsonl_rows(path) if "pair" not in row or "schema_version" in row]
    old = sorted({str(row.get("schema_version")) for row in rows if row.get("schema_version") != SCHEMA_VERSION})
    if old:
        raise RuntimeError(f"{path} has rows of schema {', '.join(old)}, this harness writes {SCHEMA_VERSION}: start a new file")


def file_sha256(path: str | None) -> str | None:
    if not path or not os.path.isfile(path):
        return None
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def harness_sha256() -> str:
    here = os.path.dirname(os.path.abspath(__file__))
    parts = [file_sha256(os.path.join(here, n)) or "" for n in ("bench_adaptive_helper.py", "bench_adaptive.sh")]
    return hashlib.sha256("".join(parts).encode()).hexdigest()


def tool_version(cmd: str) -> str:
    try:
        out = subprocess.run([cmd, "--version"], capture_output=True, text=True, timeout=30).stdout
    except (OSError, subprocess.TimeoutExpired):
        return "unavailable"
    return out.splitlines()[0] if out else "unavailable"


def proc_field(path: str, key: str) -> str:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            for line in fh:
                if line.startswith(key):
                    return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return "unknown"


def host_info() -> dict[str, str]:
    u = os.uname()
    return {
        "hostname": u.nodename,
        "kernel": u.release,
        "cpu": proc_field("/proc/cpuinfo", "model name"),
        "ram": proc_field("/proc/meminfo", "MemTotal"),
        "allocator_libc": " ".join(os.confstr("CS_GNU_LIBC_VERSION").split()),
        "rustc": tool_version("rustc"),
        "clang": tool_version("clang"),
    }


def provenance(args: argparse.Namespace, **extra: object) -> dict:
    """Row provenance. `cell_id` covers everything that makes two measurements comparable."""
    compiler = getattr(args, "bork_sha256", None)
    runtime = getattr(args, "lib_sha256", None)
    identity = {
        "schema_version": SCHEMA_VERSION,
        "mode": getattr(args, "mode", None),
        "workload": getattr(args, "workload", None),
        "src_sha256": file_sha256(getattr(args, "src", None)),
        "runtime_sha256": runtime,
        "compiler_sha256": compiler,
        "harness_sha256": harness_sha256(),
        "alloc": getattr(args, "alloc", None),
        "policy": getattr(args, "policy", None),
        # The effective setting: accept forbids overrides, so it is the expected default there.
        "k": getattr(args, "k", None) or getattr(args, "expect_k", None),
        "work": getattr(args, "work", None) or getattr(args, "expect_work", None),
        "rep": getattr(args, "rep", None),
        "l": getattr(args, "l", None),
        "n": getattr(args, "n", None),
        "runs": getattr(args, "runs", None),
        "ops": getattr(args, "ops", None),
        "binary_sha256": file_sha256(getattr(args, "binary", None)),
        "layout": built(args.binary).get("layout") if getattr(args, "binary", None) else None,
        "cpu_affinity": sorted(os.sched_getaffinity(0)),
        "rss_overhead": bool(getattr(args, "rss_overhead", False)),
        "steady": bool(getattr(args, "steady", False)),
        "rlat": bool(getattr(args, "rlat", False)),
        "check": getattr(args, "check", None),
        "expect_exit": getattr(args, "expect_exit", None),
        # `timeout_s` is deliberately not identity: the times of a completed run do not depend on the limit.
        "host": host_info(),
        **extra,
    }
    cell_id = hashlib.sha256(json.dumps(identity, sort_keys=True).encode()).hexdigest()
    row = {
        **identity,
        "cell_id": cell_id,
        "campaign_id": getattr(args, "campaign_id", None) or "adhoc",
        "timeout_s": getattr(args, "timeout_s", None),
        "started_unix": int(time.time()),
        "allocator": identity["alloc"],
    }
    for key, val in (("bork_sha256", compiler), ("lib_sha256", runtime)):
        if val:
            row[key] = val
    return row


def read_jsonl_rows(path: str) -> list[dict]:
    """Rows of a campaign file. A truncated or foreign line is never a result."""
    rows = []
    if not os.path.isfile(path):
        return rows
    with open(path, "r", encoding="utf-8") as fh:
        for line in fh:
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(obj, dict):
                rows.append(obj)
    return rows


def find_completed(path: str, cell_id: str, runs: int) -> dict | None:
    for row in reversed(read_jsonl_rows(path)):
        if row.get("cell_id") == cell_id and row.get("status") == "ok" and len(row.get("raw_ns") or []) == runs:
            return row
    return None


def lines_at(text: str, prefix: str, at: str) -> list[dict[str, str]]:
    return [d for d in parse_prefixed_kv(text, prefix) if d.get("at") == at]


def validate_work(lines: object, collections: int | None, label: str = "gc_work") -> list[str]:
    # A certified no-op (#500) is neither an analysis nor a collection, so this holds with certificates too.
    if not isinstance(lines, list) or not all(isinstance(d, dict) for d in lines) or sorted(str(d.get("kind")) for d in lines) != sorted(WORK_KINDS):
        return [f"INCOMPLETE({label}_missing)"]
    errs, total = [], 0
    for d in lines:
        if d.get("status") != "ok":
            errs.append(str(d.get("status") or f"INCOMPLETE({label})"))
        try:
            vals = {f: parse_strict_u64(f"{label}.{f}", d.get(f), 0) for f in WORK_U64_FIELDS}
        except ValueError as exc:
            errs.append(str(exc))
            continue
        total += vals["analyses"]
        if max(vals["empty_analyzed_sets"], vals["no_garbage_analyses"]) > vals["analyses"]:
            errs.append(f"{label}.{d['kind']}: empty/no_garbage exceed analyses")
    if not errs and collections is not None and total != collections:
        errs.append(f"{label}: analyses={total} != collections={collections}")
    return errs


def validate_timing_work(timing_lines: object, work_lines: object, collections: int | None) -> list[str]:
    """`work_lines` must come from the same (timing) run as `timing_lines`."""
    errs = validate_work(work_lines, collections, "timing_run_work")
    if not isinstance(timing_lines, list) or sorted(str(d.get("kind")) for d in timing_lines) != sorted(WORK_KINDS):
        return errs + ["INCOMPLETE(timing_work_missing)"]
    if errs:
        return errs
    work = {d["kind"]: d for d in work_lines}
    for d in timing_lines:
        if d.get("status") != "ok":
            errs.append(str(d.get("status") or "INCOMPLETE(timing_work)"))
        try:
            v = {f: parse_strict_u64(f"timing_work.{f}", d.get(f), 0) for f in TIMING_WORK_U64_FIELDS}
        except ValueError as exc:
            errs.append(str(exc))
            continue
        w = work[d["kind"]]
        classified = v["empty_sets"] + v["new_set_observations"] + v["revisited_sets"] + v["unidentified_sets"]
        if classified != int(w["analyses"]):
            errs.append(f"timing_work.{d['kind']}: classified={classified} != analyses={w['analyses']}")
        if v["revisited_members"] > int(w["members"]) or v["revisited_edges"] > int(w["edges"]):
            errs.append(f"timing_work.{d['kind']}: revisited work exceeds total work")
    return errs


def validate_epoch(
    lines: object,
    work_lines: object,
    gc_st: dict | None,
    policy: str,
    timing: bool,
    label: str = "gc_epoch",
    markers: tuple[str, ...] | list[str] = ("exit",),
) -> list[str]:
    """The `bork gc epoch:` records of ONE process, in output order. Missing data is never zero.

    `markers` are the ones this kind of measurement must report, in output order: requested snapshots then `exit` for a
    memory run, `exit` for a timing run, and `exit` alone for a stored row that only keeps the `exit` work lines. Each
    needs one epoch record and one work line per kind."""
    if policy == "off":
        return [f"{label}: epoch line in Off mode"] if lines else []
    if not isinstance(lines, list) or not lines or not all(isinstance(d, dict) for d in lines):
        return [f"INCOMPLETE({label}_missing)"]
    if not isinstance(work_lines, list) or not all(isinstance(w, dict) for w in work_lines):
        return [f"INCOMPLETE({label}_without_work)"]
    ats = [str(d.get("at")) for d in lines]
    if len(set(ats)) != len(ats):
        return [f"{label}: duplicate marker in {ats}"]
    absent = [a for a in markers if a not in ats]
    extra = [a for a in ats if a not in markers]
    if absent or extra:
        found = [f"INCOMPLETE({label}_missing:{','.join(absent)})"] if absent else []
        return found + ([f"{label}: unexpected marker {','.join(extra)}"] if extra else [])
    if ats != list(markers):
        return [f"{label}: markers out of order {ats}, want {list(markers)}"]
    foreign = sorted({str(w.get("at")) for w in work_lines} - set(markers))
    if foreign:
        return [f"{label}: work lines at unexpected marker {','.join(foreign)}"]
    for a in markers:
        kinds = sorted(str(w.get("kind")) for w in work_lines if str(w.get("at")) == a)
        if kinds != sorted(WORK_KINDS):
            return [f"INCOMPLETE({label}_work_kinds:{a}:{kinds})"]
    errs: list[str] = []
    previous: dict | None = None
    for d in lines:
        at = str(d.get("at"))
        where = f"{label}[{at}]"
        try:
            v: dict[str, int | None] = {f: parse_strict_u64(f"{where}.{f}", d.get(f), 0) for f in EPOCH_COUNTERS}
            for f in EPOCH_OPTIONAL:
                v[f] = None if d.get(f) == "none" else parse_strict_u64(f"{where}.{f}", d.get(f), 0)
            analyses = sum(parse_strict_u64(f"{where}.analyses", w.get("analyses"), 0) for w in work_lines if w.get("at") == at)
        except ValueError as exc:
            errs.append(str(exc))
            continue
        epoch = v["epoch"]
        if sum(v[f] for f in EPOCH_CAUSES) != v["invalidations"]:
            errs.append(f"{where}: causes do not sum to invalidations")
        if epoch is None:
            if analyses:
                errs.append(f"{where}: {analyses} analyses before the gate")
            if any(v[f] for f in EPOCH_COUNTERS) or v["stable_ns"] is not None or v["observed_ns"] is not None:
                errs.append(f"{where}: counters or times with epoch=none")
        else:
            # One domain and a whole process: only the first analysis has no predecessor.
            if not v["missing_tokens"] and v["comparable_analyses"] != max(analyses - 1, 0):
                errs.append(f"{where}: comparable={v['comparable_analyses']} != analyses-1 (analyses={analyses})")
            if v["gate_activations"] != 1 or epoch != v["invalidations"] + 1:
                errs.append(f"{where}: epoch={epoch} invalidations={v['invalidations']} gate_activations={v['gate_activations']}")
            if (v["observed_ns"] is not None) != timing or (v["stable_ns"] is not None) != timing:
                errs.append(f"{where}: stable/observed presence does not match timing={int(timing)}")
        if v["stable_ns"] is not None and v["observed_ns"] is not None and v["stable_ns"] > v["observed_ns"]:
            errs.append(f"{where}: stable_ns > observed_ns")
        if not v["unchanged_analyses"] <= v["comparable_analyses"] <= analyses:
            errs.append(f"{where}: unchanged={v['unchanged_analyses']} comparable={v['comparable_analyses']} analyses={analyses}")
        # Two analyses with different tokens need a change in between. Cumulative only: a pair may straddle a marker.
        if v["comparable_analyses"] - v["unchanged_analyses"] > v["invalidations"]:
            errs.append(f"{where}: {v['comparable_analyses'] - v['unchanged_analyses']} changed analyses, {v['invalidations']} invalidations")
        if v["observed_ns"] == U64_MAX:
            errs.append(f"INCOMPLETE({label}_observed_ns_saturated:{at})")
        if v["missing_tokens"]:
            errs.append(f"{where}: missing_tokens={v['missing_tokens']}")
        if previous is not None:
            back = [f for f in (*EPOCH_COUNTERS, *EPOCH_OPTIONAL) if previous[f] is not None and (v[f] is None or v[f] < previous[f])]
            if back:
                errs.append(f"{where}: not monotonic: {back}")
            else:
                delta = lambda f: v[f] - previous[f]
                if delta("unchanged_analyses") > delta("comparable_analyses"):
                    errs.append(f"{where}: delta unchanged > delta comparable")
                if None not in (v["stable_ns"], v["observed_ns"], previous["stable_ns"], previous["observed_ns"]):
                    if delta("stable_ns") > delta("observed_ns"):
                        errs.append(f"{where}: delta stable_ns > delta observed_ns")
        previous = v
    if previous is not None and gc_st is not None and not errs:
        if str(gc_st.get("backward_seen")) != ("0" if previous["epoch"] is None else "1"):
            errs.append(f"{label}: epoch={previous['epoch']} disagrees with backward_seen={gc_st.get('backward_seen')}")
    return errs


PRUNE_TIMES = ("prune_ns", "prune_max_ns")


def memo_records(err: str) -> list[dict[str, str]]:
    """The `bork gc memo:` records, each joined with the `bork gc prune:` record that follows it. A prune record without its
    memo record stays a record of its own, which `validate_memo` rejects."""
    memo, prune = (parse_prefixed_kv(err, f"bork gc {name}:") for name in ("memo", "prune"))
    if prune and [d.get("at") for d in prune] != [d.get("at") for d in memo]:
        return memo + prune
    return [{**m, **{k if k in PRUNE_TIMES else f"prune_{k}": v for k, v in p.items() if k != "at"}} for m, p in itertools.zip_longest(memo, prune, fillvalue={})]


def hint_units_outside_scans(p: dict[str, int]) -> int:
    """The most hint units that generations without a scan can have spent. Such a generation has a candidate without a root. Its hint either proved
    the last one, so it is fully pruned, or missed where nothing had a root, so it was analysed. A scan needs a direct root or a hint hit."""
    room = max(0, min(p["resolved_generations"] - p["propagation_generations"], p["misses"] - p["propagation_misses"]))
    hits = max(0, min(room, p["hint_hits"], p["fully_pruned_batches"], p["hits"] + p["hint_hits"] - p["propagation_generations"]))
    units = HINT_COSTS["hint_hits"][1] * hits
    room = min(room - hits, p["executed_analyses"])
    for f in sorted(HINT_MISSES, key=lambda f: -HINT_COSTS[f][1]):
        n = min(room, p[f])
        units, room = units + HINT_COSTS[f][1] * n, room - n
    return min(units, p["hint_units"])


def prune_errors(v: dict[str, int], where: str, matched: bool) -> list[str]:
    """`validate_memo` requires the propagation counters where the runtime has them; they are 0 only for one from before #511.
    The hint counters (R9) are 0 likewise for one from before #512, the boundary counters (R11) for one from before #502.

    The records are sums over generations. That one generation keeps `hint + scan <= 64 + 32 * N0` cannot be read off them: a generation over its
    budget hides behind one below it. The runtime computes the scan's budget that way and its tests check every generation (`step` in
    `propagate_tests.rs`). The sums must still satisfy what follows from it: R8 for the scans alone, R9 for the checks alone, and R10 for both, where
    only the hint units that cannot have been spent beside a scan are allowed on top of the scans' budgets."""
    p = {f.removeprefix("prune_"): v.get(f, 0) for f in (*PRUNE_COUNTERS, *PROPAGATION_COUNTERS, *HINT_COUNTERS, *BOUNDARY_COUNTERS)}
    scans, scan_misses = p["propagation_generations"], p["propagation_misses"]
    budget = PROPAGATION_BASE_BUDGET * scans + PROPAGATION_BUDGET_PER_MISS * scan_misses
    checks = [(p[f], *HINT_COSTS[f]) for f in ("hint_hits", *HINT_MISSES)]
    return [f"{where}: {text}" for ok, text in (
        (p["checked_seeds"] == p["hits"] + p["misses"], "R6: checked_seeds != hits + misses"),
        (p["pruned_seeds"] == p["hits"] + p["hint_hits"] + p["propagated_seeds"], "R6: pruned_seeds != hits + hint_hits + propagated"),
        (p["remaining_seeds"] == p["original_seeds"] - p["pruned_seeds"], "R6: remaining_seeds != original - pruned"),
        (p["unknown"] <= p["misses"] and p["checked_seeds"] <= p["original_seeds"], "R6: unknown or checked_seeds too high"),
        (p["fully_pruned_batches"] == p["noop_active"] + p["noop_pressure"] <= p["hits"] + p["hint_hits"], "R7: fully_pruned_batches"),
        (p["resolved_generations"] == p["fully_pruned_batches"] + p["executed_analyses"], "R7: resolved_generations"),
        (p["executed_analyses"] <= sum(v[f] for f in MEMO_MISSES if f != "miss_legacy"), "R7: more analyses than certificate misses"),
        (p["propagated_seeds"] <= scan_misses <= p["misses"], "R8: propagated_seeds or propagation_misses too high"),
        (scans <= min(scan_misses, p["hits"] + p["hint_hits"], p["resolved_generations"]), "R8: propagation_generations too high"),
        (scans or not scan_misses, "R8: propagation_misses without a scan"),
        (scans or not p["propagated_seeds"], "R8: propagated_seeds without a scan"),
        (scans or not p["scanned_units"], "R8: scanned_units without a scan"),
        (p["scanned_units"] <= budget, "R8: scanned_units over budget"),
        (p["hint_attempts"] == p["hint_hits"] + sum(p[f] for f in HINT_MISSES), "R9: hint_attempts != hint_hits + misses"),
        (p["hint_attempts"] <= min(p["misses"], p["resolved_generations"]), "R9: hint_attempts too high"),
        (p["hint_hits"] + p["propagated_seeds"] <= p["misses"], "R9: more candidates proven than had no root"),
        (sum(n * least for n, least, _ in checks) <= p["hint_units"] <= sum(n * most for n, _, most in checks), "R9: hint_units out of range"),
        (p["scanned_units"] + p["hint_units"] <= budget + hint_units_outside_scans(p), "R10: hint and scan over their shared budget"),
        (p["boundary_stops"] <= p["boundary_tests"], "R11: more boundary stops than tests"),
        # Only the analysis of a tracked generation with no Full due is truncated: the population of this record.
        (p["executed_analyses"] or not p["boundary_tests"], "R11: boundary_tests without an analysis"),
        (matched or not any(p.values()), "pruning in a mixed pair"),
    ) if not ok]


def validate_memo(
    lines: object,
    gc_st: dict | None,
    policy: str,
    timing: bool,
    label: str = "gc_memo",
    markers: tuple[str, ...] | list[str] = ("exit",),
    matched: bool = True,
    pruning: bool = True,
    propagation: bool = True,
    hint: bool = True,
    boundary: bool = True,
) -> list[str]:
    """The `memo_records` of ONE process, in output order (RFC 0008 §9.6), against its own `gc_st`.

    `matched`: compiler and runtime are both the candidate's, so every poll must be a tracked one. Otherwise the whole
    program polls the ordinary way and nothing may be certified or pruned. `pruning`: the runtime has #501;
    `propagation`: it has #511 too; `hint`: and #512; `boundary`: and #502. A missing counter is an error, never a zero."""
    fields = MEMO_COUNTERS + (PRUNE_COUNTERS if pruning else ()) + (PROPAGATION_COUNTERS if pruning and propagation else ()) + (HINT_COUNTERS if pruning and hint else ()) + (BOUNDARY_COUNTERS if pruning and boundary else ())
    # The first rows of #501 have prune counters without times.
    times = MEMO_TIMES + (PRUNE_TIMES if pruning and isinstance(lines, list) and any(f in d for d in lines if isinstance(d, dict) for f in PRUNE_TIMES) else ())
    if policy not in MEMO_POLICIES:
        return [f"{label}: memo line in {policy} mode"] if lines and lines != "not_instrumented" else []
    if not isinstance(lines, list) or not lines or not all(isinstance(d, dict) for d in lines):
        return [f"INCOMPLETE({label}_missing)"]
    ats = [str(d.get("at")) for d in lines]
    if ats != list(markers):
        absent = [a for a in markers if a not in ats]
        return [f"INCOMPLETE({label}_missing:{','.join(absent)})" if absent else f"{label}: markers {ats}, want {list(markers)}"]
    errs: list[str] = []
    previous: dict[str, int] | None = None
    for d in lines:
        where = f"{label}[{d['at']}]"
        try:
            v = {f: parse_strict_u64(f"{where}.{f}", d.get(f), 0) for f in fields}
            if timing:
                v.update({f: parse_strict_u64(f"{where}.{f}", d.get(f), 0) for f in times})
            elif any(d.get(f) != "none" for f in times):
                errs.append(f"{where}: certified or prune time with timing off")
        except ValueError as exc:
            return errs + [str(exc)]
        if v["certified_noop"] != sum(v[f] for f in MEMO_NOOPS):
            errs.append(f"{where}: R3: certified_noop={v['certified_noop']} != sum of noop_*")
        if timing and (v["certified_max_ns"] > v["certified_ns"] or (v["certified_ns"] and not v["certified_noop"])):
            errs.append(f"{where}: certified_ns={v['certified_ns']} max={v['certified_max_ns']} for {v['certified_noop']} no-ops")
        if "prune_ns" in v and (v["prune_max_ns"] > v["prune_ns"] or (v["prune_ns"] and not v["prune_resolved_generations"])):
            errs.append(f"{where}: prune_ns={v['prune_ns']} max={v['prune_max_ns']} for {v['prune_resolved_generations']} generations")
        if pruning:
            errs.extend(prune_errors(v, where, matched))
        if v["miss_legacy"] and (matched or v["certified_noop"]):
            errs.append(f"{where}: miss_legacy={v['miss_legacy']} certified_noop={v['certified_noop']} (matched pair: {matched})")
        if previous is not None and (back := [f for f in v if v[f] < previous[f]]):
            errs.append(f"{where}: not monotonic: {back}")
        previous = v
    if not isinstance(gc_st, dict):
        return errs + [f"INCOMPLETE({label}_without_gc_stats)"]
    try:
        gc = {f: parse_strict_u64(f"gc_stats.{f}", gc_st.get(f), 0) for f in ("counted_polls", "collections", "deferred", "k", "work", *GC_CAUSE_FIELDS)}
    except ValueError as exc:
        return errs + [str(exc)]
    want = gc["collections"] - gc["cause_forced"] + v["certified_noop"] + v.get("prune_fully_pruned_batches", 0) + gc["deferred"]
    if gc["counted_polls"] != want:
        errs.append(f"{label}: R4: counted_polls={gc['counted_polls']} != {want}")
    want = gc["collections"] - gc["cause_forced"] - gc["cause_eager"]
    if sum(v[f] for f in MEMO_MISSES) != want:
        errs.append(f"{label}: R5: misses={sum(v[f] for f in MEMO_MISSES)} != {want} unforced collections")
    # The causes that WORK=0 rules out for a collection (`validate_runtime`) are ruled out for a no-op too.
    if gc["work"] == 0:
        for f, ruled_out in (("noop_pressure_empty", True), ("noop_active", gc["k"] > 1), ("noop_pressure", gc["k"] == 1),
                             ("prune_noop_active", gc["k"] > 1), ("prune_noop_pressure", gc["k"] == 1)):
            if ruled_out and v.get(f):
                errs.append(f"{label}: WORK=0 rollback violation (K={gc['k']}): {f}={v[f]}")
    return errs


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
    proc = subprocess.Popen(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
    (out, err), timed_out = watched(proc, proc.communicate)
    if timed_out:
        raise CellTimeout(out, err)
    dt = time.perf_counter_ns() - t0
    rss = None
    stderr_lines = []
    for line in err.splitlines():
        if line.startswith("TIME_RSS_KB="):
            try:
                rss = int(line.split("=", 1)[1])
            except ValueError:
                pass
        else:
            stderr_lines.append(line)
    return proc.returncode, out, "\n".join(stderr_lines), dt, rss


def validate_steady_markers(marker_seq: list[tuple[int, int]]) -> tuple[int | None, int | None, str | None]:
    """Validates unique, strictly ordered markers 1001 < 1002 (and optional 1000 < 1001)."""
    counts: dict[int, int] = {}
    events: dict[int, int] = {}
    positions: dict[int, int] = {}
    for idx, (m, ts) in enumerate(marker_seq):
        counts[m] = counts.get(m, 0) + 1
        events[m] = ts
        positions[m] = idx
    for m in (1000, 1001, 1002):
        if counts.get(m, 0) > 1:
            return None, None, f"INCOMPLETE(steady_markers:duplicate_{m})"
    if 1001 not in events or 1002 not in events:
        return None, None, "INCOMPLETE(steady_markers:missing)"
    if 1000 in positions and positions[1000] >= positions[1001]:
        return None, None, "INCOMPLETE(steady_markers:order_1000)"
    if positions[1001] >= positions[1002] or events[1002] <= events[1001]:
        return None, None, "INCOMPLETE(steady_markers:order)"
    return events[1001], events[1002], None


def run_steady_rss(binary: str, env: dict[str, str], sample: bool = True) -> dict:
    """Samples /proc/<pid>/status:VmRSS strictly between markers 1001 and 1002."""
    t_start = time.perf_counter_ns()
    proc = subprocess.Popen(
        [binary],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        bufsize=1,
        start_new_session=True,
    )
    marker_seq: list[tuple[int, int]] = []
    samples: list[tuple[int, int]] = []
    stderr_buf: list[str] = []
    stdout_buf: list[str] = []
    done = threading.Event()

    def read_stdout() -> None:
        assert proc.stdout is not None
        for line in proc.stdout:
            stdout_buf.append(line)
            s = line.strip()
            # Nothing after 1002 is a marker: a program's result (e.g. r=1000) may equal a marker value.
            if s in ("1000", "1001", "1002") and not any(m == 1002 for m, _ in marker_seq):
                marker_seq.append((int(s), time.perf_counter_ns()))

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
    if sample:
        t_smp.start()
    rc, timed_out = watched(proc, proc.wait)
    done.set()
    t_out.join(timeout=2)
    t_err.join(timeout=2)
    if sample:
        t_smp.join(timeout=2)
    total_ns = time.perf_counter_ns() - t_start

    stderr_text = "".join(stderr_buf)
    stdout_text = "".join(stdout_buf)
    if timed_out:
        raise CellTimeout(stdout_text, stderr_text)
    t1, t2, merr = validate_steady_markers(marker_seq)
    if merr is not None or t1 is None or t2 is None:
        return {
            "rc": rc,
            "stdout": stdout_text,
            "stderr": stderr_text,
            "rss_steady_kb": merr or "INCOMPLETE(steady_markers)",
            "steady_n": 0,
            "steady_duration_ns": 0,
            "total_ns": total_ns,
        }
    margin = 1_000_000  # 1 ms margin inside marker boundaries
    inner = [rss for ts, rss in samples if (t1 + margin) <= ts <= (t2 - margin)]
    steady_dur = t2 - t1
    phase_ns = {"build_ns": t1 - t_start, "loop_ns": steady_dur, "teardown_ns": t_start + total_ns - t2}
    if len(inner) < 20:
        return {
            "rc": rc,
            "stdout": stdout_text,
            "stderr": stderr_text,
            "rss_steady_kb": f"INCOMPLETE(steady_samples:{len(inner)})",
            "steady_n": len(inner),
            "steady_duration_ns": steady_dur,
            "total_ns": total_ns,
            **phase_ns,
        }
    return {
        "rc": rc,
        "stdout": stdout_text,
        "stderr": stderr_text,
        "rss_steady_kb": int(statistics.median(inner)),
        "steady_n": len(inner),
        "steady_duration_ns": steady_dur,
        "total_ns": total_ns,
        **phase_ns,
    }


def validate_arena_stats(astats: dict[str, str] | None, label: str = "arena_stats") -> list[str]:
    if not isinstance(astats, dict):
        return [f"missing {label}"]
    errs = []
    for f in ARENA_STATS_U64_FIELDS:
        if f not in astats:
            errs.append(f"missing {label}.{f}")
            continue
        try:
            parse_strict_u64(f"{label}.{f}", astats[f], 0)
        except ValueError as exc:
            errs.append(str(exc))
    return errs


def validate_arena_meta(meta: dict[str, str] | None, alloc: str, label: str = "meta") -> list[str]:
    if not isinstance(meta, dict):
        return [f"missing {label}"]
    errs = []
    if meta.get("allocator") != alloc:
        errs.append(f"{label} allocator mismatch: got {meta.get('allocator')!r}, want {alloc!r}")
    for f in ARENA_META_U64_FIELDS:
        if f not in meta:
            errs.append(f"missing {label}.{f}")
            continue
        try:
            parse_strict_u64(f"{label}.{f}", meta[f], 0)
        except ValueError as exc:
            errs.append(str(exc))
    return errs


def validate_snapshots(
    snap_lines: list[dict[str, str]],
    required_markers: tuple[str, ...] = (),
) -> list[str]:
    errs = []
    seen: set[str] = set()
    for i, s in enumerate(snap_lines):
        if not isinstance(s, dict):
            errs.append(f"snapshot[{i}]: invalid object")
            continue
        if "marker" not in s:
            errs.append(f"snapshot[{i}]: missing marker")
            continue
        try:
            parse_strict_i64(f"snapshot[{i}].marker", s["marker"])
        except ValueError as exc:
            errs.append(str(exc))
            continue
        marker = s["marker"]
        if marker in seen:
            errs.append(f"duplicate snapshot marker={marker}")
        seen.add(marker)
        for f in SNAPSHOT_U64_FIELDS:
            if f not in s:
                errs.append(f"snapshot[{marker}]: missing {f}")
                continue
            try:
                parse_strict_u64(f"snapshot[{marker}].{f}", s[f], 0)
            except ValueError as exc:
                errs.append(str(exc))
    for req in required_markers:
        if req not in seen:
            errs.append(f"INCOMPLETE(snapshot_marker_{req})")
    return errs


def validate_timing(timing_st: dict[str, str] | None, gc_st: dict[str, str] | None) -> list[str]:
    if not isinstance(timing_st, dict):
        return ["missing bork gc timing"]
    status = timing_st.get("status")
    if status != "ok":
        return [status if isinstance(status, str) and status else "INCOMPLETE(timing)"]
    errs = []
    vals: dict[str, int] = {}
    for f in TIMING_ALWAYS_U64_FIELDS:
        if f not in timing_st:
            errs.append(f"INCOMPLETE(timing_missing:{f})")
            continue
        try:
            vals[f] = parse_strict_u64(f"timing.{f}", timing_st[f], 0)
        except ValueError as exc:
            errs.append(str(exc))
    if "reclaim_ns" in vals and "destroy_ns" in vals and vals["reclaim_ns"] > vals["destroy_ns"]:
        errs.append(f"timing reclaim_ns={vals['reclaim_ns']} > destroy_ns={vals['destroy_ns']}")

    colls: int | None = None
    if isinstance(gc_st, dict) and "collections" in gc_st:
        try:
            colls = parse_strict_u64("timing_gc.collections", gc_st["collections"], 0)
        except ValueError as exc:
            errs.append(str(exc))
    else:
        errs.append("INCOMPLETE(timing_collections)")

    if colls is not None:
        for f in TIMING_PAUSE_OPT_FIELDS:
            if f not in timing_st:
                errs.append(f"INCOMPLETE(timing_missing:{f})")
                continue
            raw = timing_st[f]
            if colls > 0:
                try:
                    parse_strict_u64(f"timing.{f}", raw, 0)
                except ValueError:
                    errs.append(f"INCOMPLETE(timing_fields:{f}={raw!r})")
            elif raw != "none":
                errs.append(f"timing.{f}={raw!r} expected 'none' when collections==0")
        # One sample per collection; certified no-ops have their own clock (`bork gc memo:`).
        if "pause_n" in vals and vals["pause_n"] != colls:
            errs.append(f"INCOMPLETE(timing_coverage:pause_n={vals['pause_n']},collections={colls})")

    gen_n = vals.get("gen_n")
    if gen_n is not None:
        for f in TIMING_GEN_OPT_FIELDS:
            if f not in timing_st:
                errs.append(f"INCOMPLETE(timing_missing:{f})")
                continue
            raw = timing_st[f]
            if gen_n > 0:
                try:
                    if f == "gen_age_sp_mean":
                        parse_nonneg_float(f"timing.{f}", raw)
                    else:
                        parse_strict_u64(f"timing.{f}", raw, 0)
                except ValueError as exc:
                    errs.append(str(exc))
            elif raw != "none":
                errs.append(f"timing.{f}={raw!r} expected 'none' when gen_n==0")

    first_destroyed = vals.get("first_destroyed")
    for f in TIMING_RLAT_OPT_FIELDS:
        if f not in timing_st:
            errs.append(f"INCOMPLETE(timing_missing:{f})")
            continue
        raw = timing_st[f]
        if first_destroyed == 0:
            if raw != "none":
                errs.append(f"timing.{f}={raw!r} expected 'none' when first_destroyed==0")
        elif raw != "none":
            try:
                parse_strict_u64(f"timing.{f}", raw, 0)
            except ValueError as exc:
                errs.append(str(exc))
    return errs


def pause_flag(timing_st: dict | None) -> bool | None:
    pause = safe_int((timing_st or {}).get("pause_max_ns"))
    return None if pause is None else pause >= PAUSE_FLAG_NS


def safe_int(raw: object) -> int | None:
    return int(raw) if isinstance(raw, str) and STRICT_U64_RE.fullmatch(raw) else None


def validate_runtime(
    meta: dict[str, str] | None,
    gc_stats: dict[str, str] | None,
    alloc: str,
    policy: str,
    expect_k: str | None,
    expect_work: str | None,
    expect_timing: str | None = None,
    check_blocked_zero: bool = True,
    label: str = "",
) -> list[str]:
    pfx = f"{label}: " if label else ""
    errs = [f"{pfx}{e}" for e in validate_arena_meta(meta, alloc)]
    if policy == "off":
        if gc_stats is not None:
            errs.append(f"{pfx}off mode printed bork gc stats")
        return errs
    if not isinstance(gc_stats, dict):
        errs.append(f"{pfx}missing bork gc stats")
        return errs
    if gc_stats.get("mode") != policy:
        errs.append(f"{pfx}mode mismatch: got {gc_stats.get('mode')!r}, want {policy!r}")
    if gc_stats.get("backward_seen") not in ("0", "1"):
        errs.append(f"{pfx}bad backward_seen: {gc_stats.get('backward_seen')!r}")
    if gc_stats.get("timing") not in ("0", "1"):
        errs.append(f"{pfx}bad timing flag: {gc_stats.get('timing')!r}")
    elif expect_timing is not None and gc_stats.get("timing") != expect_timing:
        errs.append(f"{pfx}timing flag mismatch: got {gc_stats.get('timing')!r}, want {expect_timing!r}")
    if expect_k is not None and gc_stats.get("k") != str(expect_k):
        errs.append(f"{pfx}k mismatch: got {gc_stats.get('k')!r}, want {expect_k!r}")
    if expect_work is not None and gc_stats.get("work") != str(expect_work):
        errs.append(f"{pfx}work mismatch: got {gc_stats.get('work')!r}, want {expect_work!r}")

    parsed: dict[str, int] = {}
    for f in GC_STATS_U64_FIELDS:
        if f not in gc_stats:
            errs.append(f"{pfx}missing gc_stats.{f}")
            continue
        min_v = 1 if f == "k" else 0
        try:
            parsed[f] = parse_strict_u64(f"gc_stats.{f}", gc_stats[f], min_v)
        except ValueError as exc:
            errs.append(f"{pfx}{exc}")

    if "collections" in parsed and all(c in parsed for c in GC_CAUSE_FIELDS):
        csum = sum(parsed[c] for c in GC_CAUSE_FIELDS)
        if parsed["collections"] != csum:
            errs.append(f"{pfx}collections={parsed['collections']} != cause_sum={csum}")

    if check_blocked_zero and "blocked" in parsed and parsed["blocked"] != 0:
        errs.append(f"{pfx}blocked={parsed['blocked']} != 0")

    # Rollback invariant when WORK=0: empty-domain pressure and deferrals never happen;
    # for K > 1, pressure fires before progress so active drain never activates.
    if parsed.get("work") == 0:
        if "cause_pressure_empty" in parsed and parsed["cause_pressure_empty"] != 0:
            errs.append(f"{pfx}WORK=0 rollback violation: cause_pressure_empty={parsed['cause_pressure_empty']} != 0")
        if "deferred" in parsed and parsed["deferred"] != 0:
            errs.append(f"{pfx}WORK=0 rollback violation: deferred={parsed['deferred']} != 0")
        k_val = parsed.get("k")
        if k_val is not None and k_val > 1:
            if parsed.get("activations", 0) != 0 or parsed.get("cause_active", 0) != 0:
                errs.append(
                    f"{pfx}WORK=0 rollback violation (K={k_val}): activations={parsed.get('activations')} cause_active={parsed.get('cause_active')}"
                )
        elif k_val == 1 and parsed.get("cause_pressure", 0) != 0:
            errs.append(
                f"{pfx}WORK=0 rollback violation (K=1): cause_pressure={parsed.get('cause_pressure')} != 0"
            )
    return errs


def validate_config_match(
    mem_meta: dict[str, str],
    mem_gc: dict[str, str] | None,
    timing_meta: dict[str, str] | None,
    timing_gc: dict[str, str] | None,
) -> list[str]:
    errs = []
    if timing_meta is not None:
        if mem_meta.get("allocator") != timing_meta.get("allocator"):
            errs.append(f"memory/timing allocator mismatch: mem={mem_meta.get('allocator')!r} timing={timing_meta.get('allocator')!r}")
        for f in ("adaptive_backward", "hidden_backward"):
            if mem_meta.get(f) != timing_meta.get(f):
                errs.append(f"memory/timing {f} mismatch: mem={mem_meta.get(f)!r} timing={timing_meta.get(f)!r}")
    if mem_gc is not None and timing_gc is not None:
        for f in ("mode", "k", "work"):
            if mem_gc.get(f) != timing_gc.get(f):
                errs.append(f"memory/timing config mismatch on {f}: mem={mem_gc.get(f)!r} timing={timing_gc.get(f)!r}")
    return errs


def cmd_build_program(args: argparse.Namespace) -> int:
    try:
        if args.campaign:
            check_same_campaign(args.campaign)
        if args.keep and os.path.isfile(args.out):
            check_reused(args.bork, args.out, args.runtime_lib, args.layout)
        else:
            build_program(args.bork, args.src, args.out, args.runtime_lib, args.layout)
        print(built(args.out).get("runtime_path") or args.runtime_lib)
    except RuntimeError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1
    return 0


def cmd_run_cell(args: argparse.Namespace) -> int:
    global TIMEOUT_S, STAGE
    TIMEOUT_S = getattr(args, "timeout_s", None)
    STAGE = "unknown"
    try:
        prov = provenance(args)
        if args.layout and (errs := layout_errors(prov["layout"], args.layout)):
            raise RuntimeError("; ".join(errs))
        if prov["layout"] and prov["layout"]["runtime_sha256"] != args.lib_sha256:
            raise RuntimeError("the program is linked with another runtime than --lib-sha256")
    except RuntimeError as exc:
        print(json.dumps({"workload": args.workload, "alloc": args.alloc, "policy": args.policy, "status": f"FAIL(layout:{exc})"}))
        return 1
    resume = getattr(args, "resume", None)
    if resume and (done := find_completed(resume, prov["cell_id"], args.runs)):
        print(json.dumps({**done, "resumed": True}))
        return 0
    if args.budget_exhausted:
        # With its identity, so a report can tell which earlier result this attempt was a retry of.
        print(json.dumps({**prov, "status": "NOT_RUN(campaign_budget)"}))
        return 1
    try:
        return run_cell(args, prov)
    except CellTimeout as exc:
        print(json.dumps({
            **prov,
            "status": f"TIMEOUT({STAGE}:{TIMEOUT_S:g})",
            "failure_stage": STAGE,
            "stdout": exc.stdout[-4000:],
            "stderr": exc.stderr[-4000:],
        }))
        return 1


def run_cell(args: argparse.Namespace, prov: dict) -> int:
    global STAGE

    def fail(status: str, stderr: str = "") -> int:
        print(json.dumps({**prov, "status": status, "failure_stage": STAGE, "stderr": stderr}))
        return 1

    # 1. Throughput runs (no timing, no snapshots)
    env_norm = build_env(args.alloc, args.policy, args.k, args.work, stats=False, timing=False, snapshots=None)
    times = []
    first_stdout = None
    STAGE = "throughput"
    for _ in range(args.runs):
        rc, out, err, dt, _ = run_once(args.binary, env_norm, use_time=False)
        if rc != args.expect_exit:
            return fail(f"FAIL(exit:{rc})", err)
        if first_stdout is None:
            first_stdout = out
        elif out != first_stdout:
            return fail("FAIL(stdout_variance)")
        times.append(dt)
    med_ns, mad_ns = median_mad(times)
    ops_per_s = (args.ops * 1e9 / med_ns) if med_ns > 0 else 0.0

    # 2. Memory run (stats + snapshots + peak RSS, NO timing)
    need_snaps = (
        args.steady
        or args.rlat
        or args.check in ("noalloc", "small_dead_cycle")
        or args.check.startswith("live_at_1002==")
        or args.check.startswith("retention>=")
    )
    snaps = "1000,1001,1002" if need_snaps else None
    env_mem = build_env(args.alloc, args.policy, args.k, args.work, stats=True, timing=False, snapshots=snaps)
    STAGE = "memory"
    rc, mem_out, mem_err, _, rss_peak_kb = run_once(args.binary, env_mem, use_time=True)
    if rc != args.expect_exit:
        return fail(f"FAIL(mem_exit:{rc})", mem_err)
    metas = parse_prefixed_kv(mem_err, "bork arena meta:")
    stats_lines = parse_prefixed_kv(mem_err, "bork arena stats:")
    gc_lines = parse_prefixed_kv(mem_err, "bork gc stats:")
    snap_lines = parse_prefixed_kv(mem_err, "bork arena snapshot:")
    if not metas or not stats_lines:
        return fail("FAIL(missing_arena_stats)", mem_err)
    meta = metas[-1]
    astats = stats_lines[-1]
    gc_st = gc_lines[-1] if gc_lines else None
    errs = validate_arena_stats(astats)
    errs.extend(validate_runtime(
        meta,
        gc_st,
        args.alloc,
        args.policy,
        args.expect_k,
        args.expect_work,
        expect_timing="0" if args.policy != "off" else None,
        label="memory",
    ))
    if mem_out != first_stdout:
        errs.append("memory stdout mismatch")
    if args.mode == "accept" and rss_peak_kb is None:
        errs.append("INCOMPLETE(rss_peak)")

    gc_work = lines_at(mem_err, "bork gc work:", "exit")
    if args.policy != "off":
        errs.extend(validate_work(gc_work, safe_int((gc_st or {}).get("collections"))))
    gc_epoch = parse_prefixed_kv(mem_err, "bork gc epoch:")
    # Validate timing absent in memory run
    if "bork gc timing:" in mem_err:
        errs.append("memory run emitted timing line")

    # Validate snapshots if emitted or required
    req_markers: tuple[str, ...] = ()
    if args.steady or args.check == "noalloc" or args.check.startswith("retention>="):
        req_markers = ("1001", "1002")
    elif args.check == "small_dead_cycle" or args.check.startswith("live_at_1002=="):
        req_markers = ("1002",)
    if snap_lines or req_markers:
        errs.extend(validate_snapshots(snap_lines, req_markers))
    memory_markers = [*dict.fromkeys([*(str(s.get("marker")) for s in snap_lines), *req_markers]), "exit"]
    errs.extend(validate_epoch(gc_epoch, parse_prefixed_kv(mem_err, "bork gc work:"), gc_st, args.policy, False, markers=memory_markers))
    gc_memo = memo_records(mem_err)
    errs.extend(validate_memo(gc_memo, gc_st, args.policy, False, markers=memory_markers))

    # Optional steady RSS run
    steady_info = {"rss_steady_kb": "na", "steady_n": 0, "steady_duration_ns": 0}
    if args.steady:
        env_st = build_env(args.alloc, args.policy, args.k, args.work, stats=True, timing=False, snapshots="1000,1001,1002")
        STAGE = "steady"
        sres = run_steady_rss(args.binary, env_st)
        steady_info = {
            "rss_steady_kb": sres["rss_steady_kb"],
            "steady_n": sres["steady_n"],
            "steady_duration_ns": sres["steady_duration_ns"],
        }
        if sres["rc"] != args.expect_exit:
            errs.append(f"steady exit {sres['rc']}")
        if sres["stdout"] != first_stdout:
            errs.append("steady stdout mismatch")
        if isinstance(sres["rss_steady_kb"], str) and sres["rss_steady_kb"].startswith("INCOMPLETE"):
            if args.mode == "accept":
                errs.append(sres["rss_steady_kb"])

    # 3. Timing run (GC modes only)
    timing_st = None
    timing_meta = None
    timing_gc = None
    timing_work: list[dict[str, str]] = []
    timing_run_work: list[dict[str, str]] = []
    timing_rss_kb = None
    timing_epoch: list[dict[str, str]] = []
    timing_memo: list[dict[str, str]] = []
    if args.policy != "off":
        env_t = build_env(args.alloc, args.policy, args.k, args.work, stats=True, timing=True, snapshots=None)
        STAGE = "timing"
        rc_t, t_out, t_err, _, timing_rss_kb = run_once(args.binary, env_t, use_time=True)
        if rc_t != args.expect_exit:
            errs.append(f"timing exit {rc_t}")
        if t_out != first_stdout:
            errs.append("timing stdout mismatch")
        if "bork arena snapshot:" in t_err:
            errs.append("timing run emitted snapshot line")
        t_metas = parse_prefixed_kv(t_err, "bork arena meta:")
        t_stats_lines = parse_prefixed_kv(t_err, "bork arena stats:")
        t_gc_lines = parse_prefixed_kv(t_err, "bork gc stats:")
        t_lines = parse_prefixed_kv(t_err, "bork gc timing:")
        if not t_metas or not t_stats_lines:
            errs.append("timing run missing arena stats/meta")
        else:
            timing_meta = t_metas[-1]
            errs.extend(validate_arena_stats(t_stats_lines[-1], label="timing_arena_stats"))
        if not t_gc_lines:
            errs.append("timing run missing bork gc stats")
        else:
            timing_gc = t_gc_lines[-1]
        if timing_meta is not None:
            errs.extend(validate_runtime(
                timing_meta,
                timing_gc,
                args.alloc,
                args.policy,
                args.expect_k,
                args.expect_work,
                expect_timing="1",
                label="timing",
            ))
            errs.extend(validate_config_match(meta, gc_st, timing_meta, timing_gc))
        if not t_lines:
            errs.append("missing bork gc timing")
        else:
            timing_st = t_lines[-1]
            errs.extend(validate_timing(timing_st, timing_gc))
        timing_work = lines_at(t_err, "bork gc timing-work:", "exit")
        timing_run_work = lines_at(t_err, "bork gc work:", "exit")
        errs.extend(validate_timing_work(timing_work, timing_run_work, safe_int((timing_gc or {}).get("collections"))))
        timing_epoch = parse_prefixed_kv(t_err, "bork gc epoch:")
        errs.extend(validate_epoch(timing_epoch, parse_prefixed_kv(t_err, "bork gc work:"), timing_gc, args.policy, True, "timing_epoch"))
        timing_memo = memo_records(t_err)
        errs.extend(validate_memo(timing_memo, timing_gc, args.policy, True, "timing_memo"))

    # Workload-specific checks (never default missing required metrics to 0 or na)
    if args.check.startswith("reclaim>=") and args.policy != "off":
        want = int(args.check.split(">=", 1)[1])
        if gc_st is None or "arenas_destroyed" not in gc_st:
            errs.append("missing gc_stats.arenas_destroyed for reclaim check")
        else:
            try:
                got = parse_strict_u64("gc_stats.arenas_destroyed", gc_st["arenas_destroyed"], 0)
                if got < want:
                    errs.append(f"reclaim {got} < {want}")
            except ValueError as exc:
                errs.append(str(exc))
    elif args.check.startswith("live_at_1002==") and args.policy != "off":
        want = int(args.check.split("==", 1)[1])
        m2 = next((s for s in snap_lines if s.get("marker") == "1002"), None)
        if m2 is None:
            errs.append("INCOMPLETE(live_at_1002_snapshot)")
        elif "live_dynamic_arenas" not in m2:
            errs.append("missing snapshot[1002].live_dynamic_arenas")
        else:
            got = int(m2["live_dynamic_arenas"])
            if got != want:
                errs.append(f"live_at_1002 {got} != {want}")
    elif args.check == "small_dead_cycle" and args.policy != "off":
        m2 = next((s for s in snap_lines if s.get("marker") == "1002"), None)
        if m2 is None:
            errs.append("INCOMPLETE(live_at_1002_snapshot)")
        elif "live_dynamic_arenas" not in m2:
            errs.append("missing snapshot[1002].live_dynamic_arenas")
        elif int(m2["live_dynamic_arenas"]) != 100001:
            errs.append(f"live_at_1002 {m2['live_dynamic_arenas']} != 100001")
        if timing_st is None:
            errs.append("INCOMPLETE(small_dead_cycle_timing)")
        elif timing_st.get("first_destroyed") != "2":
            errs.append(f"first_destroyed {timing_st.get('first_destroyed')} != 2")
    elif args.check == "destroyed==0" and args.policy != "off":
        if gc_st is None or "arenas_destroyed" not in gc_st:
            errs.append("missing gc_stats.arenas_destroyed")
        else:
            got = int(gc_st["arenas_destroyed"])
            if got != 0:
                errs.append(f"destroyed {got} != 0")
    elif args.check == "destroyed==2" and args.policy != "off":
        if gc_st is None or "arenas_destroyed" not in gc_st:
            errs.append("missing gc_stats.arenas_destroyed")
        else:
            got = int(gc_st["arenas_destroyed"])
            if got != 2:
                errs.append(f"destroyed {got} != 2")
    elif args.check == "noalloc":
        m1 = next((s for s in snap_lines if s.get("marker") == "1001"), None)
        m2 = next((s for s in snap_lines if s.get("marker") == "1002"), None)
        if m1 and m2 and "allocated_bytes" in m1 and "allocated_bytes" in m2:
            delta = int(m2["allocated_bytes"]) - int(m1["allocated_bytes"])
            if delta != 0:
                errs.append(f"noalloc delta_allocated_bytes={delta}")
        else:
            errs.append("INCOMPLETE(noalloc_snapshots)")
    elif args.check.startswith("retention>="):
        want = int(args.check.split(">=", 1)[1])
        m1 = next((s for s in snap_lines if s.get("marker") == "1001"), None)
        m2 = next((s for s in snap_lines if s.get("marker") == "1002"), None)
        if m1 and m2 and "live_dynamic_bytes" in m1 and "live_dynamic_bytes" in m2:
            for s in (m1, m2):
                if int(s["live_dynamic_bytes"]) < want:
                    errs.append(f"retention marker {s['marker']} live_dynamic_bytes={s['live_dynamic_bytes']} < {want}")
        else:
            errs.append("INCOMPLETE(retention_snapshots)")
    elif args.check == "rlat" and args.policy != "off":
        if timing_st is None:
            errs.append("INCOMPLETE(rlat)")
        else:
            rlat_sp = timing_st.get("rlat_sp", "")
            rlat_ns = timing_st.get("rlat_ns", "")
            before = timing_st.get("coll_before_first_destroy", "")
            k_eff = None
            if gc_st and "k" in gc_st:
                try:
                    k_eff = parse_strict_u64("gc_stats.k", gc_st["k"], 1)
                except ValueError:
                    k_eff = None
            if (
                timing_st.get("prev_left_pending") != "0"
                or timing_st.get("first_gen_events") != "1"
                or timing_st.get("first_destroyed") != "2"
                or not STRICT_U64_RE.fullmatch(before)
                or int(before) < 1
                or not STRICT_U64_RE.fullmatch(rlat_sp)
                or not STRICT_U64_RE.fullmatch(rlat_ns)
                or k_eff is None
            ):
                errs.append(
                    f"INCOMPLETE(rlat:prev={timing_st.get('prev_left_pending')},ev={timing_st.get('first_gen_events')},d={timing_st.get('first_destroyed')},before={before or 'none'},sp={rlat_sp or 'none'},ns={rlat_ns or 'none'})"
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
        **prov,
        "steady": bool(args.steady),
        "raw_ns": times,
        "gc_work": gc_work,
        "timing_work": timing_work,
        "timing_run_work": timing_run_work,
        "gc_epoch": gc_epoch,
        "timing_epoch": timing_epoch,
        "gc_memo": gc_memo,
        "timing_memo": timing_memo,
        # Latency information only: it never changes a status or a verdict.
        "pause_max_ge_50ms": pause_flag(timing_st),
        "timing_rss_kb": timing_rss_kb,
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
        "timing_meta": timing_meta,
        "timing_gc_stats": timing_gc,
        "timing": timing_st,
        "snapshots": snap_lines,
        "status": "ok" if not errs else ";".join(errs),
    }
    print(json.dumps(result))
    return 0 if not errs else 1


PAIRED_DIFF_PAIRS = 21


def run_paired_diff(
    name: str,
    op_bin: str,
    ctl_bin: str,
    alloc: str,
    policy: str,
    denom: float,
    expect_stdout: str,
    k: str | None = None,
    work: str | None = None,
    scale_l: int | None = None,
) -> tuple[int, dict]:
    want_out = expect_stdout.replace("\\n", "\n").strip()
    env = build_env(alloc, policy, k, work, stats=False, timing=False, snapshots=None)
    raw_op_ns: list[int] = []
    raw_ctl_ns: list[int] = []
    raw_diffs_ns: list[float] = []
    for i in range(PAIRED_DIFF_PAIRS):
        if i % 2 == 0:
            rc_op, out_op, err_op, t_op, _ = run_once(op_bin, env)
            rc_ctl, out_ctl, err_ctl, t_ctl, _ = run_once(ctl_bin, env)
        else:
            rc_ctl, out_ctl, err_ctl, t_ctl, _ = run_once(ctl_bin, env)
            rc_op, out_op, err_op, t_op, _ = run_once(op_bin, env)
        if rc_op != 0 or rc_ctl != 0:
            fail_status = f"FAIL(exit:op={rc_op},ctl={rc_ctl})"
            return 1, {
                "pair": name,
                "alloc": alloc,
                "policy": policy,
                "scale_l": scale_l,
                "denom": denom,
                "pairs": PAIRED_DIFF_PAIRS,
                "raw_op_ns": raw_op_ns,
                "raw_ctl_ns": raw_ctl_ns,
                "raw_diffs_ns": raw_diffs_ns,
                "execution_status": fail_status,
                "resolution": "none",
                "status": fail_status,
                "stderr": err_op if rc_op != 0 else err_ctl,
            }
        if out_op.strip() != want_out or out_ctl.strip() != want_out:
            fail_status = f"FAIL(stdout:op={out_op.strip()!r},ctl={out_ctl.strip()!r},want={want_out!r})"
            return 1, {
                "pair": name,
                "alloc": alloc,
                "policy": policy,
                "scale_l": scale_l,
                "denom": denom,
                "pairs": PAIRED_DIFF_PAIRS,
                "raw_op_ns": raw_op_ns,
                "raw_ctl_ns": raw_ctl_ns,
                "raw_diffs_ns": raw_diffs_ns,
                "execution_status": fail_status,
                "resolution": "none",
                "status": fail_status,
            }
        raw_op_ns.append(t_op)
        raw_ctl_ns.append(t_ctl)
        raw_diffs_ns.append((t_op - t_ctl) / denom)

    sdiffs = sorted(raw_diffs_ns)
    med, mad = median_mad(sdiffs)
    # Conservative order-statistic interval (6th..16th of 21 alternating pairs, §15.3).
    lo, hi = sdiffs[5], sdiffs[15]
    # Interval containing or touching zero is unresolved; never clamp negative results to zero.
    resolved = (lo > 0.0) or (hi < 0.0)
    resolution = "resolved" if resolved else "unresolved"
    status = "ok" if resolved else "INCOMPLETE(unresolved)"
    res = {
        "pair": name,
        "alloc": alloc,
        "policy": policy,
        "scale_l": scale_l,
        "denom": denom,
        "pairs": PAIRED_DIFF_PAIRS,
        "median_ns_diff": med,
        "mad_ns_diff": mad,
        "spread_ns_diff": sdiffs[-1] - sdiffs[0],
        "ci_lo_ns": lo,
        "ci_hi_ns": hi,
        "ci_width_ns": hi - lo,
        "min_ns": sdiffs[0],
        "max_ns": sdiffs[-1],
        "raw_op_ns": raw_op_ns,
        "raw_ctl_ns": raw_ctl_ns,
        "raw_diffs_ns": raw_diffs_ns,
        "execution_status": "ok",
        "resolution": resolution,
        "status": status,
    }
    return (0 if resolved else 1), res


def paired_timeout_row(args: argparse.Namespace, exc: CellTimeout) -> int:
    status = f"TIMEOUT(paired_diff:{TIMEOUT_S:g})"
    print(json.dumps({
        "pair": args.name, "alloc": args.alloc, "policy": args.policy,
        "execution_status": status, "status": status, "stderr": exc.stderr[-4000:],
    }))
    return 1


def cmd_paired_diff(args: argparse.Namespace) -> int:
    if not (math.isfinite(args.denom) and args.denom > 0):
        print(f"ERROR: invalid --denom {args.denom!r} (must be finite and > 0)", file=sys.stderr)
        return 2
    rc, res = run_paired_diff(
        args.name,
        args.op_bin,
        args.ctl_bin,
        args.alloc,
        args.policy,
        args.denom,
        args.expect_stdout,
        k=args.k,
        work=args.work,
    )
    print(json.dumps(res))
    return rc


def build_pair_binaries(
    bork: str,
    runtime_lib: str | None,
    op_src: str,
    ctl_src: str,
    scale_l: int,
    workdir: str,
    layout: str | None = None,
) -> tuple[str, str]:
    bins = []
    for tag, src_path in (("op", op_src), ("ctl", ctl_src)):
        with open(src_path, "r", encoding="utf-8") as fh:
            content = fh.read().replace("@L@", str(scale_l))
        out_src = os.path.join(workdir, f"{tag}_{scale_l}.bork")
        out_bin = os.path.join(workdir, f"{tag}_{scale_l}")
        with open(out_src, "w", encoding="utf-8") as fh:
            fh.write(content)
        try:
            build_program(bork, out_src, out_bin, runtime_lib, layout)
        except RuntimeError as exc:
            raise RuntimeError(f"{src_path} at L={scale_l}: {exc}") from exc
        bins.append(out_bin)
    return bins[0], bins[1]


def cmd_paired_diff_retry(args: argparse.Namespace) -> int:
    if args.initial_l < 1 or args.scale_factor < 2 or args.max_l < args.initial_l or args.max_attempts < 1:
        print("ERROR: invalid scaling parameters (need initial_l>=1, scale_factor>=2, max_l>=initial_l, max_attempts>=1)", file=sys.stderr)
        return 2
    if not (math.isfinite(args.denom_mult) and args.denom_mult > 0):
        print(f"ERROR: invalid --denom-mult {args.denom_mult!r}", file=sys.stderr)
        return 2

    attempts: list[dict] = []
    scale_l = args.initial_l
    last_res: dict | None = None
    with tempfile.TemporaryDirectory() as td:
        for attempt in range(1, args.max_attempts + 1):
            try:
                op_bin, ctl_bin = build_pair_binaries(args.bork, args.runtime_lib, args.op_src, args.ctl_src, scale_l, td, args.layout)
            except RuntimeError as exc:
                res = {
                    "pair": args.name,
                    "alloc": args.alloc,
                    "policy": args.policy,
                    "scale_l": scale_l,
                    "execution_status": f"FAIL(build:{exc})",
                    "resolution": "none",
                    "status": f"FAIL(build:{exc})",
                    "attempts": attempts,
                }
                print(json.dumps(res))
                return 1
            expect_out = args.expect_stdout_expr.replace("@L@", str(scale_l))
            denom = args.denom_mult * scale_l
            rc, res = run_paired_diff(
                args.name,
                op_bin,
                ctl_bin,
                args.alloc,
                args.policy,
                denom,
                expect_out,
                k=args.k,
                work=args.work,
                scale_l=scale_l,
            )
            res["schema_version"] = SCHEMA_VERSION
            res["layout"], res["ctl_layout"] = built(op_bin).get("layout"), built(ctl_bin).get("layout")
            attempts.append({
                "attempt": attempt,
                "scale_l": scale_l,
                "execution_status": res["execution_status"],
                "resolution": res["resolution"],
                "median_ns_diff": res.get("median_ns_diff"),
                "ci_lo_ns": res.get("ci_lo_ns"),
                "ci_hi_ns": res.get("ci_hi_ns"),
            })
            last_res = res
            if res["execution_status"] != "ok":
                res["attempts"] = attempts
                print(json.dumps(res))
                return 1
            if res["resolution"] == "resolved":
                res["attempts"] = attempts
                print(json.dumps(res))
                return 0
            next_l = scale_l * args.scale_factor
            if attempt == args.max_attempts or next_l > args.max_l:
                break
            scale_l = next_l

    assert last_res is not None
    last_res["attempts"] = attempts
    last_res["status"] = "INCOMPLETE(unresolved)"
    print(json.dumps(last_res))
    return 1


def _has_incomplete_marker(value: object) -> bool:
    if isinstance(value, str):
        return "INCOMPLETE" in value
    if isinstance(value, dict):
        return any(_has_incomplete_marker(v) for v in value.values())
    if isinstance(value, list):
        return any(_has_incomplete_marker(v) for v in value)
    return False


def cmd_validate_expect(args: argparse.Namespace) -> int:
    try:
        parse_strict_u64("--expect-k", args.expect_k, 1)
        parse_strict_u64("--expect-work", args.expect_work, 0)
    except ValueError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2
    return 0


def cmd_validate_manifest_dir(args: argparse.Namespace) -> int:
    try:
        manifest = load_manifest(args.manifest)
    except ValueError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1
    if len(manifest) != EXPECTED_WORKLOAD_COUNT:
        print(f"ERROR: manifest has {len(manifest)} workloads, expected {EXPECTED_WORKLOAD_COUNT}", file=sys.stderr)
        return 1
    actual = sorted(
        fn[:-len(".bork.in")]
        for fn in os.listdir(args.dir)
        if fn.endswith(".bork.in") and os.path.isfile(os.path.join(args.dir, fn))
    )
    mset = set(manifest)
    aset = set(actual)
    errs = []
    if mset - aset:
        errs.append(f"missing workload files: {sorted(mset - aset)}")
    if aset - mset:
        errs.append(f"unknown workload files not in manifest: {sorted(aset - mset)}")
    for e in errs:
        print(f"ERROR: {e}", file=sys.stderr)
    return 1 if errs else 0


def validate_paired_diff_jsonl(path: str, layout: str | None = None, recorded: bool = False, runtime: str | None = None, layouts: list | None = None) -> list[str]:
    """`recorded`: the rows of the matrix are from LAYOUT_SCHEMA on, so these must be too, and show the layout and the `runtime` of that campaign.

    Their layouts are added to `layouts`, to be compared with those of the matrix."""
    errs = []
    expected = {
        (pair, alloc, policy)
        for pair in EXPECTED_PAIRED_DIFFS
        for alloc in EXPECTED_ALLOCS
        for policy in EXPECTED_POLICIES
    }
    seen: set[tuple[str, str, str]] = set()
    with open(path, "r", encoding="utf-8") as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError as exc:
                errs.append(f"paired-diff line {lineno}: invalid JSON ({exc})")
                continue
            if not isinstance(obj, dict):
                errs.append(f"paired-diff line {lineno}: expected JSON object")
                continue
            pair = obj.get("pair")
            alloc = obj.get("alloc")
            policy = obj.get("policy")
            key = (pair, alloc, policy)
            if not all(isinstance(x, str) and x for x in key):
                errs.append(f"paired-diff line {lineno}: missing pair/alloc/policy")
                continue
            if key not in expected:
                errs.append(f"paired-diff line {lineno}: unknown pair cell {key}")
                continue
            if key in seen:
                errs.append(f"paired-diff line {lineno}: duplicate pair cell {key}")
                continue
            seen.add(key)
            if obj.get("execution_status") != "ok":
                errs.append(f"paired-diff {pair}/{alloc}/{policy}: execution_status={obj.get('execution_status')!r}")
            if obj.get("resolution") != "resolved":
                errs.append(f"paired-diff {pair}/{alloc}/{policy}: INCOMPLETE(unresolved) resolution={obj.get('resolution')!r}")
            if obj.get("status") != "ok":
                errs.append(f"paired-diff {pair}/{alloc}/{policy}: status={obj.get('status')!r}")
            if not recorded and (obj.get("schema_version") is not None or "layout" in obj or "ctl_layout" in obj):
                errs.append(f"paired-diff {pair}/{alloc}/{policy}: a new row beside a matrix of historical ones")
            if recorded:
                if obj.get("schema_version") != SCHEMA_VERSION:
                    errs.append(f"paired-diff {pair}/{alloc}/{policy}: schema_version={obj.get('schema_version')!r}, the matrix is new")
                for side in ("layout", "ctl_layout"):
                    errs.extend(f"paired-diff {pair}/{alloc}/{policy}: {side}: {e}" for e in layout_errors(obj.get(side), layout))
                    layouts.append((f"paired-diff {pair}/{alloc}/{policy}: {side}", obj.get(side)))
                    if isinstance(obj.get(side), dict) and obj[side].get("runtime_sha256") != runtime:
                        errs.append(f"paired-diff {pair}/{alloc}/{policy}: {side}: linked with another runtime than lib_sha256")
            if obj.get("pairs") != PAIRED_DIFF_PAIRS:
                errs.append(f"paired-diff {pair}/{alloc}/{policy}: pairs={obj.get('pairs')!r} != {PAIRED_DIFF_PAIRS}")
            raw_diffs = obj.get("raw_diffs_ns")
            if not isinstance(raw_diffs, list) or len(raw_diffs) != PAIRED_DIFF_PAIRS:
                errs.append(f"paired-diff {pair}/{alloc}/{policy}: missing raw_diffs_ns of length {PAIRED_DIFF_PAIRS}")
    missing = sorted(expected - seen)
    if missing:
        errs.append(f"paired-diff missing cells ({len(missing)}): {missing}")
    return errs


def cmd_validate_accept(args: argparse.Namespace) -> int:
    errs: list[str] = []
    try:
        expect_k = str(parse_strict_u64("--expect-k", args.expect_k, 1))
        expect_work = str(parse_strict_u64("--expect-work", args.expect_work, 0))
    except ValueError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    try:
        manifest = load_manifest(args.manifest)
    except (OSError, ValueError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1
    if len(manifest) != EXPECTED_WORKLOAD_COUNT:
        errs.append(f"manifest has {len(manifest)} workloads, expected {EXPECTED_WORKLOAD_COUNT}")

    # Artifact hash checks.
    for hname, hval in (
        ("bork_sha256", args.bork_sha256),
        ("lib_sha256", args.lib_sha256),
        ("bork_sha256_post", args.bork_sha256_post),
        ("lib_sha256_post", args.lib_sha256_post),
    ):
        if hval is not None and not HEX64_RE.fullmatch(hval):
            errs.append(f"invalid {hname}: {hval!r}")
    if args.bork_sha256_post is not None and args.bork_sha256 != args.bork_sha256_post:
        errs.append(f"bork_sha256 mismatch: pre={args.bork_sha256!r} post={args.bork_sha256_post!r}")
    if args.lib_sha256_post is not None and args.lib_sha256 != args.lib_sha256_post:
        errs.append(f"lib_sha256 mismatch: pre={args.lib_sha256!r} post={args.lib_sha256_post!r}")

    expected_keys = {
        (wl, alloc, policy)
        for wl in manifest
        for alloc in EXPECTED_ALLOCS
        for policy in EXPECTED_POLICIES
    }
    seen_keys: set[tuple[str, str, str]] = set()
    seen_workloads: set[str] = set()
    raw_cell_count = 0
    # Rows from before LAYOUT_SCHEMA are judged as the history they are, all of them or none. A layout, `none` and `default` too, needs a record.
    historical, layouts = 0, []

    with open(args.jsonl, "r", encoding="utf-8") as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.strip()
            if not line:
                continue
            if line.startswith("#"):
                kvs = dict(KV_RE.findall(line))
                if "bork_sha256" in kvs and args.bork_sha256 and kvs["bork_sha256"] != args.bork_sha256:
                    errs.append(f"line {lineno}: header bork_sha256 mismatch: got {kvs['bork_sha256']!r}, want {args.bork_sha256!r}")
                if "lib_sha256" in kvs and args.lib_sha256 and kvs["lib_sha256"] != args.lib_sha256:
                    errs.append(f"line {lineno}: header lib_sha256 mismatch: got {kvs['lib_sha256']!r}, want {args.lib_sha256!r}")
                continue
            raw_cell_count += 1
            try:
                obj = json.loads(line)
            except json.JSONDecodeError as exc:
                errs.append(f"line {lineno}: invalid JSON ({exc})")
                continue
            if not isinstance(obj, dict):
                errs.append(f"line {lineno}: expected JSON object")
                continue

            wl = obj.get("workload")
            alloc = obj.get("alloc")
            policy = obj.get("policy")
            if not (isinstance(wl, str) and wl and isinstance(alloc, str) and alloc and isinstance(policy, str) and policy):
                errs.append(f"line {lineno}: missing or invalid workload/alloc/policy")
                continue
            key = (wl, alloc, policy)
            if key not in expected_keys:
                errs.append(f"line {lineno}: unknown cell {wl}/{alloc}/{policy}")
                continue
            if key in seen_keys:
                errs.append(f"line {lineno}: duplicate cell {wl}/{alloc}/{policy}")
                continue
            seen_keys.add(key)
            seen_workloads.add(wl)

            cell = f"{wl}/{alloc}/{policy}"
            if "status" not in obj or not isinstance(obj["status"], str) or obj["status"] != "ok":
                errs.append(f"{cell}: invalid or missing status={obj.get('status')!r}")
            if _has_incomplete_marker(obj):
                errs.append(f"{cell}: contains INCOMPLETE marker")

            schema = obj.get("schema_version")
            if type(schema) is int and 1 <= schema < LAYOUT_SCHEMA:
                historical += 1
                if args.layout:
                    errs.append(f"{cell}: schema {schema}: the layout is unknown, which does not show `{args.layout}`")
            else:
                if type(schema) is not int or not LAYOUT_SCHEMA <= schema <= SCHEMA_VERSION:
                    errs.append(f"{cell}: unknown schema_version {schema!r}")
                layout = obj.get("layout")
                errs.extend(f"{cell}: {e}" for e in layout_errors(layout, args.layout))
                layouts.append((cell, layout))
                if isinstance(layout, dict):
                    if layout.get("runtime_sha256") != args.lib_sha256:
                        errs.append(f"{cell}: the program was linked with another runtime than lib_sha256")
                    if layout.get("artifact_sha256") != obj.get("binary_sha256"):
                        errs.append(f"{cell}: layout is that of another program than binary_sha256")
            missing_prov = [f for f in PROVENANCE_FIELDS if obj.get(f) is None]
            if missing_prov:
                errs.append(f"{cell}: missing provenance {missing_prov}")
            runs, raw_ns = obj.get("runs"), obj.get("raw_ns")
            if not isinstance(runs, int) or runs < 5 or not isinstance(raw_ns, list) or len(raw_ns) != runs:
                errs.append(f"{cell}: incomplete raw_ns (runs={runs!r}, have={len(raw_ns) if isinstance(raw_ns, list) else None})")

            # Row-level hash verification (missing or mismatched hash is rejected).
            if obj.get("bork_sha256") != args.bork_sha256:
                errs.append(f"{cell}: row bork_sha256 mismatch: got {obj.get('bork_sha256')!r}, want {args.bork_sha256!r}")
            if obj.get("lib_sha256") != args.lib_sha256:
                errs.append(f"{cell}: row lib_sha256 mismatch: got {obj.get('lib_sha256')!r}, want {args.lib_sha256!r}")

            # Required top-level numeric metrics (no silent missing->0/na).
            rss_peak = obj.get("rss_peak_kb")
            if not isinstance(rss_peak, int) or isinstance(rss_peak, bool) or rss_peak < 0:
                errs.append(f"{cell}: missing or invalid rss_peak_kb={rss_peak!r}")
            if wl in STEADY_WORKLOADS:
                rss_steady = obj.get("rss_steady_kb")
                if not isinstance(rss_steady, int) or isinstance(rss_steady, bool) or rss_steady < 0:
                    errs.append(f"{cell}: missing or invalid rss_steady_kb={rss_steady!r} for steady workload")
                steady_n = obj.get("steady_n")
                if not isinstance(steady_n, int) or isinstance(steady_n, bool) or steady_n < 20:
                    errs.append(f"{cell}: steady_n={steady_n!r} < 20 for steady workload")

            errs.extend(f"{cell}: {e}" for e in validate_arena_stats(obj.get("arena_stats")))
            errs.extend(f"{cell}: {e}" for e in validate_runtime(
                obj.get("meta"),
                obj.get("gc_stats"),
                alloc,
                policy,
                expect_k,
                expect_work,
                expect_timing="0" if policy != "off" else None,
                label="memory",
            ))
            # Every stored record, of both processes and for every policy: Off and Tracing must have none, and a memory run has
            # one per snapshot marker and one at exit.
            snapped = [str(s.get("marker")) for s in obj.get("snapshots") or [] if isinstance(s, dict)]
            for key, st, timed, markers in (
                ("gc_memo", obj.get("gc_stats"), False, [*dict.fromkeys(snapped), "exit"]),
                ("timing_memo", obj.get("timing_gc_stats"), True, ["exit"]),
            ):
                errs.extend(f"{cell}: {e}" for e in validate_memo(obj.get(key), st, policy, timed, key, markers=markers, propagation=obj.get("schema_version") not in range(1, 7),
                                                                      hint=obj.get("schema_version") not in range(1, 8), boundary=obj.get("schema_version") not in range(1, 9)))
            if policy != "off":
                t_meta = obj.get("timing_meta")
                t_gc = obj.get("timing_gc_stats")
                errs.extend(f"{cell}: {e}" for e in validate_runtime(
                    t_meta,
                    t_gc,
                    alloc,
                    policy,
                    expect_k,
                    expect_work,
                    expect_timing="1",
                    label="timing",
                ))
                if isinstance(obj.get("meta"), dict) and isinstance(t_meta, dict):
                    errs.extend(f"{cell}: {e}" for e in validate_config_match(obj["meta"], obj.get("gc_stats"), t_meta, t_gc))
                errs.extend(f"{cell}: {e}" for e in validate_timing(obj.get("timing"), t_gc))
                gc_colls = safe_int((obj.get("gc_stats") or {}).get("collections"))
                errs.extend(f"{cell}: {e}" for e in validate_work(obj.get("gc_work"), gc_colls))
                # A single-process row stores only the exit work lines, so only the exit epoch record is checked against them.
                for key, work_key, st, timed in (
                    ("gc_epoch", "gc_work", obj.get("gc_stats"), False),
                    ("timing_epoch", "timing_run_work", obj.get("timing_gc_stats"), True),
                ):
                    exit_only = [d for d in obj.get(key) or [] if d.get("at") == "exit"]
                    errs.extend(f"{cell}: {e}" for e in validate_epoch(exit_only, obj.get(work_key) or [], st, policy, timed, key))
                errs.extend(f"{cell}: {e}" for e in validate_timing_work(
                    obj.get("timing_work"), obj.get("timing_run_work"), safe_int((t_gc or {}).get("collections"))
                ))

    missing_workloads = sorted(set(manifest) - seen_workloads)
    if missing_workloads:
        errs.append(f"missing workloads ({len(missing_workloads)}): {missing_workloads}")
    missing_cells = sorted(expected_keys - seen_keys)
    if missing_cells:
        sample = [f"{w}/{a}/{p}" for w, a, p in missing_cells[:10]]
        errs.append(f"missing configurations/cells ({len(missing_cells)}): {sample}")
    if len(seen_keys) != EXPECTED_CELL_COUNT or raw_cell_count != EXPECTED_CELL_COUNT:
        errs.append(f"cell count mismatch: unique={len(seen_keys)} raw={raw_cell_count} expected={EXPECTED_CELL_COUNT}")

    if historical and layouts:
        errs.append(f"{historical} rows from before schema {LAYOUT_SCHEMA} and {len(layouts)} new ones are not one campaign")
    if args.paired_diff_jsonl:
        errs.extend(validate_paired_diff_jsonl(args.paired_diff_jsonl, args.layout, bool(layouts), args.lib_sha256, layouts))
    elif args.require_paired_diff:
        errs.append("missing required --paired-diff-jsonl")

    if layouts and not args.layout:
        errs.append("new rows need --layout: say what they are to show, `default` included")
    errs.extend(campaign_errors(layouts))

    for e in errs:
        print(f"ERROR: {e}", file=sys.stderr)
    return 1 if errs else 0


def cmd_validate_survivors(args: argparse.Namespace) -> int:
    rows: dict[tuple[str, str, str], dict] = {}
    errs = []
    with open(args.jsonl, "r", encoding="utf-8") as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            obj = json.loads(line)
            if "workload" in obj and "alloc" in obj and "policy" in obj:
                key = (obj["workload"], obj["alloc"], obj["policy"])
                if key in rows:
                    errs.append(f"line {lineno}: duplicate row {key[0]}/{key[1]}/{key[2]}")
                rows[key] = obj

    if args.mode == "accept":
        targets = [
            (n, alloc, policy)
            for n in (1, 1000, 10000)
            for alloc in EXPECTED_ALLOCS
            for policy in EXPECTED_POLICIES
        ]
    else:
        targets = []
        for (wl, alloc, policy) in sorted(rows):
            m = re.fullmatch(r"survivors_(\d+)", wl)
            if m:
                targets.append((int(m.group(1)), alloc, policy))

    for n, alloc, policy in targets:
        wl = f"survivors_{n}"
        s_row = rows.get((wl, alloc, policy))
        c_row = rows.get((f"survivors_ctl_{n}", alloc, policy))
        if s_row is None or c_row is None:
            if args.mode == "accept":
                missing = []
                if s_row is None:
                    missing.append(wl)
                if c_row is None:
                    missing.append(f"survivors_ctl_{n}")
                errs.append(f"{wl}/{alloc}/{policy}: missing {','.join(missing)}")
            continue
        if s_row.get("status") != "ok" or c_row.get("status") != "ok":
            errs.append(f"{wl}/{alloc}/{policy}: row status not ok (s={s_row.get('status')}, c={c_row.get('status')})")
            continue
        s1_list = [s for s in s_row.get("snapshots", []) if s.get("marker") == "1001"]
        c1_list = [s for s in c_row.get("snapshots", []) if s.get("marker") == "1001"]
        if len(s1_list) != 1 or len(c1_list) != 1:
            errs.append(f"{wl}/{alloc}/{policy}: INCOMPLETE(survivors_snapshot_1001)")
            continue
        s1, c1 = s1_list[0], c1_list[0]
        req = ("live_dynamic_arenas", "dynamic_small", "dynamic_paged", "class_live_bytes")
        miss = [f"s.{f}" for f in req if f not in s1] + [f"c.{f}" for f in req if f not in c1]
        if miss:
            errs.append(f"{wl}/{alloc}/{policy}: missing snapshot fields {','.join(miss)}")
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


AB_PAIRS = 21
AB_LIMIT = 1.03


def build_template(bork: str, runtime_lib: str | None, template: str, subs: dict[str, object], workdir: str, tag: str, keep: bool = False, layout: str | None = None) -> tuple[str, str]:
    with open(template, "r", encoding="utf-8") as fh:
        content = fh.read()
    for key, val in subs.items():
        if val is not None:
            content = content.replace(f"@{key}@", str(val))
    if keep:
        # The compiler is not byte-reproducible: a resumed campaign must measure the executable it built before.
        key = hashlib.sha256(f"{content}\0{file_sha256(bork)}\0{file_sha256(runtime_lib)}\0{layout_names(layout)}".encode()).hexdigest()[:16]
        os.makedirs(workdir, exist_ok=True)
        tag = f"{tag}-{key}"
    src, binary = os.path.join(workdir, f"{tag}.bork"), os.path.join(workdir, tag)
    with open(src, "w", encoding="utf-8") as fh:
        fh.write(content)
    if keep and os.path.isfile(binary):
        check_reused(bork, binary, runtime_lib, layout)
        return src, binary
    build_program(bork, src, binary, runtime_lib, layout)
    return src, binary


def ab_verdict(ratios: list[float]) -> dict:
    """Distribution-free interval for the median of 21 ratios: order statistics 6 and 16 (1-based), ~97.34% coverage."""
    s = sorted(ratios)
    lo, hi = s[5], s[15]
    verdict = "PASS" if hi <= AB_LIMIT else "REGRESSION" if lo > AB_LIMIT else "UNRESOLVED"
    return {"median_ratio": statistics.median(s), "ratio_ci_lo": lo, "ratio_ci_hi": hi, "verdict": verdict}


def capture(binary: str, runtime_lib: str, alloc: str, policy: str, k: str | None, work: str | None, want_stdout: str, matched: bool = True) -> dict:
    """Separate stats and timing runs; never part of the timed pairs and never part of the A/B verdict.

    Each run gets a `*_status`: ok, FAIL, TIMEOUT or INCOMPLETE. A line the runtime library cannot print at all is
    `not_instrumented`; one it can print but did not is INCOMPLETE.
    """
    with open(runtime_lib, "rb") as fh:
        library = fh.read()
    out: dict[str, object] = {}
    for tag, timing, prefixes in (
        ("memory", False, ("bork arena meta:", "bork gc stats:", "bork gc work:", "bork gc epoch:", "bork gc memo:")),
        ("timing", True, ("bork gc timing:", "bork gc timing-work:", "bork gc epoch:", "bork gc memo:")),
    ):
        if timing and policy == "off":
            continue
        try:
            rc, stdout, err, _, rss = run_once(binary, build_env(alloc, policy, k, work, True, timing, None), use_time=True)
        except CellTimeout:
            out[f"{tag}_status"] = f"TIMEOUT({TIMEOUT_S:g})"
            continue
        out[f"{tag}_exit"] = rc
        out[f"{tag}_rss_peak_kb"] = rss
        if rc != 0 or stdout != want_stdout:
            out[f"{tag}_status"] = f"FAIL(exit={rc},stdout_match={stdout == want_stdout})"
            continue
        gc = (parse_prefixed_kv(err, "bork gc stats:") or [None])[-1]
        collections = safe_int((gc or {}).get("collections"))
        errs = []
        if policy == "off" and parse_prefixed_kv(err, "bork gc epoch:"):
            errs.append("gc_epoch: epoch line in Off mode")
        if policy not in MEMO_POLICIES:
            errs.extend(validate_memo(parse_prefixed_kv(err, "bork gc memo:"), gc, policy, timing))
        for prefix in prefixes:
            if policy == "off" and prefix.startswith("bork gc") or prefix == "bork gc memo:" and policy not in MEMO_POLICIES:
                continue
            key = prefix.rstrip(":").replace("bork ", "").replace(" ", "_").replace("-", "_")
            if timing and key in ("gc_epoch", "gc_memo"):
                key = key.replace("gc_", "timing_")
            if prefix.encode() not in library:
                out[key] = "not_instrumented"
                continue
            lines = memo_records(err) if prefix == "bork gc memo:" else parse_prefixed_kv(err, prefix)
            out[key] = lines
            if not lines:
                errs.append(f"{key}_missing")
            elif prefix == "bork gc work:":
                errs.extend(validate_work(lines_at(err, prefix, "exit"), collections))
            elif prefix == "bork gc epoch:":
                errs.extend(validate_epoch(lines, parse_prefixed_kv(err, "bork gc work:"), gc, policy, timing, key))
            elif prefix == "bork gc memo:":
                errs.extend(validate_memo(lines, gc, policy, timing, key, matched=matched, pruning=b"bork gc prune:" in library, propagation=b"propagated_seeds=" in library, hint=b"hint_attempts=" in library, boundary=b"boundary_tests=" in library))
            elif prefix == "bork gc timing:":
                errs.extend(validate_timing(lines[-1], gc))
            elif prefix == "bork gc timing-work:":
                errs.extend(validate_timing_work(lines_at(err, prefix, "exit"), lines_at(err, "bork gc work:", "exit"), collections))
        status = ";".join(errs)
        if status and not status.startswith("INCOMPLETE"):
            status = f"INCOMPLETE({status})"
        out[f"{tag}_status"] = status or "ok"
    return out


def pre_gate(captured: dict, policy: str) -> bool:
    """Proof from a good memory capture that no counted backward lease existed. No data is no proof."""
    if captured.get("memory_status") != "ok":
        return False
    lines = captured.get("arena_meta" if policy == "off" else "gc_stats")
    if not isinstance(lines, list) or not lines:  # absent, or `not_instrumented`
        return False
    if policy == "off":
        return lines[-1].get("adaptive_backward") == "0" and lines[-1].get("hidden_backward") == "0"
    return lines[-1].get("backward_seen") == "0"


def cmd_ab(args: argparse.Namespace) -> int:
    global TIMEOUT_S, STAGE
    TIMEOUT_S = args.timeout_s
    with tempfile.TemporaryDirectory() as td:
        subs = {"REP": args.rep, "L": args.l, "N": args.n}
        baseline_bork = args.baseline_bork or args.bork
        args.src, base = build_template(baseline_bork, args.baseline_lib, args.template, subs, td, "base", layout=args.baseline_layout)
        args.binary = build_template(args.bork, args.candidate_lib, args.template, subs, td, "cand", layout=args.layout)[1]
        # Without a library of its own a side runs the one its compiler linked.
        args.baseline_lib = args.baseline_lib or built(base)["runtime_path"]
        args.candidate_lib = args.candidate_lib or built(args.binary)["runtime_path"]
        args.mode, args.runs, args.workload = "ab", AB_PAIRS, os.path.basename(args.template)
        args.bork_sha256, args.lib_sha256 = file_sha256(args.bork), file_sha256(args.candidate_lib)
        prov = provenance(
            args,
            baseline_compiler_sha256=file_sha256(baseline_bork),
            baseline_runtime_sha256=file_sha256(args.baseline_lib),
            baseline_binary_sha256=file_sha256(base),
            baseline_layout=built(base).get("layout"),
            require_pre_gate=args.require_pre_gate,
        )
        row = {**prov, "series": []}
        env = build_env(args.alloc, args.policy, args.k, args.work, False, False, None)
        try:
            for _ in range(args.max_series):
                series: dict = {"baseline_ns": [], "candidate_ns": [], "order": []}
                row["series"].append(series)
                stdout = None
                for i in range(AB_PAIRS):
                    pair = [("baseline", base), ("candidate", args.binary)]
                    if i % 2:
                        pair.reverse()
                    for side, binary in pair:
                        STAGE = side
                        rc, out, err, dt, _ = run_once(binary, env)
                        stdout = out if stdout is None else stdout
                        if rc != 0 or out != stdout:
                            print(json.dumps({**row, "status": f"FAIL({side}:exit={rc},stdout_match={out == stdout})", "stderr": err[-4000:]}))
                            return 1
                        series[f"{side}_ns"].append(dt)
                    series["order"].append(pair[0][0])
                series.update(ab_verdict([c / b for b, c in zip(series["baseline_ns"], series["candidate_ns"])]))
                if series["verdict"] != "UNRESOLVED":
                    break
            STAGE = "capture"
            for side, binary, lib in (("baseline", base, args.baseline_lib), ("candidate", args.binary, args.candidate_lib)):
                # The baseline may be an older compiler on a newer runtime.
                matched = side == "candidate" or baseline_bork == args.bork
                row[f"{side}_capture"] = capture(binary, lib, args.alloc, args.policy, args.k, args.work, stdout, matched)
        except CellTimeout:
            print(json.dumps({**row, "status": f"TIMEOUT({STAGE}:{TIMEOUT_S:g})"}))
            return 1
        # The latest series decides; all of them stay in the row.
        verdict = row["series"][-1]["verdict"]
        if args.require_pre_gate and not all(pre_gate(row[f"{side}_capture"], args.policy) for side in ("baseline", "candidate")):
            print(json.dumps({**row, "verdict": verdict, "status": "DISQUALIFIED(pre_gate)"}))
            return 1
        print(json.dumps({**row, "verdict": verdict, "status": "ok" if verdict == "PASS" else verdict}))
        return 0 if verdict == "PASS" else 1


def split_phases(at: dict[str, dict[str, int]]) -> dict:
    """build = at 1001, stable_loop = 1002 - 1001, teardown = exit - 1002, from cumulative values."""
    return {
        "build": at["1001"],
        "stable_loop": {f: at["1002"][f] - v for f, v in at["1001"].items()},
        "teardown": {f: at["exit"][f] - v for f, v in at["1002"].items()},
    }


def bad_statuses(lines: list[dict]) -> list[str]:
    return [str(d.get("status") or "INCOMPLETE(work_status_missing)") for d in lines if d.get("status") != "ok"]


def phase_deltas(lines: list[dict[str, str]], fields: tuple[str, ...]) -> dict:
    """build = at 1001, stable_loop = 1002 - 1001, teardown = exit - 1002, per kind, from cumulative counters."""
    out: dict = {}
    for kind in WORK_KINDS:
        at: dict[str, dict[str, int]] = {}
        for d in lines:
            if d.get("kind") != kind:
                continue
            marker = str(d.get("at"))
            if marker in at:
                raise ValueError(f"duplicate marker {marker} for {kind}")
            at[marker] = {f: parse_strict_u64(f"{kind}.{f}", d.get(f), 0) for f in fields}
        if set(at) != {"1001", "1002", "exit"}:
            raise ValueError(f"missing marker for {kind}: have {sorted(at)}")
        out[kind] = split_phases(at)
        for phase, vals in out[kind].items():
            negative = [f for f, v in vals.items() if v < 0]
            if negative:
                raise ValueError(f"non-monotonic counters in {phase}/{kind}: {negative}")
    return out


def check_stable(n: int, policy: str, snaps: list[dict[str, str]], work_lines: list[dict[str, str]], work: dict) -> list[str]:
    try:
        return stable_errors(n, policy, snaps, work_lines, work)
    except (KeyError, ValueError) as exc:
        return [f"INCOMPLETE(phase_snapshots:{exc})"]


def stable_errors(n: int, policy: str, snaps: list[dict[str, str]], work_lines: list[dict[str, str]], work: dict) -> list[str]:
    """Contract of the stable loop: nothing pending at 1001, no arena created or destroyed, fixed V and E.

    `members == analyses * V` holds for today's collector and this fixture only; see the #500/#501 contract in
    docs/mir/adaptive-benchmark.md before changing it. Pruning (#501) keeps it: it settles whole generations here.
    """
    m = {s.get("marker"): s for s in snaps}
    if "1001" not in m or "1002" not in m:
        return ["INCOMPLETE(phase_snapshots)"]
    errs = []
    for label, f in (("created", ("dynamic_small", "dynamic_paged")), ("live", ("live_dynamic_arenas",)), ("allocated", ("allocated_bytes",))):
        a, b = (sum(int(m[x][k]) for k in f) for x in ("1001", "1002"))
        if a != b:
            errs.append(f"FAIL(phase_not_stable:{label}:{a}->{b})")
    # N nodes plus one more arena the fixture always holds; a stable but different count is a different graph.
    for marker in ("1001", "1002"):
        live = int(m[marker]["live_dynamic_arenas"])
        if live != n + 1:
            errs.append(f"FAIL(phase_not_stable:live_at_{marker}={live},want={n + 1})")
    if policy == "off":
        return errs
    if any(d.get("at") == "1001" and d.get("pending") != "0" for d in work_lines):
        errs.append("FAIL(phase_not_stable:pending_at_1001)")
    # Measured (#498): the Full snapshot adds one arena (V=N+1) but no edge; the plan assumed E=3N.
    for kind, vertices, edges in (("full", n + 1, 2 * n), ("incremental", n, 2 * n)):
        d = work[kind]["stable_loop"]
        if (d["members"], d["edges"]) != (d["analyses"] * vertices, d["analyses"] * edges):
            errs.append(f"FAIL(phase_not_stable:{kind}:analyses={d['analyses']},members={d['members']},edges={d['edges']})")
    return errs


def epoch_phases(lines: list[dict[str, str]]) -> dict:
    """Phase differences of validated epoch records, `epoch` itself included. A `none` (no epoch yet, or no timing)
    counts as 0 here: the raw records stay in the row."""
    fields = ("epoch", "invalidations", "unchanged_analyses", "comparable_analyses", "stable_ns", "observed_ns")
    return split_phases({d["at"]: {f: 0 if d[f] == "none" else int(d[f]) for f in fields} for d in lines})


def memo_phases(lines: list[dict[str, str]]) -> dict:
    """Phase differences of validated memo records; `certified_max_ns` is no counter and stays in the raw ones."""
    fields = (*MEMO_COUNTERS, "certified_ns", *(f for f in (*PRUNE_COUNTERS, *PROPAGATION_COUNTERS, *HINT_COUNTERS, *BOUNDARY_COUNTERS, "prune_ns") if f in lines[-1]))
    return split_phases({d["at"]: {f: 0 if d[f] == "none" else int(d[f]) for f in fields} for d in lines})


def check_stable_epoch(phases: dict, work: dict, noops: int = 0) -> list[str]:
    """No invalidation in the stable loop, and generations were settled there (otherwise the zero proves nothing): by an
    analysis, a certificate or pruning."""
    loop = phases["stable_loop"]
    errs = []
    if loop["epoch"] or loop["invalidations"]:
        errs.append(f"FAIL(phase_epoch_moved:epoch={loop['epoch']},invalidations={loop['invalidations']})")
    analyses = sum(work[k]["stable_loop"]["analyses"] for k in WORK_KINDS)
    if analyses + noops == 0:
        errs.append("FAIL(phase_vacuous:no_generation_in_stable_loop)")
    elif (loop["comparable_analyses"], loop["unchanged_analyses"]) != (analyses, analyses):
        errs.append(f"FAIL(phase_epoch:analyses={analyses},comparable={loop['comparable_analyses']},unchanged={loop['unchanged_analyses']})")
    return errs


def cmd_phases(args: argparse.Namespace) -> int:
    global TIMEOUT_S, STAGE
    TIMEOUT_S = args.timeout_s
    with tempfile.TemporaryDirectory() as td:
        workdir = args.resume + ".bin" if args.resume else td
        args.src, args.binary = build_template(args.bork, args.runtime_lib, args.template, {"N": args.n, "REP": args.rep}, workdir, "phased", keep=bool(args.resume), layout=args.layout)
        args.runtime_lib = args.runtime_lib or built(args.binary)["runtime_path"]
        if args.resume:
            check_same_campaign(args.resume)
        args.mode, args.workload = "phases", os.path.basename(args.template).removesuffix(".bork.in")
        args.bork_sha256, args.lib_sha256 = file_sha256(args.bork), file_sha256(args.runtime_lib)
        prov = provenance(args)
        if args.resume and (done := find_completed(args.resume, prov["cell_id"], args.runs)):
            print(json.dumps({**done, "resumed": True}))
            return 0
        row: dict = {**prov, "raw_ns": [], "phase_ns": [], "phase_ns_rss_sampled": []}
        want = f"1001\n1002\n{args.rep}\n"
        try:
            # A: phase times, nothing but the program's own stdout. Sampled runs measure the monitor's overhead.
            arms = [("phase_ns", False)] + ([("phase_ns_rss_sampled", True)] if args.rss_overhead else [])
            for key, sample in arms:
                env = build_env(args.alloc, args.policy, args.k, args.work, False, False, None)
                for _ in range(args.runs):
                    STAGE = "timing_phases"
                    r = run_steady_rss(args.binary, env, sample=sample)
                    if r["rc"] != 0 or r["stdout"] != want or "loop_ns" not in r:
                        print(json.dumps({**row, "status": f"FAIL(exit={r['rc']},stdout={r['stdout'][-200:]!r})"}))
                        return 1
                    fields = ("build_ns", "loop_ns", "teardown_ns", "total_ns") + (("rss_steady_kb",) if sample else ())
                    row[key].append({f: r[f] for f in fields})
            row["raw_ns"] = [p["total_ns"] for p in row["phase_ns"]]
            # B: phase work. Its times are not comparable with A.
            STAGE = "telemetry"
            env = build_env(args.alloc, args.policy, args.k, args.work, True, args.policy != "off", "1001,1002")
            rc, out, err, _, rss = run_once(args.binary, env, use_time=True)
        except CellTimeout as exc:
            stage = "stable_loop" if "1001" in exc.stdout.split() else "build"
            print(json.dumps({**row, "status": f"TIMEOUT({stage}:{TIMEOUT_S:g})", "stderr": exc.stderr[-4000:]}))
            return 1
        row["rss_peak_kb"] = rss
        row["snapshots"] = parse_prefixed_kv(err, "bork arena snapshot:")
        row["gc_work"] = parse_prefixed_kv(err, "bork gc work:")
        row["timing_work"] = parse_prefixed_kv(err, "bork gc timing-work:")
        row["gc_stats"] = (parse_prefixed_kv(err, "bork gc stats:") or [None])[-1]
        row["timing"] = (parse_prefixed_kv(err, "bork gc timing:") or [None])[-1]
        errs = [] if rc == 0 and out == want else [f"FAIL(telemetry:exit={rc})"]
        work: dict = {}
        if args.policy != "off":
            try:
                work = phase_deltas(row["gc_work"], WORK_U64_FIELDS)
                row["timing_work_phases"] = phase_deltas(row["timing_work"], TIMING_WORK_U64_FIELDS)
            except ValueError as exc:
                errs.append(f"INCOMPLETE(phase_work:{exc})")
            else:
                for suffix in ([d for d in row[key] if d.get("at") == "exit"] for key in ("gc_work", "timing_work")):
                    errs.extend(bad_statuses(suffix))
                errs.extend(validate_timing(row["timing"], row["gc_stats"]))
        row["work_phases"] = work
        row["gc_epoch"] = parse_prefixed_kv(err, "bork gc epoch:")
        row["pause_max_ge_50ms"] = pause_flag(row["timing"])
        row["gc_memo"] = memo_records(err)
        with open(args.runtime_lib, "rb") as fh:
            library = fh.read()
        instrumented = b"bork gc epoch:" in library
        noops = 0
        if b"bork gc memo:" not in library:
            row["memo_phases"] = "not_instrumented"
        else:
            found = validate_memo(row["gc_memo"], row["gc_stats"], args.policy, True, markers=("1001", "1002", "exit"), matched=not args.mixed_pair, pruning=b"bork gc prune:" in library, propagation=b"propagated_seeds=" in library, hint=b"hint_attempts=" in library, boundary=b"boundary_tests=" in library)
            errs.extend(found)
            if row["gc_memo"] and not found:
                row["memo_phases"] = memo_phases(row["gc_memo"])
                loop = row["memo_phases"]["stable_loop"]
                noops = loop["certified_noop"] + loop.get("prune_fully_pruned_batches", 0)
        if not instrumented:
            row["epoch_phases"] = "not_instrumented"
        else:
            found = validate_epoch(row["gc_epoch"], row["gc_work"], row["gc_stats"], args.policy, args.policy != "off", markers=("1001", "1002", "exit"))
            errs.extend(found)
            if args.policy != "off" and work and not found:
                row["epoch_phases"] = epoch_phases(row["gc_epoch"])
                if not args.changing_loop:
                    errs.extend(check_stable_epoch(row["epoch_phases"], work, noops))
        if not args.changing_loop and (args.policy == "off" or work):
            errs.extend(check_stable(args.n, args.policy, row["snapshots"], row["gc_work"], work))
        print(json.dumps({**row, "status": ";".join(errs) or "ok"}))
        return 1 if errs else 0


def main() -> int:
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("run-cell")
    c.add_argument("--mode", required=True, choices=["smoke", "calib", "accept"])
    c.add_argument("--workload", required=True)
    c.add_argument("--binary", required=True)
    c.add_argument("--alloc", required=True, choices=list(EXPECTED_ALLOCS))
    c.add_argument("--policy", required=True, choices=list(EXPECTED_POLICIES))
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
    c.add_argument("--bork-sha256", default=None)
    c.add_argument("--lib-sha256", default=None)
    c.add_argument("--layout", default=None, help="the layout the program must have been built with")
    c.add_argument("--src", default=None)
    c.add_argument("--rep", default=None)
    c.add_argument("--l", default=None)
    c.add_argument("--timeout-s", type=float, default=None)
    c.add_argument("--resume", default=None, help="campaign JSONL whose completed cells are reused")
    c.add_argument("--campaign-id", default=None)
    c.add_argument("--budget-exhausted", action="store_true", help="measure nothing: reuse a completed row or report NOT_RUN")
    c.set_defaults(func=cmd_run_cell)

    d = sub.add_parser("paired-diff")
    d.add_argument("--name", required=True)
    d.add_argument("--op-bin", required=True)
    d.add_argument("--ctl-bin", required=True)
    d.add_argument("--alloc", required=True, choices=list(EXPECTED_ALLOCS))
    d.add_argument("--policy", required=True, choices=list(EXPECTED_POLICIES))
    d.add_argument("--denom", type=float, required=True)
    d.add_argument("--expect-stdout", required=True)
    d.add_argument("--k", default=None)
    d.add_argument("--work", default=None)
    d.add_argument("--timeout-s", type=float, default=None)
    d.set_defaults(func=cmd_paired_diff)

    dr = sub.add_parser("paired-diff-retry")
    dr.add_argument("--name", required=True)
    dr.add_argument("--op-src", required=True)
    dr.add_argument("--ctl-src", required=True)
    dr.add_argument("--bork", required=True)
    dr.add_argument("--runtime-lib", default=None)
    dr.add_argument("--layout", default=None)
    dr.add_argument("--alloc", required=True, choices=list(EXPECTED_ALLOCS))
    dr.add_argument("--policy", required=True, choices=list(EXPECTED_POLICIES))
    dr.add_argument("--denom-mult", type=float, required=True)
    dr.add_argument("--expect-stdout-expr", required=True)
    dr.add_argument("--initial-l", type=int, default=50_000)
    dr.add_argument("--scale-factor", type=int, default=2)
    dr.add_argument("--max-l", type=int, default=400_000)
    dr.add_argument("--max-attempts", type=int, default=4)
    dr.add_argument("--k", default=None)
    dr.add_argument("--work", default=None)
    dr.add_argument("--timeout-s", type=float, default=None)
    dr.set_defaults(func=cmd_paired_diff_retry)

    bp = sub.add_parser("build-program", help="build one program, check its layout, print the path of the runtime it is linked with")
    bp.add_argument("--bork", required=True)
    bp.add_argument("--src", required=True)
    bp.add_argument("--out", required=True)
    bp.add_argument("--runtime-lib", default=None)
    bp.add_argument("--layout", default=None)
    bp.add_argument("--keep", action="store_true", help="use OUT if it is there and still what a build would give; fail if it is not")
    bp.add_argument("--campaign", default=None, help="fail if this campaign file has rows of an earlier schema")
    bp.set_defaults(func=cmd_build_program)

    ve = sub.add_parser("validate-expect")
    ve.add_argument("--expect-k", required=True)
    ve.add_argument("--expect-work", required=True)
    ve.set_defaults(func=cmd_validate_expect)

    vm = sub.add_parser("validate-manifest-dir")
    vm.add_argument("--manifest", required=True)
    vm.add_argument("--dir", required=True)
    vm.set_defaults(func=cmd_validate_manifest_dir)

    va = sub.add_parser("validate-accept")
    va.add_argument("--manifest", required=True)
    va.add_argument("--jsonl", required=True)
    va.add_argument("--expect-k", required=True)
    va.add_argument("--expect-work", required=True)
    va.add_argument("--bork-sha256", required=True)
    va.add_argument("--lib-sha256", required=True)
    va.add_argument("--bork-sha256-post", default=None)
    va.add_argument("--lib-sha256-post", default=None)
    va.add_argument("--layout", default=None, help="the layout every row must have been built with")
    va.add_argument("--paired-diff-jsonl", default=None)
    va.add_argument("--require-paired-diff", action="store_true")
    va.set_defaults(func=cmd_validate_accept)

    v = sub.add_parser("validate-survivors")
    v.add_argument("--mode", required=True, choices=["smoke", "calib", "accept"])
    v.add_argument("--jsonl", required=True)
    v.set_defaults(func=cmd_validate_survivors)

    ph = sub.add_parser("phases", help="stable-loop variant: independent N and REP, per-phase time and work")
    ph.add_argument("--template", required=True)
    ph.add_argument("--runtime-lib", default=None, help="default: the archive of build.rs that the compiler links")
    ph.add_argument("--n", type=int, required=True)
    ph.add_argument("--rep", type=int, required=True)
    ph.add_argument("--runs", type=int, default=5)
    ph.add_argument("--resume", default=None)
    ph.add_argument("--rss-overhead", action="store_true", help="also time the phases under the RSS sampler")
    ph.add_argument("--mixed-pair", action="store_true", help="compiler and runtime of different versions: only ordinary polls, nothing certified (#500)")
    ph.add_argument("--changing-loop", action="store_true", help="the loop between 1001 and 1002 changes the graph, so nothing is required to be stable (#512)")
    ph.set_defaults(func=cmd_phases)
    ab = sub.add_parser("ab", help="paired runtime A/B: ratio = candidate / baseline")
    ab.add_argument("--template", required=True)
    ab.add_argument("--baseline-lib", default=None, help="default: the archive of build.rs that the compiler links")
    ab.add_argument("--candidate-lib", default=None, help="as --baseline-lib")
    ab.add_argument("--baseline-layout", default=None, help="as --layout, which is that of the candidate")
    ab.add_argument("--rep", type=int, default=None)
    ab.add_argument("--l", type=int, default=None)
    ab.add_argument("--n", type=int, default=None)
    ab.add_argument("--max-series", type=int, default=3)
    ab.add_argument("--baseline-bork", default=None, help="compiler of the baseline side (default: --bork)")
    ab.add_argument("--require-pre-gate", action="store_true", help="DISQUALIFIED(pre_gate) unless both sides show backward_seen=0")
    ab.set_defaults(func=cmd_ab)
    for x in (ph, ab):
        x.add_argument("--bork", required=True)
        x.add_argument("--layout", default=None, help="bork build --layout, always strict; pgo needs the archive of build.rs")
        x.add_argument("--alloc", required=True, choices=list(EXPECTED_ALLOCS))
        x.add_argument("--policy", required=True, choices=list(EXPECTED_POLICIES))
        x.add_argument("--k", default=None)
        x.add_argument("--work", default=None)
        x.add_argument("--timeout-s", type=float, default=1800)
        x.add_argument("--campaign-id", default=None)

    args = p.parse_args()
    global TIMEOUT_S
    TIMEOUT_S = getattr(args, "timeout_s", None)
    if args.cmd.startswith("paired-diff"):
        try:
            return args.func(args)
        except CellTimeout as exc:
            return paired_timeout_row(args, exc)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
