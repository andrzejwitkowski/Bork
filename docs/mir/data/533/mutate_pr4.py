"""mutate_pr4.py [number..]: #533, PR 4. Each mutation breaks one HomeProof/`unsure` rule and has to turn the named test FAILED.
Run in the root of a worktree whose tracked files are committed, under `scripts/guarded.sh`:
`LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu scripts/guarded.sh python3 docs/mir/data/533/mutate_pr4.py`.
Runs sequentially in `target/mutate_pr4/0` with `CARGO_BUILD_JOBS=2` (stays well under 6 GiB).
Preserves the #612 fix (`tar -x -m` and `(ROOT / "target/ci").exists()` cache reuse guard).
Caught: the named test ran and failed. Compile error, timeout, pass, or missing result is a failure of this script."""
import os, pathlib, re, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate_pr4", 420
ADDR = "src/mir/lease/addressed.rs"
LEASE = "src/mir/lease.rs"

LIB = lambda t: ("--lib", None, t)
ITEST = lambda n, t: ("--test", n, t)

PROD = LIB("mir::lease::addressed_tests::home_proof_produces_in_home_only_with_verified_evidence")
CONS = LIB("mir::lease::addressed_tests::home_proof_consumption_keeps_home_drops_identity_and_pins")
HOME_OTHER = ITEST("r3_addressed", "home_closure_other_is_refused")
REBOUND = ITEST("r3_addressed", "b_rebound_is_refused")

MUTATIONS = [
    ("skip home loss on Unknown closure write", ADDR,
     "let kept = matches!(write, Some(Some(CaptureWrite::InHome)));",
     "let kept = true;",
     HOME_OTHER),
    ("InHome produced without ret_in_sink proof", LEASE,
     "&& self.sums.ret_in_sink.contains(callee)\n                        && self.body.local(dest.local).is_some_and(|d| self.tcx.holds_object(d.ty)) =>",
     "&& true\n                        && self.body.local(dest.local).is_some_and(|d| self.tcx.holds_object(d.ty)) =>",
     PROD),
    ("home_of accepts Root::Old earlier instance", LEASE,
     "(st.placed.contains(&l) && Self::owner_instance(st, l, o) == Some(false)).then_some(o)",
     "(st.placed.contains(&l) && Self::owner_instance(st, l, o).is_some()).then_some(o)",
     CONS),
    ("replace_object keeps stale oid/fv/fv_old", ADDR,
     "st.oid.remove(&l);\n    st.fv.remove(&l);\n    st.fv_old.remove(&l);",
     "// mutated",
     CONS),
    ("replace_object keeps obs pins on InHome", ADDR,
     "a.obs.clear();",
     "// mutated",
     CONS),
    ("creator write restores home proof after loss", ADDR,
     "replace_object(st, l, was.has_home);",
     "replace_object(st, l, true);",
     CONS),
    ("join unions homed instead of intersecting", LEASE,
     "homed: if a.homed.is_empty() || b.homed.is_empty() { BTreeMap::new() } else { agree(&a.homed, &b.homed) },",
     "homed: a.homed.clone().into_iter().chain(b.homed.clone()).collect(),",
     CONS),
    ("join drops unsure", LEASE,
     "unsure: if a.unsure.is_empty() && b.unsure.is_empty() { BTreeSet::new() } else { a.unsure.union(&b.unsure).copied().collect() },",
     "unsure: BTreeSet::new(),",
     CONS),
    ("join skips close_unsure", LEASE,
     "    close_unsure(&mut unsure, &fobjs);\n    S {",
     "    S {",
     CONS),
    ("absent closure_writes contract treated as InHome", ADDR,
     "let kept = matches!(write, Some(Some(CaptureWrite::InHome)));",
     "let kept = matches!(write, None | Some(Some(CaptureWrite::InHome)));",
     CONS),
    ("Addressed::of skips Never-write object (b_rebound)", ADDR,
     "if is_obj {\n                    add(*bi, l, false);\n                }",
     "// mutated",
     REBOUND),
    ("tracked_targets ignores st.unsure", LEASE,
     "if st.unsure.contains(s)\n                    || st.frefs_poison.contains(&(*s, k))",
     "if st.frefs_poison.contains(&(*s, k))",
     REBOUND),
    ("site_of ignores st.unsure for oid", LEASE,
     "return Some(*site).filter(|s| !st.unsure.contains(s));",
     "return Some(*site);",
     CONS),
    ("ArenaCreateDynamic keeps homed of recreated arena", LEASE,
     "st.homed.retain(|_, h| st.f.get(h) != Some(&Own::Dyn(*dst)));",
     "// mutated",
     CONS),
    ("close keeps homed of ended region", LEASE,
     "st.homed.retain(|_, h| !st.f.get(h).is_some_and(|o| self.dies_with(*o, r)));",
     "// mutated",
     CONS),
    ("audit_field_write ignores st.unsure", LEASE,
     "a.writes.push((field, if unsure { WriteProof::Unproven } else { proof }));",
     "a.writes.push((field, proof));",
     CONS),
    ("addr_mark_param_unknown clobbers Held::Object InHome", ADDR,
     "if !self.is_param(l) || matches!(self.addressed.vars.get(&l).map(|v| v.held), None | Some(Held::Object)) {",
     "if !self.is_param(l) || !self.addressed.vars.contains_key(&l) {",
     ITEST("r3_addressed", "borrow_then_field_keeps_in_home")),
    ("addr_closure skips recording nested Held::Object write", ADDR,
     "                    if let Some(pos) = self.arg_pos(l) {\n                        self.cur.borrow_mut().writes.insert(pos, CaptureWrite::Unknown);\n                    }",
     "                    // mutated",
     LIB("mir::lease::addressed_tests::nested_object_closure_preserves_writes_c5_and_rollback")),
    ("is_current_object_home lets is_param bypass Old and lost homed", LEASE,
     "&& !matches!(self.ident(&ArenaTarget::Home(h), region, st), Ident::Old(_))\n            && (!self.is_param(h) || st.homed.get(&h) == Some(&h))",
     "&& (self.is_param(h) || !matches!(self.ident(&ArenaTarget::Home(h), region, st), Ident::Old(_)))",
     LIB("mir::lease::addressed_tests::is_current_object_home_checks_old_and_param_home")),
    ("BeforeFact::has_home drops symbolic homed across repeated copy-back", ADDR,
     "                        has_home: Self::home_of(st, d).is_some()\n                            || (self.is_param(d)\n                                && st.homed.get(&d) == Some(&d)\n                                && !matches!(self.ident(&super::ArenaTarget::Home(d), RegionId(0), st), super::Ident::Old(_))),",
     "                        has_home: Self::home_of(st, d).is_some(),",
     PROD),
]


def run(at, spec):
    kind, name, test = spec
    cmd = ["cargo", "test", "--profile", "ci", "--features", "codegen", kind]
    if name:
        cmd.append(name)
    cmd += ["--", "--exact", test]
    env = dict(os.environ, CARGO_TARGET_DIR=str(at / "target"), CARGO_BUILD_JOBS="2")
    try:
        r = subprocess.run(cmd, cwd=at, env=env, capture_output=True, text=True, timeout=LIMIT)
    except subprocess.TimeoutExpired:
        return "timeout"
    said = re.search(rf"^test {re.escape(test)} \.\.\. (\w+)", r.stdout, re.M)
    return said.group(1) if said else "no result: " + "\n".join(l for l in r.stderr.splitlines() if l.startswith("error"))[:300]


def main():
    picked = [int(a) for a in sys.argv[1:]] or list(range(1, len(MUTATIONS) + 1))
    at = WORK / "0"
    at.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(["git", "archive", "HEAD"], check=True, cwd=ROOT, capture_output=True).stdout
    # `-m`: with the time of the commit, cargo would take what an earlier run built from a mutant for up to date.
    subprocess.run(["tar", "-x", "-m", "-C", str(at)], input=archive, check=True)
    if (ROOT / "target/ci").exists() and not (at / "target/ci").exists():
        (at / "target").mkdir(exist_ok=True)
        subprocess.run(["cp", "-a", "--reflink=auto", str(ROOT / "target/ci"), str(at / "target/")], check=True)

    results = []
    seen_specs = []
    for _, _, _, _, spec in MUTATIONS:
        if spec not in seen_specs:
            seen_specs.append(spec)
    base_ok = all(run(at, s) == "ok" for s in seen_specs)
    results.append((0, "no mutation", base_ok))

    for n in picked:
        name, file, old, new, spec = MUTATIONS[n - 1]
        source = (at / file).read_text()
        assert source.count(old) == 1, f"{n} ({name}): expected 1 match, found {source.count(old)}"
        (at / file).write_text(source.replace(old, new))
        try:
            said = run(at, spec)
        finally:
            (at / file).write_text(source)
        results.append((n, f"{name}: {said}", said == "FAILED"))

    for n, name, ok in results:
        print(f"{n} {'ok' if not n and ok else 'caught' if ok else 'NOT CAUGHT'}: {name}")
    sys.exit(not all(ok for _, _, ok in results))


main()
