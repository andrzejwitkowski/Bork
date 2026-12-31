"""mutate_pr2.py [number..]: #573 PR 2 mutations. Each breaks one Envs / EnvContract / C5 / rollback / filter invariant
and must turn its named test FAILED (never a compile error or timeout).
Run in the root of a worktree whose tracked files are committed, under scripts/guarded.sh:
  LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu scripts/guarded.sh python3 docs/mir/data/573/mutate_pr2.py
Runs sequentially in target/mutate_pr2/0 reusing target/ci when present."""
import os, pathlib, re, signal, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate_pr2/0", 420
ENVS = "src/mir/lease/envs.rs"
LEASE = "src/mir/lease.rs"

ALGEBRA = "mir::lease::envs_tests::envs_algebra_laws"
QUEUES = "mir::lease::envs_tests::solver_queues_and_fresh_match_frozen"
C5 = "mir::lease::envs_tests::c5_checks_every_env_contract_property"
ROLLBACK = "mir::lease::envs_tests::forced_rollback_matches_fresh_without_premises"
MONO = "mir::lease::envs_tests::dropping_env_contract_properties_only_adds_refusals"
TRANSFER = "mir::lease::envs_tests::envs_transfer_and_judgment_invariants"

CYCLES = "mir::lease::envs_tests::reaches_callable_handles_cyclic_containers_and_unknowns"
LITERALS = "mir::lease::envs_tests::literals_worklist_scaling_and_conservatism"

MUTATIONS = [
    ("join_envs drops Key::Old for missing branch", ENVS,
     "        if !b.contains_key(l) && !e.is_unknown() {\n            Rc::make_mut(e).stays.insert(Key::Old);\n        }",
     "        if false && !b.contains_key(l) && !e.is_unknown() {\n            Rc::make_mut(e).stays.insert(Key::Old);\n        }",
     ALGEBRA),
    ("forget drops Key::Dead without marking Old", ENVS,
     "        if self.moves.remove(&k) | self.stays.remove(&k) {\n            self.stays.insert(Key::Old);\n        }",
     "        let _ = (self.moves.remove(&k) | self.stays.remove(&k));",
     ALGEBRA),
    ("EnvContract::keeps_covers ignores keeps", ENVS,
     "        match (&self.keeps, &o.keeps) {\n            (None, _) => true,\n            (Some(a), Some(b)) => b.is_subset(a),\n            (Some(_), None) => false,\n        }",
     "        true",
     C5),
    ("EnvContract::result_covers ignores result", ENVS,
     "        match (&self.result, &o.result) {\n            (None, _) => true,\n            (Some(a), Some(b)) => a.covers(b),\n            (Some(_), None) => false,\n        }",
     "        true",
     C5),
    ("check_body_c5 skips unmoved check", ENVS,
     "    if exp.unmoved < got.unmoved {",
     "    if false && exp.unmoved < got.unmoved {",
     C5),
    ("check_program_c5 skips refills check", ENVS,
     "    if tab.refills != expected_refills {",
     "    if false && tab.refills != expected_refills {",
     C5),
    ("check_program_c5 skips class contract check", ENVS,
     "        if has_member != got_member || !exp.covers(got) {",
     "        if has_member != got_member && false && !exp.covers(got) {",
     C5),
    ("check_program_c5 skips frozen check", ENVS,
     "    if !tab.set || tab.open {",
     "    if !tab.set {",
     C5),
    ("missing keeps treated as empty instead of unknown", ENVS,
     "        let Some(keeps) = k.and_then(|c| c.keeps.as_ref()) else {",
     "        let keeps_tmp = BTreeSet::new();\n        let Some(keeps) = Some(k.and_then(|c| c.keeps.as_ref()).unwrap_or(&keeps_tmp)) else {",
     TRANSFER),
    ("refills always false on Closure", ENVS,
     "                if has_refill {\n                    e.refills = true;\n                }",
     "                if false && has_refill {\n                    e.refills = true;\n                }",
     TRANSFER),
    ("refills not computed for inert closure bodies", ENVS,
     "        t.refills = closure_bodies\n            .iter()\n            .filter_map(|&n| {\n                let rs = refills(unique.get(n)?);\n                (!rs.is_empty()).then(|| (n.to_string(), rs))\n            })\n            .collect();",
     "        t.refills = BTreeMap::new();",
     TRANSFER),
    ("CopyInto skips new arena when moves is empty", ENVS,
     "                if e.keys().next().is_some() {",
     "                if !e.moves.is_empty() {",
     TRANSFER),
    ("env_kept never sets st.unmoved", ENVS,
     "        if e.refills || e.stays.iter().any(|&k| !is_rest(k) && k != Key::At(Own::Root)) {\n            st.unmoved = true;\n        }",
     "        let _ = (e.refills);",
     C5),
    ("rollback skips resetting envs table", LEASE,
     "            *effect_only.envs.borrow_mut() = sums.envs.borrow().reset();",
     "            *effect_only.envs.borrow_mut() = sums.envs.borrow().clone();\n            effect_only.envs.borrow_mut().open = true;",
     ROLLBACK),
    ("filter leaks E2D findings into production diagnostics", ENVS,
     "    found.retain(|f| !f.2.starts_with(\"E2D\"));",
     "    let _ = found;",
     TRANSFER),
    ("stale never reruns readers", ENVS,
     "fn stale(tab: &mut Tab, body: &Body, tcx: &TyCtx) -> bool {\n    let Some(&ran) = tab.ran.get(&body.name) else {",
     "fn stale(tab: &mut Tab, body: &Body, tcx: &TyCtx) -> bool {\n    if true { return false; }\n    let Some(&ran) = tab.ran.get(&body.name) else {",
     QUEUES),
    ("reaches_callable_memo skips cycle hit propagation", ENVS,
     "            parent.hit |= f.hit;",
     "            let _ = f.hit;",
     CYCLES),
    ("check_program_c5 skips active meta check", ENVS,
     "    if tab.meta.len() != expected_active.len() || !tab.meta.keys().all(|k| expected_active.contains(k.as_str())) {",
     "    if false && (tab.meta.len() != expected_active.len() || !tab.meta.keys().all(|k| expected_active.contains(k.as_str()))) {",
     C5),
    ("check_program_c5 skips class_of completeness", ENVS,
     "    if tab.class_of.len() != closure_bodies.len() || !tab.class_of.keys().all(|k| closure_bodies.contains(k.as_str())) {",
     "    if false && (tab.class_of.len() != closure_bodies.len() || !tab.class_of.keys().all(|k| closure_bodies.contains(k.as_str()))) {",
     C5),
    ("check_program_c5 skips capture count check", ENVS,
     "        if n != b.env_modes.len() {",
     "        if false && n != b.env_modes.len() {",
     C5),
    ("check_program_c5 skips canonical class key check", ENVS,
     "        if tab.keys.get(&expected_key) != Some(&c) {",
     "        if false && tab.keys.get(&expected_key) != Some(&c) {",
     C5),
    ("check_program_c5 skips tys mapping check", ENVS,
     "        if tab.keys.get(&k) != Some(&c) {",
     "        if false && tab.keys.get(&k) != Some(&c) {",
     C5),
    ("check_program_c5 skips nothing inert check", ENVS,
     "    if tab.nothing.as_ref() != &inert {",
     "    if false && tab.nothing.as_ref() != &inert {",
     C5),
    ("literals skips worklist propagation", ENVS,
     "                    work.push(d);",
     "                    let _ = d;",
     LITERALS),
    ("Tab::reset drops refills between fresh and frozen", ENVS,
     "            refills: self.refills.clone(),",
     "            refills: BTreeMap::new(),",
     QUEUES),
    ("apply_gens drops legacy flocal_env provenance", LEASE,
     "            if g.local_env {\n                envs::mark_legacy_local(st, g.local);\n            }",
     "            if false && g.local_env {\n                envs::mark_legacy_local(st, g.local);\n            }",
     "mir::lease::envs_tests::holder_field_local_env_refused_on_return"),
    ("memberless signature class treated as open bottom", ENVS,
     "                            // A memberless class (or `!t.set`) can never gain members while open; treat it as unknown (`None`) in both phases.\n                            false,",
     "                            t.open,",
     "mir::lease::envs_tests::memberless_signature_class_open_and_frozen_agree"),
    ("literals ignores Event::Expose", ENVS,
     "            Event::Expose { capture, .. } => {\n                if let Some(p) = capture.place().filter(|p| p.is_bare()) {\n                    many_lit.insert(p.local);\n                    many.insert(p.local);\n                }\n            }",
     "            Event::Expose { .. } => {}",
     "mir::lease::envs_tests::literals_invalidates_exposed_local_and_copy_chains"),
    ("literals copy_succ and retain ignore exposed dst", ENVS,
     "        if !one.contains_key(&d) && single(d) && single(p) && !many_lit.contains(&d) && !many_lit.contains(&p) {\n            copy_succ.entry(p).or_default().push(d);\n        }\n    }\n    let mut work: Vec<Local> = one.keys().copied().filter(|&p| single(p) && !many_lit.contains(&p)).collect();\n    while let Some(p) = work.pop() {\n        #[cfg(test)]\n        ENV_LITERAL_OPS.with(|c| c.set(c.get() + 1));\n        let Some(f) = one.get(&p).cloned() else { continue };\n        if let Some(succs) = copy_succ.remove(&p) {\n            for d in succs {\n                #[cfg(test)]\n                ENV_LITERAL_OPS.with(|c| c.set(c.get() + 1));\n                if !one.contains_key(&d) {\n                    many.remove(&d);\n                    one.insert(d, f.clone());\n                    work.push(d);\n                }\n            }\n        }\n    }\n    one.retain(|l, _| !many.contains(l) && !many_lit.contains(l) && body.local(*l).is_some_and(|d| d.kind != LocalKind::Arg));",
     "        if !one.contains_key(&d) && single(d) && single(p) && !many_lit.contains(&p) {\n            copy_succ.entry(p).or_default().push(d);\n        }\n    }\n    let mut work: Vec<Local> = one.keys().copied().filter(|&p| single(p) && !many_lit.contains(&p)).collect();\n    while let Some(p) = work.pop() {\n        #[cfg(test)]\n        ENV_LITERAL_OPS.with(|c| c.set(c.get() + 1));\n        let Some(f) = one.get(&p).cloned() else { continue };\n        if let Some(succs) = copy_succ.remove(&p) {\n            for d in succs {\n                #[cfg(test)]\n                ENV_LITERAL_OPS.with(|c| c.set(c.get() + 1));\n                if !one.contains_key(&d) {\n                    many.remove(&d);\n                    one.insert(d, f.clone());\n                    work.push(d);\n                }\n            }\n        }\n    }\n    one.retain(|l, _| !many.contains(l) && body.local(*l).is_some_and(|d| d.kind != LocalKind::Arg));",
     "mir::lease::envs_tests::literals_invalidates_exposed_local_and_copy_chains"),
]


def run(test):
    env = dict(os.environ, CARGO_TARGET_DIR=str(WORK / "target"), CARGO_BUILD_JOBS="2")
    cmd = ["cargo", "test", "--profile", "ci", "--features", "codegen", "--lib", "--", "--exact", test]
    proc = subprocess.Popen(cmd, cwd=WORK, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
    try:
        stdout, stderr = proc.communicate(timeout=LIMIT)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait()
        return "timeout", ""
    said = re.search(rf"^test {re.escape(test)} \.\.\. (\w+)", stdout, re.M)
    if said:
        return said.group(1), stdout + stderr
    return "no result: " + "\n".join(l for l in stderr.splitlines() if l.startswith("error"))[:300], ""


def main():
    picked = [int(a) for a in sys.argv[1:]] or list(range(1, len(MUTATIONS) + 1))
    WORK.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(["git", "archive", "HEAD"], check=True, cwd=ROOT, capture_output=True).stdout
    subprocess.run(["tar", "-x", "-m", "-C", str(WORK)], input=archive, check=True)
    if (ROOT / "target/ci").exists() and not (WORK / "target/ci").exists():
        (WORK / "target").mkdir(exist_ok=True)
        subprocess.run(["cp", "-a", "--reflink=auto", str(ROOT / "target/ci"), str(WORK / "target/")], check=True)

    ok_all = True
    seen = []
    for n in picked:
        t = MUTATIONS[n - 1][4]
        if t not in seen:
            seen.append(t)
    for t in seen:
        said, _ = run(t)
        ok = said == "ok"
        ok_all &= ok
        print(f"0 {'ok' if ok else 'FAIL'}: baseline {t}: {said}", flush=True)
    if not ok_all:
        sys.exit(1)

    for n in picked:
        name, file, old, new, test = MUTATIONS[n - 1]
        path = WORK / file
        source = path.read_text()
        assert source.count(old) == 1, f"{n}: expected 1 match in {file}, found {source.count(old)}"
        try:
            path.write_text(source.replace(old, new))
            said, out = run(test)
        finally:
            path.write_text(source)
        caught = said == "FAILED"
        ok_all &= caught
        print(f"{n} {'caught' if caught else 'NOT CAUGHT'}: {name}: {said}", flush=True)
    sys.exit(not ok_all)


if __name__ == "__main__":
    main()
