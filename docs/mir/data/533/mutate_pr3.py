"""mutate_pr3.py [number..]: #533, PR 3. Each mutation breaks one rule and has to turn the named test FAILED.
Run in the root of a worktree whose tracked files are committed, under `scripts/guarded.sh`:
`LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu scripts/guarded.sh python3 docs/mir/data/533/mutate_pr3.py`.
Runs sequentially in `target/mutate_pr3/0` with `CARGO_BUILD_JOBS=2` (stays well under 6 GiB).
Preserves the #612 fix (`tar -x -m` and `(ROOT / "target/ci").exists()` cache reuse guard).
Caught: the named test ran and failed. Compile error, timeout, pass, or missing result is a failure of this script."""
import os, pathlib, re, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate_pr3", 420
ADDR = "src/mir/lease/addressed.rs"
CALLS = "src/mir/lease/calls.rs"
CERT = "src/mir/lease/certify.rs"
LEASE = "src/mir/lease.rs"

LIB = lambda t: ("--lib", None, t)
ITEST = lambda n, t: ("--test", n, t)

WEAKER = LIB("mir::lease::addressed_tests::a_weaker_root_of_the_same_target_reaches_what_a_closure_copies_it_to")
GROW_END = LIB("mir::lease::addressed_tests::grow_always_adds_unknown_end_even_without_growth")
OLD_JOIN = LIB("mir::lease::addressed_tests::an_old_instance_mark_crosses_a_join")
LEX_LIM = LIB("mir::lease::addressed_tests::nine_lexical_targets_are_all_kept_and_scoped_witnesses_cap_at_eight")
MANY = LIB("mir::lease::addressed_tests::pv_many_claims_survive_open_grow_join_and_normalize")
NO_GROW = LIB("mir::lease::addressed_tests::an_edge_is_judged_when_nothing_grows")
WRITES_ALG = LIB("mir::lease::addressed_tests::writes_algebra_covers_every_join_and_covers_cell")
WRITES_DIST = LIB("mir::lease::addressed_tests::writes_distinguishes_absent_contract_never_none_branch_and_partial_unknown")
FRESH = LIB("mir::lease::addressed_tests::ret_origin_fresh_is_never_trusted_as_fresh_free")
C3_C4 = LIB("mir::lease::addressed_tests::c3_and_c4_reject_broken_solver_and_c4_uses_independent_edges")
C5_RB = LIB("mir::lease::addressed_tests::c5_rejects_bad_closure_writes_and_rollback_discards_dependent_facts")
ADAP_END = LIB("mir::lease::addressed_tests::adaptive_escape_reported_in_verify_executable_with")
SLOT_HOME = LIB("mir::lease::addressed_tests::slot_home_is_distinct_from_param_and_body_region_across_all_consumers")
JOIN_OBL = ITEST("r3_addressed", "join_carries_an_obligation_into_a_block_without_writes")
DIR_B = ITEST("r3_addressed", "direction_b_creator_writes_scoped_ref_after_closure_creation_is_refused")
REF_TO_CB = ITEST("r3_addressed", "ref_to_callable_edge_passes_c4")
MIXED_EDGE = LIB("mir::lease::addressed_tests::check_edge_handles_mixed_ref_and_callable_domains")

PHASE_C_WR = LIB("mir::lease::addressed_tests::phase_c_uncovered_writes_sets_all_verified_false_and_can_reuse_cannot_skip_it")
CALLABLE = LIB("mir::lease::addressed_tests::replacing_callable_invalidates_stale_closure_facts_even_with_same_caps")
MUTATIONS = [
    ("grow and fact_leq ignore pv pairs", ADDR,
     "let pairs_grew = !assigned || new_pairs != cur_pairs;",
     "let pairs_grew = false;",
     WEAKER),
    ("fact_leq ignores pv pairs", ADDR,
     "self.tg_leq(&a.tg, &b.tg) && old_ok && pairs_leq(&a.pairs, &b.pairs)",
     "self.tg_leq(&a.tg, &b.tg) && old_ok",
     WEAKER),
    ("grow skips unknown_end when nothing grew", ADDR,
     "// Always record unknown carrier obligation, even when targets/old/pairs did not grow.\n                st.carrier.entry(v).or_default().extend(unknown_end());\n                count!(addr_grow, usize::from(grew));",
     "// Always record unknown carrier obligation, even when targets/old/pairs did not grow.\n                if grew { st.carrier.entry(v).or_default().extend(unknown_end()); }\n                count!(addr_grow, usize::from(grew));",
     GROW_END),
    ("add_facts drops ref_old flag", ADDR,
     "for &d in from_old {\n            if into.contains(&Own::Dyn(d)) {\n                grew |= old.insert(d);\n            }\n        }",
     "// mutated",
     OLD_JOIN),
    ("join skips close on open/closed mismatch", ADDR,
     "if a.addr_open != b.addr_open {",
     "if false && a.addr_open != b.addr_open {",
     JOIN_OBL),
    ("close seeds from open instead of closed", ADDR,
     "let (closed, open) = if b.addr_open { (a, b) } else { (b, a) };",
     "let (closed, open) = if b.addr_open { (b, a) } else { (a, b) };",
     WEAKER),
    ("join drops one-sided ref_old", ADDR,
     "if let Some(old) = side.ref_old.get(&l) {\n                            st.ref_old.insert(l, old.clone());\n                        } else {\n                            st.ref_old.remove(&l);\n                        }",
     "st.ref_old.remove(&l);",
     OLD_JOIN),
    ("add_target caps Lex at MAX_ADDR", ADDR,
     "if matches!(o, Own::Lex(_)) {\n            let grew = tg.insert(o);\n            count_lex_max(tg);\n            return grew;\n        }",
     "if matches!(o, Own::Lex(_)) {\n            if tg.iter().filter(|x| matches!(x, Own::Lex(_))).count() >= MAX_ADDR { return false; }\n            let grew = tg.insert(o);\n            count_lex_max(tg);\n            return grew;\n        }",
     LEX_LIM),
    ("add_target drops scoped obligation instead of keeping witnesses", ADDR,
     "return if count < MAX_ADDR { tg.insert(o) } else { tg.insert(Own::AnyScoped) };",
     "return tg.insert(Own::AnyScoped);",
     LEX_LIM),
    ("fact_leq treats partial scoped + U as full", ADDR,
     "let sc_full = has_u && b.iter().filter(|x| self.is_scoped(**x)).count() >= MAX_ADDR;",
     "let sc_full = has_u && b.iter().any(|x| self.is_scoped(*x));",
     LEX_LIM),
    ("normalize_pv_for drops Pv::Many", ADDR,
     "Pv::Many { claims } => Pv::Many { claims },",
     "Pv::Many { claims } => Pv::one(Alt { pairs: None, obs: BTreeSet::new(), poison: claims }),",
     MANY),
    ("raise records only when grow returns true", ADDR,
     "self.cur.borrow_mut().raises.push((v, x.clone()));\n        #[cfg(test)]\n        if super::certify::active_fault().drop_addr_grow {\n            return;\n        }\n        if self.addressed.grow(st, v, x) {\n            self.addressed.close(st, vec![v]);\n        }",
     "#[cfg(test)]\n        if super::certify::active_fault().drop_addr_grow {\n            return;\n        }\n        if self.addressed.grow(st, v, x) {\n            self.cur.borrow_mut().raises.push((v, x.clone()));\n            self.addressed.close(st, vec![v]);\n        }",
     NO_GROW),
    ("Direction B addr_reached omitted", ADDR,
     "pub(super) fn addr_reached(&self, st: &S, closure: Local) -> (Tg, bool) {\n        let (mut out, mut opaque) = (Tg::new(), false);",
     "pub(super) fn addr_reached(&self, st: &S, closure: Local) -> (Tg, bool) {\n        let _ = (st, closure); return (Tg::new(), false);\n        #[allow(unreachable_code)]\n        let (mut out, mut opaque) = (Tg::new(), false);",
     DIR_B),
    ("absent closure_writes contract treated as Never", ADDR,
     "None | Some(Some(CaptureWrite::Unknown | CaptureWrite::InHome)) => {\n                        self.raise(st, l, &WriteVal::unknown());\n                    }",
     "None => {}\n                    Some(Some(CaptureWrite::Unknown | CaptureWrite::InHome)) => {\n                        self.raise(st, l, &WriteVal::unknown());\n                    }",
     WRITES_DIST),
    ("Targets(empty) treated as Never", ADDR,
     "Some(Some(CaptureWrite::Targets(from))) if from.is_empty() => {\n                        self.raise(st, l, &WriteVal::none());\n                    }",
     "Some(Some(CaptureWrite::Targets(from))) if from.is_empty() => {}",
     WRITES_DIST),
    ("InHome joined with Targets(empty) returns InHome", CALLS,
     "(CaptureWrite::InHome, CaptureWrite::InHome) => CaptureWrite::InHome,",
     "(CaptureWrite::InHome, CaptureWrite::InHome) | (CaptureWrite::InHome, CaptureWrite::Targets(_)) | (CaptureWrite::Targets(_), CaptureWrite::InHome) => CaptureWrite::InHome,",
     WRITES_ALG),
    ("certify skips C3 check", CERT,
     "if !cx.addressed.fact_of(&st, v).is_some_and(|dst| cx.addressed.fact_leq(&raw, &dst)) {",
     "if false && !cx.addressed.fact_of(&st, v).is_some_and(|dst| cx.addressed.fact_leq(&raw, &dst)) {",
     C3_C4),
    ("certify skips entry C4 check", CERT,
     "Err(()) => return Err(err(Rule::C4, b, None, format!(\"edge _{} -> _{} is not closed at block entry\", a.0, v.0))),",
     "Err(()) => {}",
     WEAKER),
    ("certify skips exit C4 check", CERT,
     "Err(()) => return Err(err(Rule::C4, b, None, format!(\"edge _{} -> _{} is not closed at block exit\", a.0, v.0))),",
     "Err(()) => {}",
     C3_C4),
    ("certify skips judge on entry edges", CERT,
     "Ok(true) => cx.judge_edge(x, a, v, &mut escapes, &mut adaptive, &mut entry_writes),",
     "Ok(true) => {}",
     C3_C4),
    ("certify skips adaptive end check", CERT,
     "if any_adap_open {",
     "if false && any_adap_open {",
     ADAP_END),
    ("check_body_c5 skips closure_writes", CERT,
     "if !is_closure || !calls::covers(exp, &writes) {",
     "if false && (!is_closure || !calls::covers(exp, &writes)) {",
     C5_RB),
    ("rollback skips closure_writes condition", LEASE,
     "let premises = !contained_fields.is_empty() || !ret_in_sink.is_empty() || !closure_writes.is_empty() || effect_only.closures_keep;",
     "let premises = !contained_fields.is_empty() || !ret_in_sink.is_empty();",
     C5_RB),
    ("rollback keeps closure_writes", LEASE,
     "let empty_writes = BTreeMap::new();\n            return Ok((build_final_summaries(&sccs, &unique, &closure_bodies, tcx, &effect_only, &empty_fields, &empty_sink, &empty_writes, None)?.0, None));",
     "return Ok((build_final_summaries(&sccs, &unique, &closure_bodies, tcx, &effect_only, &empty_fields, &empty_sink, &closure_writes, None)?.0, None));",
     C5_RB),
    ("can_reuse skips makes_a_writer", LEASE,
     "&& !addressed::makes_a_writer(body, tcx, cur_sums)",
     "&& true",
     WRITES_DIST),
    ("SlotHome returned as Own::Param", LEASE,
     "Ident::Cur(Own::SlotHome(*l))",
     "Ident::Cur(Own::Param(*l))",
     SLOT_HOME),
    ("SlotHome returned as body region", LEASE,
     "if self.is_captured_param(*l) {\n                    Ident::Cur(Own::SlotHome(*l))\n                }",
     "if false && self.is_captured_param(*l) {\n                    Ident::Cur(Own::SlotHome(*l))\n                }",
     SLOT_HOME),
    ("ident skips callable in is_homed", LEASE,
     "ArenaTarget::Home(l) if self.body.local(*l).is_some_and(|d| self.tcx.is_homed(d.ty)) => {",
     "ArenaTarget::Home(l) if self.body.local(*l).is_some_and(|d| self.tcx.is_managed_ref(d.ty) || self.tcx.is_text(d.ty) || self.tcx.plain_array_elem(d.ty).is_some()) => {",
     SLOT_HOME),
    ("ident skips InPlace in is_captured_param", LEASE,
     "self.body.env_modes[i] != crate::hir::CaptureMode::ByValue",
     "self.body.env_modes[i] == crate::hir::CaptureMode::ByAddress",
     SLOT_HOME),
    ("TermKind::Call allows SlotHome into f", LEASE,
     "if !matches!(only, Own::SlotHome(_)) {",
     "if true {",
     SLOT_HOME),
    ("ArenaOf allows SlotHome into f", LEASE,
     "IntrinsicOp::ArenaOf => own = dest_own,",
     "IntrinsicOp::ArenaOf => own = dest,",
     SLOT_HOME),
    ("BufGrow/SegGrow allows SlotHome into Gen.own", LEASE,
     "(own, buf) = (dest_own, Some(BufOp::Alloc(BufKey::Site(site))));",
     "(own, buf) = (dest, Some(BufOp::Alloc(BufKey::Site(site))));",
     SLOT_HOME),
    ("Phase C skips closure_writes coverage check", LEASE,
     "let writes_uncovered = is_closure && !writes_ok(&sums, name, &writes);",
     "let writes_uncovered = false;",
     PHASE_C_WR),
    ("Held::Callable grow skips invalidating stale closure facts", ADDR,
     "grew |= invalidate_callable(st, v);",
     "// mutated",
     CALLABLE),
    ("addr_defined skips invalidating callable on weak update", ADDR,
     "if !tg.is_empty() {\n                            st.caps.insert(l, tg);\n                        }\n                        invalidate_callable(st, l);",
     "if !tg.is_empty() {\n                            st.caps.insert(l, tg);\n                        }",
     CALLABLE),
    ("RetOrigin::Fresh trusted as FreshFree in ref_target_of", LEASE,
     "Own::Dyn(n) if self.unscoped.contains(&n) && st.carrier.get(&self.body.ret).is_some_and(|c| *c == ends::arena(Own::Sink)) => Some(RefTarget::FreshFree),",
     "Own::Dyn(n) if self.unscoped.contains(&n) && st.carrier.get(&self.body.ret).is_some_and(|c| *c == ends::arena(Own::Sink)) => Some(RefTarget::FreshFree),\n            Own::AnyScoped if self.body.blocks.iter().filter_map(|b| b.term.as_ref()).any(|t| matches!(t.kind, TermKind::Call { ret_origin: RetOrigin::Fresh, .. })) => Some(RefTarget::FreshFree),",
     FRESH),
    ("Ref -> Callable check_edge looks up st.refs instead of st.caps", ADDR,
     "(Held::Ref, Held::Callable) => {\n                let Some(a_tg) = st.refs.get(&a) else { return Ok(false) };\n                if self.caps_cover(st, a_tg, a_tg.contains(&Own::AnyScoped), v) { Ok(true) } else { Err(()) }\n            }",
     "(Held::Ref, Held::Callable) => {\n                let Some(a_tg) = st.refs.get(&a) else { return Ok(false) };\n                if st.refs.contains_key(&v) { Ok(true) } else { Err(()) }\n            }",
     REF_TO_CB),
    ("Ref -> Callable check_edge skipped", ADDR,
     "if self.caps_cover(st, a_tg, a_tg.contains(&Own::AnyScoped), v) { Ok(true) } else { Err(()) }",
     "let _ = (a_tg, v); Ok(true)",
     MIXED_EDGE),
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
