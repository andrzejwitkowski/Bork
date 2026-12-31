#!/usr/bin/env python3
"""mutate_pr4.py [number..]: #573 PR 4 mutations.
- 31-50: migrated from #565 (`docs/mir/data/565/mutations.txt`), preserving original numbering and descriptions.
- 86-105: PR 4 E2D / N12 / D9 A2 (`may_extend`) / D9 B2 (`whole_ret`) / `views()` / `ef_in_t` & `ef_wr_t` mutations.
Runs sequentially in target/mutate_pr4/0 (copied from current worktree, reusing target/ci when present).
A mutant is `caught` only when its named test compiled, ran, and FAILED (never timeout or script error)."""
import os, pathlib, re, signal, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate_pr4/0", 420
ENVS = "src/mir/lease/envs.rs"
LEASE = "src/mir/lease.rs"
CERT = "src/mir/lease/certify.rs"
VF = "src/mir/verify.rs"
ESC = "src/mir/escape.rs"
BUILD = "src/mir/build/expr.rs"
QUERY = "src/ty/query.rs"
LOWER = "src/codegen/llvm/lower.rs"


def runs(*names):
    return ("test", "closure_writes", "every_fixture_runs_clean_in_all_modes", {"CLOSURE_WRITES": ",".join(names)})


def env_test(name):
    return ("test", "closure_captures", name, {})


def lib_test(name):
    return ("lib", "", name, {})


# (id, name, file, old, new, (kind, target, test, env), optional_equiv_reason)
MUTATIONS = [
    # --- #565 PR B migrated mutations (31-50), exact numbering preserved ---
    (31, "a written environment stays in the closure's own region", BUILD,
     "            ArenaTarget::Home(h) if self.holds_captured(*h) => ArenaTarget::Home(*h),\n", "",
     runs("x565_env_i32_churn", "callable")),
    (32, "a written environment takes another variable's home", BUILD,
     "if self.holds_captured(*h) => ArenaTarget::Home(*h),",
     "if self.holds_captured(*h) => ArenaTarget::Home(Local(2)),",
     runs("two_homes")),
    (33, "a captured callable has no home of its own", QUERY,
     "|| self.is_text(id) || self.is_callable(id) ||",
     "|| self.is_text(id) ||",
     runs("callable", "two_homes")),
    (34, "a callable bound some other way has no home", LOWER,
     "            homes.entry(Local(i as u32)).or_insert(l.region);\n", "",
     runs("callable", "cb_nested"),
     "every captured variable is bound by an assignment or is a parameter: the front end refuses to call a callable a `when` arm binds"),
    (35, "any local may be named as a home", VF,
     "                if !captured.contains(l) {",
     "                if false {",
     env_test("the_home_of_a_variable_that_is_not_captured_is_refused")),
    (36, "a literal put into a captured variable is not judged at the store", ENVS,
     "                if self.by_address.contains(&dst.local) {\n                    let h = self.body.local(dst.local).map(|d| {\n                        Key::At(if d.kind == LocalKind::Arg { Own::SlotHome(dst.local) } else { self.eff(d.region) })\n                    });\n                    self.env_kept(st, &e, h, &|| \"write of an exposed variable\".into(), rep, at);\n                }",
     "                let _ = &self.by_address;",
     env_test("an_overwritten_store_into_a_captured_variable_is_still_refused_at_the_store")),
    (37, "what a captured variable is left with is not judged", ENVS,
     "                    if d.kind == LocalKind::Arg && self.is_captured_param(l) && self.is_fun(d.ty) {\n                        if let Some(e) = st.envs.get(&l).map(|e| (**e).clone()) {\n                            self.env_kept(st, &e, Some(Key::At(Own::SlotHome(l))), &|| format!(\"left in captured _{i}\"), rep, None);\n                        }\n                    }",
     "                    let _ = l;",
     env_test("the_home_of_another_captured_variable_is_refused")),
    (38, "a field of an object in the home takes any environment", ENVS,
     "            let h = self.holder(st, dst.local, region);\n            self.env_kept(st, &e, h, &|| \"field store\".into(), rep, at);",
     "            let _ = (region, &e);",
     env_test("a_literal_stored_straight_into_a_field_has_to_be_in_the_objects_home")),
    (39, "a closure without captures needs a home too", ENVS,
     "                if captures.is_empty() {\n                    return to(st, dst, Envs::default(), rep);\n                }",
     "                if false && captures.is_empty() {\n                    return to(st, dst, Envs::default(), rep);\n                }",
     env_test("a_literal_stored_straight_into_a_field_has_to_be_in_the_objects_home")),
    (40, "the literal and the body disagree on which captures carry a home", LOWER,
     "                        if cx.tcx.is_homed(ty) {",
     "                        if cx.tcx.is_homed(ty) && !cx.tcx.is_callable(ty) {",
     runs("callable", "mixed_homes")),
    (41, "a literal is not followed through copies", ENVS,
     "            StmtKind::Assign(dst, Rvalue::Use(op)) if fun(dst) => {\n                let e = self.env_op(st, op, region);\n                to(st, dst, e, rep)\n            }",
     "            StmtKind::Assign(dst, Rvalue::Use(op)) if fun(dst) => {\n                let _ = op;\n                to(st, dst, Envs::default(), rep)\n            }",
     env_test("an_environment_handed_on_through_temporaries_is_judged_where_it_arrives")),
    (42, "a copied object loses its home", LEASE,
     "                    st.homed.get(&x.local).copied().map(|h| (dst.local, h))",
     "                    None::<(Local, Local)>",
     env_test("a_moved_or_copied_object_keeps_its_home")),
    (43, "where paths meet, the first one's homes are kept", LEASE,
     "        homed: if a.homed.is_empty() || b.homed.is_empty() { BTreeMap::new() } else { agree(&a.homed, &b.homed) },",
     "        homed: a.homed.clone(),",
     env_test("an_object_with_two_possible_homes_takes_no_environment_with_captures")),
    (44, "a block already reached is not walked again", CERT,
     "            match w.at.entry(n) {",
     "            if w.at.contains_key(&n) { continue; }\n            match w.at.entry(n) {",
     env_test("a_home_that_comes_round_a_loop_is_kept")),
    (45, "the fast path skips the rule for a body that captures nothing", VF,
     "        let args = body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).map(|(i, _)| Local(i as u32));\n        let captured: BTreeSet<Local> = args.zip(&body.env_modes).filter(|(_, m)| **m != crate::hir::CaptureMode::ByValue).map(|(l, _)| l).collect();",
     "        let args = body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).map(|(i, _)| Local(i as u32));\n        let captured: BTreeSet<Local> = args.zip(&body.env_modes).filter(|(_, m)| **m != crate::hir::CaptureMode::ByValue).map(|(l, _)| l).collect();\n        if captured.is_empty() { return; }",
     env_test("the_home_of_a_variable_that_is_not_captured_is_refused")),
    (46, "a later value does not replace the earlier one", LEASE,
     "            let e = if env_on { self.env_stmt(st, s, si, rep) } else { None };\n            self.stmt(st, s, self.site_base[bi] + si as u32, si, rep);\n            if let Some((l, e)) = e {\n                st.envs.insert(l, std::rc::Rc::new(e));\n            }",
     "            let e = if env_on { self.env_stmt(st, s, si, rep) } else { None };\n            let prev = e.as_ref().and_then(|(l, _)| st.envs.get(l).filter(|x| x.keys().next().is_some()).cloned());\n            self.stmt(st, s, self.site_base[bi] + si as u32, si, rep);\n            if let Some((l, e)) = e {\n                st.envs.insert(l, prev.unwrap_or_else(|| std::rc::Rc::new(e)));\n            }",
     env_test("overwriting_a_local_env_with_a_captureless_closure_clears_the_old_env")),
    (47, "the arena of the object itself is refused for its field", ENVS,
     "        match self.ident(&ArenaTarget::ObjectArena(l), region, st) {\n            Ident::Cur(o) => Some(Key::At(o)),",
     "        match self.ident(&ArenaTarget::ObjectArena(l), region, st) {\n            Ident::Cur(_) => None,",
     runs("pr1_union_ok")),
    (48, "the arena of an object outlives the object's name", LEASE,
     "        st.f.remove(&l);\n        st.placed.remove(&l);\n        st.oid.remove(&l);\n        st.fv.remove(&l);\n        if !st.homed.is_empty() {\n            st.homed.remove(&l);",
     "        st.placed.remove(&l);\n        st.oid.remove(&l);\n        st.fv.remove(&l);\n        if false && !st.homed.is_empty() {\n            st.homed.remove(&l);",
     env_test("the_objects_own_arena_is_that_of_the_object_named_when_the_literal_is_made")),
    (49, "a home reads as outliving every region to the front end", ESC,
     "                ArenaTarget::Home(h) => {\n                    out.insert((depth_of(stack, self.cx.body.locals[h.0 as usize].region), in_loop));\n                }\n",
     "                ArenaTarget::Home(_) => {}\n",
     env_test("an_environment_moved_into_an_object_is_still_refused_by_the_front_end")),
    (50, "a borrowed object loses its home", ENVS,
     "                if let Some(meta) = &self.env_meta {\n                    if let Some(&s) = meta.views.get(&l) {\n                        return self.holder(st, s, region);\n                    }\n                }",
     "                let _ = &self.env_meta;",
     env_test("a_borrowed_object_keeps_its_home")),

    # --- PR 4 core / A2 / B2 / views / ef_in_t & ef_wr_t mutations (86-105) ---
    (86, "env_outlives treats Key::Old as outliving everything", ENVS,
     "        if matches!(a, Key::Dead | Key::Old) {\n            return false;\n        }",
     "        if matches!(a, Key::Dead) {\n            return false;\n        }\n        if a == Key::Old {\n            return true;\n        }",
     lib_test("mir::lease::envs_tests::d9_b2_whole_ret_c5_active_contract_and_monotonicity")),
    (87, "env_outlives treats Key::Of as outliving everything", ENVS,
     "            Key::Of(_) => false,",
     "            Key::Of(_) => true,",
     lib_test("mir::lease::envs_tests::d9_a2_may_extend_and_borrow_views_in_production")),
    (88, "env_outlives accepts incomparable Dyn arenas", ENVS,
     "                self.scoped_parent(oa).is_some_and(|q| match own_b {",
     "                if matches!(own_b, Some(Own::Dyn(_))) { return true; }\n                self.scoped_parent(oa).is_some_and(|q| match own_b {",
     lib_test("mir::lease::envs_tests::d9_a2_may_extend_and_borrow_views_in_production")),
    (89, "env_used stops rejecting Key::Dead", ENVS,
     "        if self.judged() && e.keys().any(|k| k == Key::Dead) {",
     "        if false && self.judged() && e.keys().any(|k| k == Key::Dead) {",
     lib_test("mir::lease::envs_tests::envs_transfer_and_judgment_invariants")),
    (90, "RegionExit stops killing st.envs keys", ENVS,
     "                for (l, k) in hit {\n                    if let Some(e) = st.envs.get_mut(&l) {",
     "                for (l, k) in Vec::<(Local, Key)>::new() {\n                    if let Some(e) = st.envs.get_mut(&l) {",
     env_test("edited_mir_env_lifetime_judgments")),
    (91, "emit_env_err stops emitting VerifyKind::EnvLifetime", ENVS,
     "        self.push_env_err(si, msg, note);",
     "        let _ = (si, msg, note);",
     lib_test("mir::lease::envs_tests::pr4_activates_env_lifetime_and_size_budget")),
    (92, "Envs::pin skipped on refilling closure", ENVS,
     "        if self.refills || self.stays.iter().any(|k| is_rest(*k)) {",
     "        if false && (self.refills || self.stays.iter().any(|k| is_rest(*k))) {",
     lib_test("mir::lease::envs_tests::d9_b2_whole_ret_and_family_c_in_production")),
    (93, "A2 skips env_outlives(source, fixed_root_region)", ENVS,
     "                            if self.env_outlives(st, k, Key::At(self.eff(fixed_r))) {\n                                continue;\n                            }",
     "                            let _ = fixed_r;\n                            continue;",
     lib_test("mir::lease::envs_tests::d9_a2_may_extend_and_borrow_views_in_production")),
    (94, "A2 unextendable_roots ignores callee may_extend", ENVS,
     "                            if ext.as_ref().is_none_or(|s| s.contains(&i)) {\n                                taint_local(p.local, &owners, &mut tainted);\n                            }",
     "                            let _ = (p, &ext);",
     lib_test("mir::lease::envs_tests::d9_a2_may_extend_and_borrow_views_in_production")),
    (95, "A2 callee_may_extend_ev treats memberless closure class as non-extending", ENVS,
     "            if !has_member {\n                return None;\n            }",
     "            if !has_member {\n                return Some(BTreeSet::new());\n            }",
     lib_test("mir::lease::envs_tests::d9_a2_may_extend_c5_recursion_rollback_and_monotonicity")),
    (96, "C5 check_body_c5 skips may_extend_covers", ENVS,
     "    if !exp.may_extend_covers(&got) {",
     "    if false && !exp.may_extend_covers(&got) {",
     lib_test("mir::lease::envs_tests::d9_a2_may_extend_c5_recursion_rollback_and_monotonicity")),
    (97, "B2 enum_holds_ref stops excluding plain enums", ENVS,
     "fn enum_holds_ref(body: &Body, tcx: &TyCtx, ty: TyId) -> bool {\n    crate::mono::enum_holds_ref_by(tcx, ty, &|name, f| {",
     "fn enum_holds_ref(body: &Body, tcx: &TyCtx, ty: TyId) -> bool {\n    if crate::mono::enum_instance_name(tcx, ty).is_some() { return true; }\n    crate::mono::enum_holds_ref_by(tcx, ty, &|name, f| {",
     lib_test("mir::lease::envs_tests::d9_b2_whole_ret_c5_active_contract_and_monotonicity")),
    (98, "B2 body_returns_whole skips nested outlives check", ENVS,
     "                        && outlives(&src_ar, &dst_ar, &st.roots)",
     "                        && true",
     lib_test("mir::lease::envs_tests::d9_b2_whole_ret_and_family_c_in_production")),
    (99, "B2 body_returns_whole allows Ar::Sink on is_rootable", ENVS,
     "                StmtKind::Alloc { dst, arena, kind } if dst.is_bare() => {\n                    let a = resolve_ar(arena, s.region, &st.ar);\n                    let is_rootable = matches!(a, Ar::Dyn(_));",
     "                StmtKind::Alloc { dst, arena, kind } if dst.is_bare() => {\n                    let a = resolve_ar(arena, s.region, &st.ar);\n                    let is_rootable = matches!(a, Ar::Dyn(_) | Ar::Sink);",
     lib_test("mir::lease::envs_tests::d9_b2_whole_ret_c5_active_contract_and_monotonicity")),
    (100, "B2 result_of promotes Sink even with Key::Old", ENVS,
     "        let promote_sink = whole_ret && !res.stays.contains(&Key::Old);",
     "        let promote_sink = whole_ret;",
     lib_test("mir::lease::envs_tests::d9_b2_whole_ret_c5_active_contract_and_monotonicity")),
    (101, "C5 check_program_c5 skips whole_rets check", ENVS,
     "    if tab.whole_rets != expected_whole_rets {",
     "    if false && tab.whole_rets != expected_whole_rets {",
     lib_test("mir::lease::envs_tests::d9_b2_whole_ret_c5_active_contract_and_monotonicity")),
    (102, "views() stops checking defs[src] <= 1", ENVS,
     "                    && defs[src.local.0 as usize] <= 1",
     "                    && true",
     lib_test("mir::lease::envs_tests::d9_a2_may_extend_and_borrow_views_in_production")),
    (103, "escape.rs stops excluding nullable Option from direct enum-slot deferral", ESC,
     "                        && !body.local(p.local).is_some_and(|l| tcx.is_nullable(l.ty)) =>",
     "                        =>",
     lib_test("mir::escape::tests::copied_payload_requires_copy_into_same_owner_and_clean_lifetime")),
    (104, "escape.rs skips owner check on direct enum-slot deferral", ESC,
     "                    if d.local == st.cands[id].owner && st.cands[id].alive {",
     "                    if st.cands[id].alive {",
     lib_test("mir::escape::tests::copied_payload_requires_copy_into_same_owner_and_clean_lifetime")),
    (105, "views() stops checking ByAddress exposure", ENVS,
     "                    && !unsafe_src[src.local.0 as usize] =>",
     "                    =>",
     lib_test("mir::lease::envs_tests::d9_a2_may_extend_and_borrow_views_in_production")),
    # --- PR 4 review hardening mutations (106-113) ---
    (106, "B2 body_returns_whole stops meeting roots at CFG join", ENVS,
     "        changed |= meet_map(&mut dst.roots, &src.roots);",
     "        let _ = &src.roots;",
     lib_test("mir::lease::envs_tests::pr4_review_whole_ret_cfg_alias_call_and_invalidation")),
    (107, "B2 body_returns_whole skips taint_all on failed projected store (alias leak)", ENVS,
     "                        // Invalidate all currently-whole locals so mutations via aliases cannot leave stale facts.\n                        taint_all(&mut st);",
     "                        st.wh.clear(dst.local); st.bad.set(dst.local);",
     lib_test("mir::lease::envs_tests::pr4_review_whole_ret_cfg_alias_call_and_invalidation")),
    (108, "B2 body_returns_whole skips taint_all on Call with non-plain/ref arg", ENVS,
     "                if may_mutate {\n                    taint_all(&mut st);\n                }",
     "                let _ = may_mutate;",
     lib_test("mir::lease::envs_tests::pr4_review_whole_ret_cfg_alias_call_and_invalidation")),
    (109, "B2 body_returns_whole skips RegionExit/RegionReset invalidation", ENVS,
     "                StmtKind::RegionExit(r) | StmtKind::RegionReset { region: r, .. } => {\n                    invalidate_dyns(&mut st, [Ar::Lex(*r)], None);\n                }",
     "                StmtKind::RegionExit(_) | StmtKind::RegionReset { .. } => {}",
     lib_test("mir::lease::envs_tests::pr4_review_whole_ret_cfg_alias_call_and_invalidation")),
    (110, "A2 body_param_may_extend ignores Invoke.hidden ObjectArena/Home", ENVS,
     "                    for h in hidden {\n                        if let Some(src) = arena_owner_local(h) {\n                            mark(src, alias, out, grew);",
     "                    for h in hidden {\n                        let _ = h;\n                        if false {\n                            let src = Local(0);\n                            mark(src, alias, out, grew);",
     lib_test("mir::lease::envs_tests::pr4_review_may_extend_hidden_slotview_and_unext_checks")),
    (111, "A2 body_param_may_extend ignores SlotView/SlotViewRw alias", ENVS,
     "                            IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw => {\n                                if let (Slot::Place(dst), Some(p)) = (to, ops.get(1).and_then(Operand::place)) {",
     "                            IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw => {\n                                let _ = (to, &ops);\n                                if false { let (dst, p): (&Place, &Place) = unreachable!();",
     lib_test("mir::lease::envs_tests::pr4_review_may_extend_hidden_slotview_and_unext_checks")),
    (112, "A2 unextendable_roots skips RegionReset check on fixed_r", ENVS,
     "        if reset_regions.contains(&fixed_r) {\n            continue;\n        }",
     "        let _ = &reset_regions;",
     lib_test("mir::lease::envs_tests::pr4_review_may_extend_hidden_slotview_and_unext_checks")),
    (113, "B2 compute_whole_rets skips enqueueing callers_of on growth", ENVS,
     "                    if !whole.contains(caller) && in_queue.insert(caller) {\n                        queue.push_back(caller);\n                    }",
     "                    let _ = caller;",
     lib_test("mir::lease::envs_tests::pr4_review_whole_ret_cfg_alias_call_and_invalidation")),
    (114, "A2 body_param_may_extend skips env_owner poisoning on overwrite", ENVS,
     "                                let own_env = p.is_bare()\n                                    && matches!(env_owner.get(&p.local), Some(EnvOwn::One(own)) if *own == dst.local)\n                                    && !exposed[dst.local.0 as usize]\n                                    && !exposed[p.local.0 as usize]\n                                    && defs[dst.local.0 as usize] <= max_defs;",
     "                                let own_env = p.is_bare()\n                                    && env_owner.get(&p.local).is_some();",
     lib_test("mir::lease::envs_tests::pr4_review_may_extend_hidden_slotview_and_unext_checks")),
    (115, "B2 fast-path skips invalidate_dyns on ArenaCreateDynamic recreate", ENVS,
     "                    if st.may_have_dyn(*dst) {",
     "                    if false && st.may_have_dyn(*dst) {",
     lib_test("mir::lease::envs_tests::pr4_b2_first_create_fast_path")),
    (116, "B2 fast-path drops seen_dyn OR at CFG join", ENVS,
     "        changed |= dst.seen_dyn.or_with(&src.seen_dyn);",
     "        let _ = &src.seen_dyn;",
     lib_test("mir::lease::envs_tests::pr4_b2_first_create_fast_path")),
    (117, "B2 fast-path omits seen_dyn mark in resolve_ar Fresh", ENVS,
     "                seen_dyn.set(l);\n                Ar::Dyn(l)",
     "                Ar::Dyn(l)",
     lib_test("mir::lease::envs_tests::pr4_b2_first_create_fast_path")),
]


def kill_group(proc):
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        proc.wait(timeout=5)
        return
    except subprocess.TimeoutExpired:
        pass
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait()


def run(kind, target, test, extra_env):
    env = dict(os.environ, CARGO_TARGET_DIR=str(WORK / "target"), CARGO_BUILD_JOBS="2", **extra_env)
    cmd = ["cargo", "test", "--features", "codegen"]
    cmd += ["--lib", "--", "--exact", test] if kind == "lib" else ["--test", target, "--", "--exact", test]
    proc = subprocess.Popen(cmd, cwd=WORK, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
    try:
        out, err = proc.communicate(timeout=LIMIT)
    except subprocess.TimeoutExpired:
        kill_group(proc)
        return "timeout", ""
    said = re.search(rf"^test {re.escape(test)} \.\.\. (\w+)", out, re.M)
    if said:
        return said.group(1), out + err
    return "no result: " + "\n".join(l for l in err.splitlines() if l.startswith("error"))[:300], ""


def sync_tree(src, dst):
    """Unconditionally mirror src into dst by comparing bytes (updates mtime on content change, removes deleted files)."""
    if src.is_file():
        data = src.read_bytes()
        if not dst.exists() or dst.read_bytes() != data:
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_bytes(data)
        return
    dst.mkdir(parents=True, exist_ok=True)
    src_entries = {p.name: p for p in src.iterdir()}
    for existing in list(dst.iterdir()):
        if existing.name not in src_entries:
            if existing.is_dir():
                import shutil
                shutil.rmtree(existing)
            else:
                existing.unlink()
    for name, child in src_entries.items():
        sync_tree(child, dst / name)


def main():
    valid_ids = {m[0] for m in MUTATIONS}
    picked = set()
    for a in sys.argv[1:]:
        try:
            n = int(a)
        except ValueError:
            print(f"error: invalid mutation id {a!r}", file=sys.stderr)
            sys.exit(2)
        if n not in valid_ids:
            print(f"error: unknown mutation id {n} (valid: {sorted(valid_ids)})", file=sys.stderr)
            sys.exit(2)
        picked.add(n)
    chosen = [m for m in MUTATIONS if not picked or m[0] in picked]
    WORK.mkdir(parents=True, exist_ok=True)
    for name in ["Cargo.toml", "Cargo.lock", "build.rs", "build", "crates", "src", "tests", "programs", "docs"]:
        src = ROOT / name
        if src.exists():
            sync_tree(src, WORK / name)

    ok_all = True
    seen = set()
    for _, _, _, _, _, spec, *_ in chosen:
        key = (spec[0], spec[1], spec[2], tuple(sorted(spec[3].items())))
        if key not in seen:
            seen.add(key)
            said, _ = run(*spec)
            ok = said == "ok"
            ok_all &= ok
            print(f"0 {'ok' if ok else 'FAIL'}: baseline {spec[2]}: {said}", flush=True)
    if not ok_all:
        sys.exit(1)

    counts = {}
    for mid, name, file, old, new, spec, *equiv in chosen:
        path = WORK / file
        source = path.read_text()
        if source.count(old) != 1:
            print(f"{mid} BAD PATTERN ({source.count(old)}): {name} in {file}", flush=True)
            counts["BAD"] = counts.get("BAD", 0) + 1
            ok_all = False
            continue
        try:
            path.write_text(source.replace(old, new))
            said, _ = run(*spec)
        finally:
            path.write_text(source)
        if said == "FAILED":
            tag = "caught"
        elif said == "ok" and equiv:
            tag = "equivalent"
        else:
            tag = "NOT CAUGHT"
            ok_all = False
        counts[tag] = counts.get(tag, 0) + 1
        extra = f" ({equiv[0]})" if equiv and tag == "equivalent" else ""
        print(f"{mid} {tag}: {name}: {said}{extra}", flush=True)
    print(f"SUMMARY ({len(chosen)}): {counts}", flush=True)
    sys.exit(not ok_all)


if __name__ == "__main__":
    main()
