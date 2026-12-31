#!/usr/bin/env python3
"""matrix.py BORK [--mode release|audit|both]: run docs/mir/data/573/d9/sources/*.bork against expected.tsv.
Run in the root of a worktree under scripts/guarded.sh with LD_LIBRARY_PATH set."""
import os, pathlib, subprocess, sys, tempfile

def main():
    bork = sys.argv[1]
    mode = sys.argv[3] if len(sys.argv) > 3 and sys.argv[2] == "--mode" else "both"
    base = pathlib.Path(__file__).resolve().parent
    lines = (base / "expected.tsv").read_text().splitlines()[1:]
    ok_all = True
    with tempfile.TemporaryDirectory(dir="target") as td:
        for line in lines:
            name, oracle, exp = line.split("\t")
            src = base / "sources" / f"{name}.bork"
            if exp == "excluded_syntax":
                print(f"skip {name:36s} exp={exp}")
                continue
            if exp == "refused_uaf" or exp.startswith("deferred_") or exp == "refused_base_b2_contract":
                exe = pathlib.Path(td) / name
                r = subprocess.run([bork, "build", "-o", str(exe), str(src)], capture_output=True, text=True)
                ok = r.returncode != 0 and "internal error" not in r.stderr
                tag = f"rc={r.returncode}" + (" INTERNAL!" if "internal error" in r.stderr else "")
            else:
                ok = True
                parts = []
                for label, flags in ([("rel", [])] if mode == "release" else [("dbg", ["-g"])] if mode == "audit" else [("rel", []), ("dbg", ["-g"])]):
                    exe = pathlib.Path(td) / f"{name}_{label}"
                    br = subprocess.run([bork, "build", *flags, "-o", str(exe), str(src)], capture_output=True, text=True)
                    if br.returncode != 0:
                        ok = False
                        parts.append(f"{label}=BUILD_FAIL({br.returncode})")
                        continue
                    env = dict(os.environ, BORK_LEASE_AUDIT="1") if label == "dbg" else dict(os.environ)
                    rr = subprocess.run([str(exe)], env=env, capture_output=True, text=True)
                    ok &= rr.returncode == 5
                    parts.append(f"{label}={rr.returncode}")
                tag = " ".join(parts)
            ok_all &= ok
            print(f"{'ok' if ok else 'FAIL':4s} {name:36s} exp={exp:18s} got={tag}")
    sys.exit(0 if ok_all else 1)

if __name__ == "__main__":
    main()
