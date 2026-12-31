#!/usr/bin/env python3
"""verify_573.py BORK [--mode release|audit|both]: validate the full #573 revision 2 matrix from sources_573.json.
Checks the exact 144/144 UAF bijection (141 distinct entries in sources_573.json + 3 PR 1 fixtures already in
tests/fixtures/closure_env_refused/: seg_push_issue, seg_push_t_i32, seg_push_t_n) plus all 21 controls = 165 programs.
Reuses matrix.py's strict refusal-diagnostic and 13-key BORK_LEASE_AUDIT validators."""
import json, pathlib, subprocess, sys, tempfile
import matrix

CONTROL_SECS = ("Kontrole", "do D9", "rekurencja", "### Poprawne")
FIXTURE_3 = ["seg_push_issue", "seg_push_t_i32", "seg_push_t_n"]


def main():
    bork = sys.argv[1]
    mode = sys.argv[3] if len(sys.argv) > 3 and sys.argv[2] == "--mode" else "both"
    base = pathlib.Path(__file__).resolve().parent
    repo = base.parents[4]
    bundle = json.loads((base / "sources_573.json").read_text())
    rows = [l.rstrip("\n").split("\t") for l in (base / "sources_573.tsv").read_text().splitlines()[1:] if l.strip()]
    assert len(bundle) == 162 and len(rows) == 162, (len(bundle), len(rows))
    assert (base / "sources_573" / "r1_cb2.bork").read_text() == bundle["r1_cb2.bork"], "r1_cb2.bork drifted"

    uaf_rows = [r for r in rows if not any(x in r[2] for x in CONTROL_SECS)]
    ctl_rows = [r for r in rows if any(x in r[2] for x in CONTROL_SECS)]
    assert len(uaf_rows) == 141 and len(ctl_rows) == 21, (len(uaf_rows), len(ctl_rows))

    ok_all = True
    uaf_ok = ctl_ok = 0
    with tempfile.TemporaryDirectory(dir="target") as td:
        tdir = pathlib.Path(td)
        for fname, key, _note in uaf_rows:
            src = tdir / f"{fname}.bork"
            src.write_text(bundle[f"{fname}.bork"])
            r = subprocess.run([bork, "build", "-o", str(tdir / f"o_{fname}"), str(src)], capture_output=True, text=True)
            ok, tag = matrix.check_refusal(r.returncode, r.stderr, "refused_uaf")
            uaf_ok += ok
            ok_all &= ok
            if not ok:
                print(f"FAIL UAF {fname} ({key}): {tag}")
        for name in FIXTURE_3:
            src = repo / "tests/fixtures/closure_env_refused" / f"{name}.bork"
            r = subprocess.run([bork, "build", "-o", str(tdir / f"o_{name}"), str(src)], capture_output=True, text=True)
            ok, tag = matrix.check_refusal(r.returncode, r.stderr, "refused_uaf")
            uaf_ok += ok
            ok_all &= ok
            if not ok:
                print(f"FAIL UAF fixture {name}: {tag}")
        for fname, key, _note in ctl_rows:
            src = tdir / f"{fname}.bork"
            src.write_text(bundle[f"{fname}.bork"])
            ok, tag = matrix.run_accepted(bork, src, td, fname, mode, want_exit=5)
            ctl_ok += ok
            ok_all &= ok
            if not ok:
                print(f"FAIL CTL {fname} ({key}): {tag}")
    print(f"VERIFY_573: UAFs={uaf_ok}/144 controls={ctl_ok}/21")
    sys.exit(0 if ok_all else 1)


if __name__ == "__main__":
    main()
