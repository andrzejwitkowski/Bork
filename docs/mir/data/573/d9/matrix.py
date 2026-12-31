#!/usr/bin/env python3
"""matrix.py BORK [--mode release|audit|both]: run docs/mir/data/573/d9/sources/*.bork against expected.tsv.
Enforces strict exit codes, expected diagnostic categories (never accepting signals, crashes, missing files,
or internal errors as refusals), and the full 13-key BORK_LEASE_AUDIT report matching tests/common/mod.rs.
Run in the root of a worktree under scripts/guarded.sh with LD_LIBRARY_PATH set."""
import os, pathlib, subprocess, sys, tempfile

AUDIT_KEYS = sorted([
    "ordered_leases", "adaptive_backward_leases", "hidden_backward_leases", "external_leases", "observation_pins",
    "self_lease_attempts", "scoped_escape_attempts", "ledger_mismatch", "unmatched_release", "live_mismatch",
    "invariant_aborts", "outstanding", "unowned_handles",
])
ZERO_KEYS = [
    "self_lease_attempts", "scoped_escape_attempts", "ledger_mismatch", "unmatched_release",
    "live_mismatch", "invariant_aborts", "unowned_handles", "outstanding",
]
ENV_DIAG = "error: codegen: this closure needs something that is freed before the value that stores it"
FE_DIAG = "error: ownership:"


def parse_audit_report(stderr):
    for line in stderr.splitlines():
        if line.startswith(("BORK_LEASE_AUDIT violation", "BORK_LEASE_AUDIT mismatch", "BORK_LEASE_AUDIT unmatched")):
            return f"audit reported: {line}"
    reports = [l for l in stderr.splitlines() if l.startswith("BORK_LEASE_AUDIT ordered_leases=")]
    if not reports:
        return "no audit report (aborted or never reached teardown)"
    if len(reports) > 1:
        return f"expected 1 audit report, got {len(reports)}"
    counters = {}
    for kv in reports[0].split()[1:]:
        if "=" not in kv:
            return f"malformed field `{kv}`"
        k, v = kv.split("=", 1)
        if not v.isdigit():
            return f"non-integer counter `{kv}`"
        if k in counters:
            return f"duplicate counter `{k}`"
        counters[k] = int(v)
    if sorted(counters) != AUDIT_KEYS:
        return f"incomplete report, keys={sorted(counters)}"
    bad = [f"{k}={counters[k]}" for k in ZERO_KEYS if counters[k] != 0]
    return ", ".join(bad) if bad else None


def check_refusal(rc, stderr, exp):
    if rc <= 0:
        return False, f"signal/zero rc={rc}"
    if rc != 1:
        return False, f"unexpected rc={rc}"
    low = stderr.lower()
    if "internal error" in low or "panicked" in low or "no such file" in low:
        return False, f"crash/infra rc={rc}: {stderr.strip().splitlines()[0] if stderr.strip() else ''}"
    if exp in ("deferred_574", "deferred_575_d9c", "refused_base_b2_contract"):
        ok = ENV_DIAG in stderr
        return ok, f"rc={rc}" + ("" if ok else f" UNEXPECTED_DIAG: {stderr.strip()[:120]}")
    # refused_uaf: expect typed EnvLifetime diagnostic or documented #589 ownership front-end refusal.
    ok = ENV_DIAG in stderr or FE_DIAG in stderr
    return ok, f"rc={rc}" + ("" if ok else f" UNEXPECTED_DIAG: {stderr.strip()[:120]}")


def run_accepted(bork, src, td, name, mode, want_exit=5):
    ok = True
    parts = []
    modes = [("rel", [])] if mode == "release" else [("dbg", ["-g"])] if mode == "audit" else [("rel", []), ("dbg", ["-g"])]
    for label, flags in modes:
        exe = pathlib.Path(td) / f"{name}_{label}"
        br = subprocess.run([bork, "build", *flags, "-o", str(exe), str(src)], capture_output=True, text=True)
        if br.returncode != 0:
            ok = False
            parts.append(f"{label}=BUILD_FAIL({br.returncode})")
            continue
        env = dict(os.environ, BORK_LEASE_AUDIT="1") if label == "dbg" else dict(os.environ)
        rr = subprocess.run([str(exe)], env=env, capture_output=True, text=True)
        if rr.returncode != want_exit:
            ok = False
            parts.append(f"{label}={rr.returncode}(want {want_exit})")
            continue
        if label == "dbg":
            err = parse_audit_report(rr.stderr)
            if err is not None:
                ok = False
                parts.append(f"{label}=AUDIT_FAIL({err})")
                continue
        parts.append(f"{label}={rr.returncode}")
    return ok, " ".join(parts)


def main():
    bork = sys.argv[1]
    mode = sys.argv[3] if len(sys.argv) > 3 and sys.argv[2] == "--mode" else "both"
    base = pathlib.Path(__file__).resolve().parent
    lines = (base / "expected.tsv").read_text().splitlines()[1:]
    ok_all = True
    with tempfile.TemporaryDirectory(dir="target") as td:
        for line in lines:
            name, _oracle, exp = line.split("\t")
            src = base / "sources" / f"{name}.bork"
            if exp == "excluded_syntax":
                print(f"skip {name:36s} exp={exp}")
                continue
            if exp in ("refused_uaf", "refused_base_b2_contract") or exp.startswith("deferred_"):
                exe = pathlib.Path(td) / name
                r = subprocess.run([bork, "build", "-o", str(exe), str(src)], capture_output=True, text=True)
                ok, tag = check_refusal(r.returncode, r.stderr, exp)
            else:
                ok, tag = run_accepted(bork, src, td, name, mode)
            ok_all &= ok
            print(f"{'ok' if ok else 'FAIL':4s} {name:36s} exp={exp:25s} got={tag}")
    sys.exit(0 if ok_all else 1)


if __name__ == "__main__":
    main()
