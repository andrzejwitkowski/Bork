//! Tests for #573 PR 2: `Envs` algebra, transfer, `EnvContract`, C5, rollback, queue determinism,
//! fresh-vs-frozen soundness, monotonicity, and test-only E2D judgments (no production verdict changes).

use std::collections::{BTreeMap, BTreeSet};

use super::certify::{self, order_guard, rollbacks, rollbacks_reset, QueueOrder};
use super::envs::{self, E2dGuard, EnvContract, Envs, From as EFrom, Into as EInto, Key, Tab};
use super::*;
use crate::mir::safepoint::{verify_executable_with, verify_program, verify_with_contracts};

fn build(src: &str) -> (TyCtx, Vec<Body>) {
    let mut c = crate::frontend::check(src);
    assert!(c.is_ok(), "{:?}", c.diagnostics);
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut c.tcx, &report).unwrap();
    let bodies = crate::mir::build::build_program(&mono, &c.tcx).unwrap();
    (c.tcx, bodies)
}

fn run_e2d(bodies: &[Body], tcx: &TyCtx, sums: &Summaries) -> (Vec<(String, String)>, Vec<(String, BlockId, Option<usize>, String)>) {
    let guard = E2dGuard::start();
    let mut prod = Vec::new();
    for b in bodies {
        for msg in verify_executable_with(b, tcx, sums) {
            if msg.kind != crate::mir::verify::VerifyKind::EnvLifetime {
                prod.push((b.name.clone(), msg.message));
            }
        }
    }
    let e2d = guard.take();
    (prod, e2d)
}

fn snapshot_tab(t: &Tab) -> (BTreeMap<String, EnvContract>, Vec<(EnvContract, bool)>, BTreeMap<String, BTreeSet<usize>>, bool) {
    let by = t.by.iter().map(|(k, (c, _))| (k.clone(), (**c).clone())).collect();
    let cls = t.class.iter().map(|(c, _, m)| ((**c).clone(), *m)).collect();
    (by, cls, t.refills.clone(), t.open)
}

fn fresh_solve(bodies: &[Body], tcx: &TyCtx, base: &Summaries) -> Summaries {
    let fresh = base.clone();
    *fresh.envs.borrow_mut() = base.envs.borrow().reset();
    let rev: Vec<&Body> = {
        let t = fresh.envs.borrow();
        bodies.iter().rev().filter(|b| t.meta_for(b, tcx).is_some()).collect()
    };
    envs::settle(&rev, tcx, &fresh, None).expect("fresh settle");
    envs::close(&fresh);
    fresh
}

#[test]
fn state_layout_stays_within_baseline() {
    let s_size = std::mem::size_of::<S>();
    let bo_size = std::mem::size_of::<BlockOut>();
    eprintln!("size_of::<S>() = {s_size}, size_of::<BlockOut>() = {bo_size}");
    // PR 4 drops `flocal_env*` (-48 B, -2 bools -> 1608 B, well within the 1656 B ceiling).
    assert!(s_size <= 1656, "unexpected S size exceeding 1656 B: {s_size}");
    assert_eq!(s_size, 1608, "unexpected S size: {s_size}");
}

#[test]
fn envs_algebra_laws() {
    let k1 = Key::At(Own::Lex(RegionId(0)));
    let k2 = Key::At(Own::Lex(RegionId(1)));
    let k3 = Key::Rest(0);
    let samples = [
        Envs::default(),
        Envs { moves: BTreeSet::from([k1]), stays: BTreeSet::new(), refills: false },
        Envs { moves: BTreeSet::new(), stays: BTreeSet::from([k1]), refills: false },
        Envs { moves: BTreeSet::from([k2]), stays: BTreeSet::from([k3]), refills: true },
        Envs { moves: BTreeSet::from([Key::Dead]), stays: BTreeSet::from([Key::Old]), refills: false },
    ];
    let join = |a: &Envs, b: &Envs| {
        let mut out = a.clone();
        out.add(b);
        out
    };
    for a in &samples {
        assert_eq!(join(a, a), *a, "idempotent");
        for b in &samples {
            assert_eq!(join(a, b), join(b, a), "commutative");
            for c in &samples {
                assert_eq!(join(&join(a, b), c), join(a, &join(b, c)), "associative");
            }
        }
    }
    // `Dead` never returns via `forget`.
    let mut dead = Envs { moves: BTreeSet::from([Key::Dead]), stays: BTreeSet::new(), refills: false };
    dead.forget(k1);
    assert!(dead.moves.contains(&Key::Dead));
    assert!(!dead.stays.contains(&Key::Old));
    dead.forget(Key::Dead);
    assert!(dead.stays.contains(&Key::Old));

    // `EnvContract` lattice laws: `Some ⊑ None`, `false ⊑ true`, `whole_ret: true ⊑ false`, subset ordering.
    let c_empty = EnvContract::default();
    let c_pair = EnvContract { keeps: Some(BTreeSet::from([(EFrom::Whole(0), EInto::Arg(1))])), result: Some(samples[1].clone()), may_extend: Some(BTreeSet::from([envs::ExtArg::Arg(0)])), unmoved: false, whole_ret: false };
    let c_unk = EnvContract { keeps: None, result: None, may_extend: None, unmoved: true, whole_ret: false };
    assert!(c_pair.covers(&c_empty));
    assert!(!c_empty.covers(&c_pair));
    assert!(c_unk.covers(&c_pair));
    assert!(!c_pair.covers(&c_unk));
    assert!(c_unk.covers(&c_empty));
    let mut j = c_pair.clone();
    j.add(&EnvContract { keeps: Some(BTreeSet::new()), result: None, may_extend: Some(BTreeSet::new()), unmoved: false, whole_ret: true });
    assert!(j.keeps.is_some() && j.result.is_none() && j.may_extend.is_some() && !j.whole_ret);
    assert!(j.covers(&c_pair));
    assert!(!c_pair.covers(&j));

    // `join_envs` adds `Key::Old` when a local is present on one branch only.
    let a = BTreeMap::from([(Local(1), std::rc::Rc::new(samples[1].clone()))]);
    let b = BTreeMap::new();
    let merged = envs::join_envs(&a, &b);
    assert!(merged[&Local(1)].stays.contains(&Key::Old));
    let merged_rev = envs::join_envs(&b, &a);
    assert!(merged_rev[&Local(1)].stays.contains(&Key::Old));
}

#[test]
fn solver_queues_and_fresh_match_frozen() {
    let programs = [
        ("rec_ret", "class H { cb: () -> i32 }\nfun f(n: i32, h: H): H {\n    if (n > 0) { return f(n - 1, h) }\n    return h\n}\nfun main(): i32 {\n    val k = 5\n    val r = f(2, H(move (k) { -> k }))\n    return r.cb()\n}\n"),
        ("mut_rec", "class H { cb: () -> i32 }\nfun a(n: i32, h: H): H {\n    if (n > 0) { return b(n - 1, h) }\n    return h\n}\nfun b(n: i32, h: H): H { return a(n, h) }\nfun main(): i32 {\n    val k = 5\n    val r = a(2, H(move (k) { -> k }))\n    return r.cb()\n}\n"),
        ("copy_and_opt", "class H { cb: () -> i32 }\nclass Q { cb: (() -> i32)? }\nfun idN<T>(o: T?): T? { return o }\nfun main(): i32 {\n    val x = 5\n    var q = Q(None)\n    q.cb = Some(move (x) { -> x })\n    return if val g = (idN(q.cb)) { g() } else { 0 }\n}\n"),
        ("by_addr_nested", "fun main(): i32 {\n    var v = 0\n    val inc = { -> v = v + 1 }\n    val wrap = { ->\n        inc()\n        inc()\n    }\n    wrap()\n    return v\n}\n"),
        ("refills_ok", "class N { id: i32 }\nfun main(): i32 {\n    var slot: N? = None\n    val f = { -> slot = Some(N(5)) }\n    f()\n    return 5\n}\n"),
        ("class_call_cycle", "class N { id: i32 }\nfun apply(cb: () -> i32): i32 { return cb() }\nfun mk(k: i32): () -> i32 { return move (k) { -> apply(move (k) { -> k }) } }\nfun main(): i32 {\n    val c = mk(5)\n    return c()\n}\n"),
        ("viafn_refused", "class N { id: i32 }\nfun main(): i32 {\n    var s: N? = None\n    var f: FnMut() -> i32 = { -> 0 }\n    if (true) {\n        val g = move (s) { ->\n            s = Some(N(5))\n            5\n        }\n        f = move g\n    }\n    return f()\n}\n"),
    ];
    let orders = [
        QueueOrder::Fifo,
        QueueOrder::RpoDedup,
        QueueOrder::Lifo,
        QueueOrder::Random(1),
        QueueOrder::Random(7),
        QueueOrder::Random(42),
        QueueOrder::Random(1337),
        QueueOrder::Random(9999),
    ];
    for (name, src) in programs {
        let (tcx, bodies) = build(src);
        let mut baseline = None;
        for order in orders {
            let _g = order_guard(order);
            let (sums, ev) = Summaries::of_checked(&bodies, &tcx).expect("valid");
            assert!(certify::check_program_c5(&bodies, &tcx, &sums, ev.as_ref()).is_none(), "{name} {order:?} C5");
            let (prod, e2d) = run_e2d(&bodies, &tcx, &sums);
            let prod_set: BTreeSet<_> = prod.into_iter().collect();
            let e2d_set: BTreeSet<_> = e2d.into_iter().map(|(n, b, s, m)| (n, b.0, s, m)).collect();
            let snap = snapshot_tab(&sums.envs.borrow());
            if let Some((b_snap, b_prod, b_e2d)) = &baseline {
                assert_eq!(&snap, b_snap, "{name} {order:?} contract mismatch");
                assert_eq!(&prod_set, b_prod, "{name} {order:?} prod verdict mismatch");
                assert_eq!(&e2d_set, b_e2d, "{name} {order:?} e2d mismatch");
            } else {
                baseline = Some((snap, prod_set, e2d_set));
            }
            if matches!(order, QueueOrder::Fifo | QueueOrder::RpoDedup) {
                let fresh = fresh_solve(&bodies, &tcx, &sums);
                assert!(certify::check_program_c5(&bodies, &tcx, &fresh, ev.as_ref()).is_none(), "{name}: fresh C5");
                let ft = fresh.envs.borrow();
                let zt = sums.envs.borrow();
                let ft_keys: BTreeSet<_> = ft.by.keys().collect();
                let zt_keys: BTreeSet<_> = zt.by.keys().collect();
                assert_eq!(ft_keys, zt_keys, "{name}: fresh/frozen body key set mismatch");
                assert_eq!(ft.class_of, zt.class_of, "{name}: fresh/frozen class_of mismatch");
                assert_eq!(ft.refills, zt.refills, "{name}: fresh/frozen refills mismatch");
                assert_eq!(ft.class.len(), zt.class.len(), "{name}: fresh/frozen class count mismatch");
                for (bname, (fc, _)) in &ft.by {
                    let (zc, _) = zt.by.get(bname).expect("frozen entry");
                    assert!(zc.covers(fc), "{name}/{bname}: fresh {fc:?} not covered by frozen {zc:?}");
                }
                for (i, ((fc, _, fm), (zc, _, zm))) in ft.class.iter().zip(zt.class.iter()).enumerate() {
                    assert_eq!(fm, zm);
                    assert!(zc.covers(fc), "{name} class {i}: fresh {fc:?} not covered by frozen {zc:?}");
                }
                let f_snap = snapshot_tab(&ft);
                let z_snap = snapshot_tab(&zt);
                drop(ft);
                drop(zt);
                let (f_prod, f_e2d) = run_e2d(&bodies, &tcx, &fresh);
                let f_prod_set: BTreeSet<_> = f_prod.into_iter().collect();
                let f_e2d_set: BTreeSet<_> = f_e2d.into_iter().map(|(n, b, s, m)| (n, b.0, s, m)).collect();
                let (_, b_prod, b_e2d) = baseline.as_ref().unwrap();
                assert_eq!(&f_prod_set, b_prod, "{name}: fresh vs frozen prod verdicts");
                assert_eq!(
                    f_e2d_set.is_empty(),
                    b_e2d.is_empty(),
                    "{name}: fresh vs frozen E2D accept/refuse verdict mismatch: fresh={f_e2d_set:?} frozen={b_e2d:?}"
                );
                let f_sites: BTreeSet<_> = f_e2d_set.iter().map(|(n, b, s, _)| (n.clone(), *b, *s)).collect();
                let b_sites: BTreeSet<_> = b_e2d.iter().map(|(n, b, s, _)| (n.clone(), *b, *s)).collect();
                assert!(f_sites.is_subset(&b_sites), "{name}: fresh E2D sites {f_sites:?} not covered by frozen {b_sites:?}");
                if f_snap == z_snap {
                    assert_eq!(&f_e2d_set, b_e2d, "{name}: equal contracts produced different E2D judgments");
                }
                if name == "viafn_refused" {
                    assert!(!b_e2d.is_empty(), "viafn_refused must be refused by E2D");
                }
            }
        }
    }
}

#[test]
fn c5_checks_every_env_contract_property() {
    let src = "class N { id: i32 }\nclass H { cb: () -> i32 }\nclass R { cb: FnMut() -> i32 }\n\
fun store(h: &rw H, src: H) { h.cb = src.cb }\n\
fun id(h: H): H { return h }\n\
fun main(): i32 {\n\
    var slot: N? = None\n\
    val refiller = move (slot) { ->\n        slot = Some(N(1))\n        1\n    }\n\
    var h = H({ -> 1 })\n\
    val k = 5\n\
    val s = H(move (k) { -> k })\n\
    store(&rw h, move s)\n\
    var rh = R(move refiller)\n\
    val h2 = id(move h)\n\
    return h2.cb() + rh.cb()\n\
}\n";
    let (mut tcx, bodies) = build(src);
    let i32_ty = tcx.i32();
    let (sums, ev) = Summaries::of_checked(&bodies, &tcx).expect("valid");
    assert!(verify_with_contracts(bodies.clone(), &tcx, &sums, ev.as_ref()).is_ok());

    let expect_c5 = |s: &Summaries, label: &str, needle: &str| {
        let err = verify_with_contracts(bodies.clone(), &tcx, s, ev.as_ref()).err().unwrap_or_else(|| panic!("{label}: expected C5"));
        assert!(err.errors[0].message.contains("(C5)") && err.errors[0].message.contains(needle), "{label}: {err:?}");
    };

    // 1. Missing active body contract.
    let s = sums.clone();
    s.envs.borrow_mut().by.remove("store");
    expect_c5(&s, "missing body", "env contract missing");

    // 2. Narrowed `keeps`.
    let s = sums.clone();
    {
        let mut t = s.envs.borrow_mut();
        let entry = t.by.get_mut("store").unwrap();
        assert!(entry.0.keeps.as_ref().is_some_and(|ks| !ks.is_empty()), "store must have keeps");
        std::rc::Rc::make_mut(&mut entry.0).keeps = Some(BTreeSet::new());
    }
    expect_c5(&s, "narrowed keeps", "env keeps contract");

    // 3. Narrowed `result`.
    let s = sums.clone();
    {
        let mut t = s.envs.borrow_mut();
        let entry = t.by.get_mut("id").unwrap();
        assert!(entry.0.result.as_ref().is_some_and(|r| !r.moves.is_empty() || !r.stays.is_empty()), "id must have result: {:?}", entry.0);
        std::rc::Rc::make_mut(&mut entry.0).result = Some(Envs::default());
    }
    expect_c5(&s, "narrowed result", "env result contract");

    // 4. Cleared `unmoved` (triggered because `refiller` stored in `r_h` sets `unmoved = true`).
    let s = sums.clone();
    {
        let mut t = s.envs.borrow_mut();
        let entry = t.by.get_mut("main").unwrap();
        assert!(entry.0.unmoved, "main must have unmoved = true: {:?}", entry.0);
        std::rc::Rc::make_mut(&mut entry.0).unmoved = false;
    }
    expect_c5(&s, "cleared unmoved", "env unmoved contract");

    // 5. Tampered `refills`.
    let s = sums.clone();
    s.envs.borrow_mut().refills.clear();
    expect_c5(&s, "tampered refills", "env refills contract");

    // 6. Tampered class contract.
    let s = sums.clone();
    {
        let mut t = s.envs.borrow_mut();
        let cls = &mut t.class[0];
        let mut shrunk = EnvContract::default();
        shrunk.keeps = Some(BTreeSet::new());
        assert!(!cls.0.covers(&EnvContract::default()) || cls.0.result.is_none() || cls.0.unmoved || cls.0.result.as_ref().is_some_and(|r| !r.moves.is_empty() || !r.stays.is_empty() || r.refills) || cls.0.keeps.as_ref().is_some_and(|k| !k.is_empty()), "class 0 must be non-empty: {:?}", cls.0);
        cls.0 = std::rc::Rc::new(shrunk);
    }
    expect_c5(&s, "tampered class", "env class");

    // 7. Unknown key in `by` / `class_of`.
    let s = sums.clone();
    s.envs.borrow_mut().by.insert("ghost".into(), (std::rc::Rc::new(EnvContract::default()), 0));
    expect_c5(&s, "unknown by key", "uncertified body");

    // 8. Unfrozen table.
    let s = sums.clone();
    s.envs.borrow_mut().open = true;
    expect_c5(&s, "unfrozen", "frozen");

    // 9. Active body metadata removed or poisoned with an inert body.
    let s = sums.clone();
    s.envs.borrow_mut().tamper_meta_remove("store");
    expect_c5(&s, "meta missing active", "active body metadata");

    let s = sums.clone();
    s.envs.borrow_mut().tamper_meta_insert("ghost_inert".into());
    expect_c5(&s, "meta extra inert", "active body metadata");

    // 10. `class_of` missing a real closure body.
    let s = sums.clone();
    {
        let mut t = s.envs.borrow_mut();
        let first_cl = t.class_of.keys().next().cloned().expect("at least one closure");
        t.class_of.remove(&first_cl);
    }
    expect_c5(&s, "class_of missing closure", "does not match closure bodies");

    // 11. `class_of` wrong capture count `n`.
    let s = sums.clone();
    {
        let mut t = s.envs.borrow_mut();
        let entry = t.class_of.values_mut().next().expect("at least one closure");
        entry.1 += 1;
    }
    expect_c5(&s, "class_of wrong n", "does not match env_modes");

    // 12. `class_of` wrong class index `c` (valid range or out of range).
    let s = sums.clone();
    {
        let mut t = s.envs.borrow_mut();
        let n_cls = t.class.len() as u32;
        let entry = t.class_of.values_mut().next().expect("at least one closure");
        entry.0 = (entry.0 + 1) % (n_cls + 1);
    }
    expect_c5(&s, "class_of wrong class id", "does not match canonical signature");

    // 13. `tab.keys` tampered index.
    let s = sums.clone();
    s.envs.borrow_mut().tamper_keys_corrupt();
    expect_c5(&s, "corrupted keys", "out-of-range class index");

    // 14. `tab.tys` tampered type -> class mapping.
    let s = sums.clone();
    s.envs.borrow_mut().tamper_tys_insert(i32_ty, 0);
    expect_c5(&s, "corrupted tys", "does not match canonical class key");

    // 15. `tab.nothing` tampered inert contract.
    let s = sums.clone();
    s.envs.borrow_mut().tamper_nothing();
    expect_c5(&s, "corrupted nothing", "canonical inert contract");

    // 16. `has_member` flipped on class 0.
    let s = sums.clone();
    s.envs.borrow_mut().class[0].2 = false;
    expect_c5(&s, "flipped has_member", "env class 0");
}

#[test]
fn forced_rollback_matches_fresh_without_premises() {
    let src = "class N { id: i32 }\n\
class H { cb: () -> i32 }\n\
fun writer(): i32 {\n\
    var w: ArenaRef<N> = None\n\
    val f = { -> w = None }\n\
    f()\n\
    return if val x = w { x.id } else { 0 }\n\
}\n\
fun bad(): i32 {\n\
    val a: ArenaRef<N> = N(1)\n\
    return if val x = a { x.id } else { 0 }\n\
}\n\
fun apply(h: &rw H, k: i32): i32 {\n    h.cb = move (k) { -> k }\n    return h.cb()\n}\n\
fun main(): i32 {\n\
    var h = H({ -> 1 })\n\
    return writer() + bad() + apply(&rw h, 5)\n\
}\n";
    let (tcx, mut bodies) = build(src);
    let bad_b = bodies.iter_mut().find(|b| b.name == "bad").unwrap();
    let arena = bad_b
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .find_map(|s| match &s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { class }, arena: ArenaTarget::Fresh(n), .. } if class == "N" => Some(Local(*n)),
            _ => None,
        })
        .expect("N arena");
    for s in bad_b.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        if let StmtKind::ArenaCreateDynamic { dst, scoped, .. } = &mut s.kind {
            if *dst == arena {
                *scoped = true;
            }
        }
        if let StmtKind::RegisterStrongRoot { arena: a, owner, .. } = &mut s.kind {
            if *a == arena {
                *owner = ArenaTarget::Root;
            }
        }
    }
    rollbacks_reset();
    let (rb_sums, rb_ev) = Summaries::of_checked(&bodies, &tcx).expect("rollback certifies");
    assert_eq!(rollbacks(), 1, "rollback must execute");
    assert!(rb_ev.is_none());
    assert!(certify::check_program_c5(&bodies, &tcx, &rb_sums, None).is_none());

    // Build independently from scratch with zero premises.
    let body_refs: Vec<&Body> = bodies.iter().collect();
    let (unique, closure_bodies, all_unique) = program_index(&body_refs);
    let sccs = callee_first_sccs(&unique);
    let sigs = unique.iter().filter_map(|(n, b)| Some((n.to_string(), sig_of(b)?))).collect();
    let mut eff = Summaries { sigs, ..Summaries::default() };
    eff.env_modes = closure_bodies.iter().filter_map(|&n| Some((n.to_string(), unique.get(n)?.env_modes.clone()))).collect();
    eff.read_only_captures = closure_bodies.iter().filter_map(|&n| Some((n.to_string(), read_only_captures(unique.get(n)?, &tcx)))).collect();
    eff.views = crate::mir::verify::views(&body_refs, &tcx, &eff);
    let scc_order = envs::order(&sccs, &unique, &closure_bodies);
    let active: Vec<&Body> = scc_order.iter().flat_map(|&i| &sccs[i]).map(|m| unique[m.as_str()]).filter(|b| envs::active(b, &tcx)).collect();
    *eff.envs.borrow_mut() = envs::Tab::new(
        eff.env_modes.iter().filter_map(|(n, m)| Some((n.as_str(), m.len(), eff.sigs.get(n)?))),
        &active,
        &closure_bodies,
        &unique,
        all_unique,
        &tcx,
    )
    .expect("fresh tab");
    let (fresh_sums, _) = build_final_summaries(&sccs, &unique, &closure_bodies, &tcx, &eff, &BTreeSet::new(), &BTreeSet::new(), &BTreeMap::new(), None).expect("fresh");
    envs::settle(&active, &tcx, &fresh_sums, None).expect("fresh settle");
    envs::close(&fresh_sums);

    assert_eq!(snapshot_tab(&rb_sums.envs.borrow()), snapshot_tab(&fresh_sums.envs.borrow()));
    assert_eq!(rb_sums.envs.borrow().stats.commits, fresh_sums.envs.borrow().stats.commits, "rollback must reset env table stats before rebuilding");
    assert_eq!(run_e2d(&bodies, &tcx, &rb_sums), run_e2d(&bodies, &tcx, &fresh_sums));
}

#[test]
fn dropping_env_contract_properties_only_adds_refusals() {
    let srcs = [
        "class H { cb: () -> i32 }\nfun id(h: H): H { return h }\nfun main(): i32 {\n    val k = 5\n    val c = id(H(move (k) { -> k }))\n    return c.cb()\n}\n",
        "class H { cb: () -> i32 }\nfun put(h: &rw H, k: i32) { h.cb = move (k) { -> k } }\nfun main(): i32 {\n    var h = H({ -> 1 })\n    if (true) {\n        put(&rw h, 5)\n    }\n    return h.cb()\n}\n",
        "class N { id: i32 }\nfun leaf(n: i32): N { return N(n) }\nfun main(): i32 {\n    val k = 5\n    val x = leaf(k)\n    val c = move (x) { -> x.id }\n    return c()\n}\n",
    ];
    for src in srcs {
        let (tcx, bodies) = build(src);
        let (sums, _) = Summaries::of_checked(&bodies, &tcx).expect("valid");
        let active_names: Vec<String> = bodies.iter().filter(|b| envs::active(b, &tcx)).map(|b| b.name.clone()).collect();
        let (_, base_e2d) = run_e2d(&bodies, &tcx, &sums);
        let base_sites: BTreeSet<_> = base_e2d.iter().map(|(n, b, s, _)| (n.clone(), b.0, *s)).collect();
        for (dk, dr, di) in [(true, false, false), (false, true, false), (true, true, false), (false, false, true)] {
            let dropped = sums.clone();
            dropped.envs.borrow_mut().drop_props(dk, dr, di, &active_names);
            let (_, e2d) = run_e2d(&bodies, &tcx, &dropped);
            let sites: BTreeSet<_> = e2d.iter().map(|(n, b, s, _)| (n.clone(), b.0, *s)).collect();
            assert!(base_sites.is_subset(&sites), "monotonicity violated for ({dk},{dr},{di}): base={base_sites:?} dropped={sites:?}");
        }
        // Semantic `moves -> stays` monotonicity: moving result keys into `stays` only adds refusals.
        let moved = sums.clone();
        moved.envs.borrow_mut().move_results_to_stays();
        let (_, e2d) = run_e2d(&bodies, &tcx, &moved);
        let sites: BTreeSet<_> = e2d.iter().map(|(n, b, s, _)| (n.clone(), b.0, *s)).collect();
        assert!(base_sites.is_subset(&sites), "moves->stays monotonicity violated: base={base_sites:?} moved={sites:?}");
    }
}

#[test]
fn envs_transfer_and_judgment_invariants() {
    // 1. `union_ok` vs `union_keep` (two free arenas in one region are incomparable).
    let union_keep = "class N { id: i32 }\nclass H { cb: () -> i32 }\nfun main(): i32 {\n\
    val n = N(5)\n\
    val h = H(move (n) { -> n.id })\n\
    val q = h\n\
    return q.cb()\n}\n";
    let (tcx, bodies) = build(union_keep);
    let (sums, _) = Summaries::of_checked(&bodies, &tcx).expect("valid");
    let (prod, _) = run_e2d(&bodies, &tcx, &sums);
    assert!(verify_program(bodies.clone(), &tcx).is_ok());
    assert!(prod.iter().all(|(_, m)| !m.starts_with("E2D")));

    // 2. `refills` fact detected even for a closure body without callables (`viafn`), and propagates through `CopyInto`.
    let viafn = "class N { id: i32 }\nfun main(): i32 {\n\
    var s: N? = None\n\
    var f: FnMut() -> i32 = { -> 0 }\n\
    if (true) {\n\
        val g = move (s) { ->\n\
            s = Some(N(5))\n\
            5\n\
        }\n\
        f = move g\n\
    }\n\
    return f()\n}\n";
    let (tcx, bodies) = build(viafn);
    let (sums, _) = Summaries::of_checked(&bodies, &tcx).expect("valid");
    assert!(!sums.envs.borrow().refills.is_empty(), "refills must be detected for closure writing captured Option<N>");
    let (_, e2d) = run_e2d(&bodies, &tcx, &sums);
    assert!(e2d.iter().any(|(_, _, _, m)| m.starts_with("E2D")), "viafn refill escape must be judged by E2D: {e2d:?}");

    // 3. `CopyInto` of an empty-`moves` closure into an inner region must still record the inner arena (mutation 68).
    let late = "class H { cb: () -> i32 }\nfun mk(k: i32): H { return H(move (k) { -> k }) }\nfun main(): i32 {\n\
    var c: () -> i32 = { -> 1 }\n\
    val u = mk(5)\n\
    if (true) {\n\
        val t: () -> i32 = u.cb\n\
        c = move t\n\
    }\n\
    return c()\n}\n";
    let (tcx, mut bodies) = build(late);
    for s in bodies.iter_mut().filter(|b| b.name == "main").flat_map(|b| &mut b.blocks).flat_map(|b| &mut b.stmts) {
        if let StmtKind::CopyInto { arena, .. } = &mut s.kind {
            *arena = ArenaTarget::Region(RegionId(1));
        }
    }
    let (sums, _) = Summaries::of_checked(&bodies, &tcx).expect("valid");
    let (_, e2d) = run_e2d(&bodies, &tcx, &sums);
    assert!(e2d.iter().any(|(_, _, _, m)| m.starts_with("E2D")), "CopyInto into inner region must be judged by E2D: {e2d:?}");

    // 4. `Dead` after `RegionExit` is caught on an edited inner-region closure escaped via `Current`.
    let dead_src = "fun main(): i32 {\n\
    var c: () -> i32 = { -> 1 }\n\
    val k = 5\n\
    if (true) {\n\
        val t: () -> i32 = move (k) { -> k }\n\
        c = move t\n\
    }\n\
    return c()\n}\n";
    let (tcx, mut bodies) = build(dead_src);
    for s in bodies.iter_mut().filter(|b| b.name == "main").flat_map(|b| &mut b.blocks).flat_map(|b| &mut b.stmts) {
        if let StmtKind::CopyInto { arena, .. } = &mut s.kind {
            *arena = ArenaTarget::Region(RegionId(1));
        }
    }
    let (sums, _) = Summaries::of_checked(&bodies, &tcx).expect("valid");
    let (_, e2d) = run_e2d(&bodies, &tcx, &sums);
    assert!(e2d.iter().any(|(_, _, _, m)| m.contains("E2D")), "inner CopyInto must trigger E2D: {e2d:?}");

    // 5. Missing callable contract when closed fails closed (never treated as empty `keeps = {}`).
    let call_src = "fun ext(cb: () -> i32) { cb() }\nfun main(): i32 { val k = 5\n ext(move (k) { -> k })\n return 0 }\n";
    let (tcx, bodies) = build(call_src);
    let closed = Summaries::default();
    closed.envs.borrow_mut().open = false;
    closed.envs.borrow_mut().set = false;
    let (_, e2d) = run_e2d(&bodies, &tcx, &closed);
    assert!(e2d.iter().any(|(n, _, _, m)| n == "main" && m.contains("nothing is known")), "missing contract must fail closed: {e2d:?}");
}

#[test]
fn reaches_callable_handles_cyclic_containers_and_unknowns() {
    let src = "\
class PlainSelf { x: i32 }\n\
class MutA { x: i32 }\n\
class MutB { x: i32 }\n\
class CycA { x: i32 }\n\
class CycB { x: i32 }\n\
class Missing { x: i32 }\n\
fun main(): i32 {\n    val v: Vec<i32> = vecNew()\n    return v.len()\n}\n";
    let (mut tcx, bodies) = build(src);
    let mut base = bodies.iter().find(|b| b.name == "main").unwrap().clone();
    let def_of = |tcx: &TyCtx, name: &str| tcx.def_named(name).unwrap_or_else(|| panic!("missing class {name}"));
    let plain = tcx.class(def_of(&tcx, "PlainSelf"), vec![]);
    let mut_a = tcx.class(def_of(&tcx, "MutA"), vec![]);
    let mut_b = tcx.class(def_of(&tcx, "MutB"), vec![]);
    let cyc_a = tcx.class(def_of(&tcx, "CycA"), vec![]);
    let cyc_b = tcx.class(def_of(&tcx, "CycB"), vec![]);
    let missing = tcx.class(def_of(&tcx, "Missing"), vec![]);
    let i32_ty = tcx.i32();
    let cb_ty = tcx.func(vec![], i32_ty);
    let param_ty = tcx.param(crate::ty::ParamIdx(0));
    let v_plain = tcx.vec_of(plain);
    let v_mut_a = tcx.vec_of(mut_a);
    let v_mut_b = tcx.vec_of(mut_b);
    let v_cyc_a = tcx.vec_of(cyc_a);
    let v_cyc_b = tcx.vec_of(cyc_b);
    let buf_mut_a = tcx.buf_of(mut_a);
    let v_param = tcx.vec_of(param_ty);
    let classes = std::rc::Rc::make_mut(&mut base.classes);
    for vec_ty in [v_plain, v_mut_a, v_mut_b, v_cyc_a, v_cyc_b, buf_mut_a] {
        if let Some(name) = crate::mono::class_instance_name(&tcx, vec_ty) {
            classes.insert(name, vec![]);
        }
    }
    classes.insert("PlainSelf".into(), vec![v_plain]);
    classes.insert("MutA".into(), vec![v_mut_b]);
    classes.insert("MutB".into(), vec![v_mut_a, buf_mut_a]);
    classes.insert("CycA".into(), vec![v_cyc_b]);
    classes.insert("CycB".into(), vec![v_cyc_a, cb_ty]);
    classes.remove("Missing");

    assert_eq!(tcx.vec_elem(v_plain), Some(plain));
    assert_eq!(tcx.any_buf_elem(buf_mut_a), Some(mut_a));
    // Plain self-cycle and mutual `Vec`/`Buf` cycle must terminate and return `false`.
    assert!(!envs::reaches_callable(&base, &tcx, plain));
    assert!(!envs::reaches_callable(&base, &tcx, mut_a));
    assert!(!envs::reaches_callable(&base, &tcx, mut_b));

    // Mutual cycle reaching a callable must return `true` regardless of query order.
    let mut m1 = std::collections::HashMap::new();
    assert!(envs::reaches_callable_memo(&base, &tcx, cyc_a, &mut m1));
    assert!(envs::reaches_callable_memo(&base, &tcx, cyc_b, &mut m1));
    let mut m2 = std::collections::HashMap::new();
    assert!(envs::reaches_callable_memo(&base, &tcx, cyc_b, &mut m2));
    assert!(envs::reaches_callable_memo(&base, &tcx, cyc_a, &mut m2));
    assert_eq!(m1.get(&cyc_a), m2.get(&cyc_a));
    assert_eq!(m1.get(&cyc_b), m2.get(&cyc_b));

    // Unknown type parameter inside container and missing class layout fail closed (`true`).
    assert!(envs::reaches_callable(&base, &tcx, v_param));
    assert!(envs::reaches_callable(&base, &tcx, missing));

    // Scaling: long chain wrapping a cyclic container graph stays linear with shared memo.
    for n in [100usize, 1000, 10000] {
        let mut t = mut_a;
        let mut chain = Vec::with_capacity(n);
        for _ in 0..n {
            t = tcx.array(t, 1);
            chain.push(t);
        }
        let mut memo = std::collections::HashMap::new();
        for &ty in &chain {
            assert!(!envs::reaches_callable_memo(&base, &tcx, ty, &mut memo));
        }
        let mut t2 = cyc_a;
        let mut chain2 = Vec::with_capacity(n);
        for _ in 0..n {
            t2 = tcx.array(t2, 1);
            chain2.push(t2);
        }
        for &ty in chain2.iter().rev() {
            assert!(envs::reaches_callable_memo(&base, &tcx, ty, &mut memo));
        }
    }
}

#[test]
fn literals_worklist_scaling_and_conservatism() {
    use crate::hir::CaptureMode;
    use crate::mir::{ArenaTarget, LocalDecl, Statement, TermKind, Terminator};
    let (mut tcx, bodies) = build("fun helper(a: () -> i32): i32 { return a() }\nfun main(): i32 { return helper({ -> 0 }) }");
    let helper = bodies.iter().find(|b| b.name == "helper").unwrap();
    let i32_ty = tcx.i32();
    let fn_ty = tcx.func(vec![], i32_ty);
    let span = helper.blocks[0].stmts.first().map_or(crate::span::Span::default(), |s| s.span);
    let make_body = |n: usize, reverse: bool, overwrite_mid: bool, cycle: bool| {
        let mut b = helper.clone();
        b.locals.truncate(2); // _0 ret, _1 arg `a`
        for _ in 0..n {
            b.locals.push(LocalDecl { ty: fn_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        }
        let mut stmts = Vec::with_capacity(n + 2);
        let mk_closure = |dst: u32, name: &str| Statement {
            span,
            node: None,
            kind: StmtKind::Assign(
                Place::local(Local(dst)),
                Rvalue::Closure {
                    function: name.into(),
                    captures: vec![],
                    modes: Vec::<CaptureMode>::new(),
                    owned_refs: vec![],
                    arena: ArenaTarget::Root,
                },
            ),
            debug: None,
            region: RegionId(0),
        };
        let mk_move = |dst: u32, src: u32| Statement {
            span,
            node: None,
            kind: StmtKind::Move { dst: Place::local(Local(dst)), src: Place::local(Local(src)) },
            debug: None,
            region: RegionId(0),
        };
        if cycle {
            stmts.push(mk_move(2, 3));
            stmts.push(mk_move(3, 2));
        } else if reverse {
            for i in (2..n + 1).rev() {
                stmts.push(mk_move(i as u32 + 1, i as u32));
            }
            stmts.push(mk_closure(2, "f"));
        } else {
            stmts.push(mk_closure(2, "f"));
            for i in 2..n + 1 {
                stmts.push(mk_move(i as u32 + 1, i as u32));
            }
        }
        if overwrite_mid && n >= 4 {
            stmts.push(mk_closure((2 + n / 2) as u32, "g"));
        }
        b.blocks.truncate(1);
        b.blocks[0].stmts = stmts;
        b.blocks[0].term = Some(Terminator {
            span,
            node: None,
            kind: TermKind::CallClosure {
                callee: Operand::Copy(Place::local(Local(1))),
                args: vec![],
                hidden: vec![],
                dest: Place::local(Local(0)),
                target: None,
            },
            region: RegionId(0),
        });
        b
    };

    let mut ops_rev = Vec::new();
    for n in [100usize, 1000, 10000] {
        for reverse in [false, true] {
            let b = make_body(n, reverse, false, false);
            envs::ENV_LITERAL_OPS.with(|c| c.set(0));
            let got = envs::literals(&b);
            let ops = envs::ENV_LITERAL_OPS.with(std::cell::Cell::get);
            assert_eq!(got.len(), n, "n={n} reverse={reverse}");
            assert!(got.values().all(|f| f == "f"));
            assert!(ops <= 5 * n + 20, "non-linear literals ops={ops} for n={n} reverse={reverse}");
            if reverse {
                ops_rev.push((n, ops));
            }
        }
    }
    eprintln!("LITSCALE\t{ops_rev:?}");
    // Overwrite breaks the chain cleanly; downstream locals must not resolve to "f".
    let ov = make_body(10, true, true, false);
    let got_ov = envs::literals(&ov);
    assert_eq!(got_ov.get(&Local(2)).map(String::as_str), Some("f"));
    assert!(!got_ov.contains_key(&Local(7)));
    assert!(!got_ov.contains_key(&Local(11)));
    // Pure cycle terminates with empty map.
    let cyc = make_body(4, false, false, true);
    assert!(envs::literals(&cyc).is_empty());
    // CallClosure dest is excluded even if assigned a closure literal.
    let mut inv = make_body(4, false, false, false);
    inv.blocks[0].term = Some(Terminator {
        span,
        node: None,
        kind: TermKind::CallClosure {
            callee: Operand::Copy(Place::local(Local(1))),
            args: vec![],
            hidden: vec![],
            dest: Place::local(Local(2)),
            target: None,
        },
        region: RegionId(0),
    });
    assert!(!envs::literals(&inv).contains_key(&Local(2)));
    assert!(!envs::literals(&inv).contains_key(&Local(3)));
}

#[test]
fn holder_field_local_env_refused_on_return() {
    let bad_src = "\
class H { f: () -> i32 }\n\
fun mk(h: H): () -> i32 {\n\
    var i = 0\n\
    while (i < 2) {\n\
        val k = i\n\
        val t = H(move (k) { -> k })\n\
        h.f = t.f\n\
        i = i + 1\n\
    }\n\
    return h.f\n\
}\n\
fun main(): i32 {\n\
    val c = mk(H({ -> 0 }))\n\
    return c()\n\
}\n";
    let (tcx, bodies) = build(bad_src);
    let err = verify_program(bodies, &tcx).err().expect("mk must refuse returned local-env callable loaded from holder field");
    assert!(
        err.errors.iter().any(|e| e.kind == crate::mir::verify::VerifyKind::EnvLifetime && e.message.contains("E2D short: field store")),
        "unexpected error for mk: {err:?}"
    );

    // Positive control: callable read from holder field with no local environment stays accepted.
    let ok_src = "\
class H { f: () -> i32 }\n\
fun get(h: H): () -> i32 { return h.f }\n\
fun main(): i32 {\n\
    val k = 5\n\
    val h = H(move (k) { -> k })\n\
    val c = get(h)\n\
    return c()\n\
}\n";
    let (tcx, bodies) = build(ok_src);
    assert!(verify_program(bodies, &tcx).is_ok(), "non-local holder field callable must stay accepted");
}

#[test]
fn memberless_signature_class_open_and_frozen_agree() {
    let orders = [
        QueueOrder::Fifo,
        QueueOrder::RpoDedup,
        QueueOrder::Lifo,
        QueueOrder::Random(1),
        QueueOrder::Random(7),
        QueueOrder::Random(42),
        QueueOrder::Random(1337),
        QueueOrder::Random(9999),
    ];
    let cases = [
        // 0 members: no closure literal with signature `() -> i32` exists in the program.
        (
            "zero_members",
            "\
class H { f: () -> i32 }\n\
fun apply(cb: () -> i32): i32 { return cb() }\n\
fun go(o: H?): i32 {\n\
    val x = o!!\n\
    return apply(x.f)\n\
}\n\
fun main(): i32 { return go(None) }\n",
            false,
        ),
        // 1 member: one closure literal of signature `() -> i32`.
        (
            "one_member",
            "\
fun apply(cb: () -> i32): i32 { return cb() }\n\
fun main(): i32 {\n\
    val k = 3\n\
    return apply(move (k) { -> k })\n\
}\n",
            true,
        ),
        // Multi-member: two closure literals sharing the erased signature `() -> i32`.
        (
            "multi_member",
            "\
fun apply(cb: () -> i32): i32 { return cb() }\n\
fun main(): i32 {\n\
    val a = 2\n\
    val b = 3\n\
    val f = move (a) { -> a }\n\
    val g = move (b) { -> b }\n\
    return apply(f) + apply(g)\n\
}\n",
            true,
        ),
    ];
    for (label, src, expect_has_member) in cases {
        let (tcx, bodies) = build(src);
        let mut baseline = None;
        for order in orders {
            let _g = order_guard(order);
            let (sums, ev) = Summaries::of_checked(&bodies, &tcx).unwrap_or_else(|e| panic!("{label} {order:?}: {e:?}"));
            assert!(certify::check_program_c5(&bodies, &tcx, &sums, ev.as_ref()).is_none(), "{label} {order:?} C5");
            assert!(verify_with_contracts(bodies.clone(), &tcx, &sums, ev.as_ref()).is_ok(), "{label} {order:?} verify");
            let snap = snapshot_tab(&sums.envs.borrow());
            if !expect_has_member {
                let any_member = sums.envs.borrow().class.iter().any(|(_, _, m)| *m);
                assert!(!any_member, "{label}: expected zero member classes");
                assert!(sums.envs.borrow().by["apply"].0.unmoved, "{label}: memberless call must be conservatively unmoved=true");
            } else {
                assert!(sums.envs.borrow().class.iter().any(|(_, _, m)| *m), "{label}: expected member class");
            }
            if let Some(b_snap) = &baseline {
                assert_eq!(&snap, b_snap, "{label} {order:?}: contract mismatch");
            } else {
                baseline = Some(snap.clone());
            }
            if matches!(order, QueueOrder::Fifo | QueueOrder::RpoDedup) {
                let fresh = fresh_solve(&bodies, &tcx, &sums);
                assert!(certify::check_program_c5(&bodies, &tcx, &fresh, ev.as_ref()).is_none(), "{label}: fresh C5");
                assert_eq!(snapshot_tab(&fresh.envs.borrow()), snap, "{label}: fresh vs frozen");
                let (fp, fe) = run_e2d(&bodies, &tcx, &fresh);
                let (zp, ze) = run_e2d(&bodies, &tcx, &sums);
                assert_eq!(fp, zp, "{label}: fresh vs frozen prod");
                assert_eq!(fe.is_empty(), ze.is_empty(), "{label}: fresh vs frozen E2D verdict");
            }
        }
    }

    // Unknown callable in `zero_members` passing an argument must fail closed (`Anywhere`) under E2D.
    let unk_src = "\
class H { f: (() -> i32) -> i32 }\n\
fun pass_local(cb: (() -> i32) -> i32): i32 {\n\
    val k = 5\n\
    return cb(move (k) { -> k })\n\
}\n\
fun go(o: H?): i32 {\n\
    val x = o!!\n\
    return pass_local(x.f)\n\
}\n\
fun main(): i32 { return go(None) }\n";
    let (tcx, bodies) = build(unk_src);
    let (sums, ev) = Summaries::of_checked(&bodies, &tcx).expect("zero-member arg pass certifies");
    assert!(certify::check_program_c5(&bodies, &tcx, &sums, ev.as_ref()).is_none());
    assert!(sums.envs.borrow().by["pass_local"].0.unmoved, "unknown callable call must set unmoved=true");
    let (_, e2d) = run_e2d(&bodies, &tcx, &sums);
    assert!(e2d.iter().any(|(n, _, _, m)| n == "pass_local" && m.contains("E2D short")), "unknown callable must fail closed in E2D: {e2d:?}");

    // Rollback check on memberless signature class.
    let rb_src = "\
class N { id: i32 }\n\
class H { f: () -> i32 }\n\
fun apply(cb: () -> i32): i32 { return cb() }\n\
fun go(o: H?): i32 {\n\
    val x = o!!\n\
    return apply(x.f)\n\
}\n\
fun bad(): i32 {\n\
    val a: ArenaRef<N> = N(1)\n\
    return if val x = a { x.id } else { 0 }\n\
}\n\
fun main(): i32 { return bad() + go(None) }\n";
    let (tcx, mut bodies) = build(rb_src);
    let bad_b = bodies.iter_mut().find(|b| b.name == "bad").unwrap();
    let arena = bad_b
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .find_map(|s| match &s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { class }, arena: ArenaTarget::Fresh(n), .. } if class == "N" => Some(Local(*n)),
            _ => None,
        })
        .expect("N arena");
    for s in bad_b.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        if let StmtKind::ArenaCreateDynamic { dst, scoped, .. } = &mut s.kind {
            if *dst == arena {
                *scoped = true;
            }
        }
        if let StmtKind::RegisterStrongRoot { arena: a, owner, .. } = &mut s.kind {
            if *a == arena {
                *owner = ArenaTarget::Root;
            }
        }
    }
    rollbacks_reset();
    let (sums, ev) = Summaries::of_checked(&bodies, &tcx).expect("rollback with memberless class certifies");
    assert_eq!(rollbacks(), 1);
    assert!(certify::check_program_c5(&bodies, &tcx, &sums, ev.as_ref()).is_none());
    assert!(sums.envs.borrow().by["apply"].0.unmoved);
}

#[test]
fn literals_invalidates_exposed_local_and_copy_chains() {
    use crate::hir::CaptureMode;
    use crate::mir::{ArenaTarget, LocalDecl, Statement, TermKind, Terminator};
    // 1. Real Bork fixture: `cb` replaced through `ByAddress` must not stay in `literals(main)`.
    let src = "\
class H { v: i32 }\n\
fun main(): i32 {\n\
    val h = H(1)\n\
    var cb: () -> i32 = { -> 1 }\n\
    val ro: () -> i32 = { -> h.v }\n\
    val ind: () -> i32 = { -> 9 }\n\
    val f = { ->\n\
        cb = { -> 2 }\n\
        ro()\n\
    }\n\
    f()\n\
    return cb() + ind()\n\
}\n";
    let (mut tcx, bodies) = build(src);
    let main = bodies.iter().find(|b| b.name == "main").unwrap();
    let cb = main.locals.iter().enumerate().find_map(|(i, d)| (d.name.as_deref() == Some("cb")).then_some(Local(i as u32))).unwrap();
    let ro = main.locals.iter().enumerate().find_map(|(i, d)| (d.name.as_deref() == Some("ro")).then_some(Local(i as u32))).unwrap();
    let ind = main.locals.iter().enumerate().find_map(|(i, d)| (d.name.as_deref() == Some("ind")).then_some(Local(i as u32))).unwrap();
    let lits = envs::literals(main);
    assert!(!lits.contains_key(&cb), "exposed cb must be excluded from literals: {lits:?}");
    // `Event::Expose` is emitted for every `ByAddress` capture, so `literals()` conservatively excludes `ro` too.
    assert!(!lits.contains_key(&ro), "by-address captured ro must be conservatively excluded from literals: {lits:?}");
    assert!(lits.contains_key(&ind), "unexposed independent ind must stay in literals: {lits:?}");

    // 2. Copy chains both into and out of an exposed local must stay excluded, while unmodified source stays valid.
    let i32_ty = tcx.i32();
    let fn_ty = tcx.func(vec![], i32_ty);
    let span = main.blocks[0].stmts.first().map_or(crate::span::Span::default(), |s| s.span);
    let mut b = main.clone();
    b.locals.truncate(1);
    for _ in 0..5 {
        // _1 = orig, _2 = cb (exposed), _3 = copy_of_cb, _4 = ind, _5 = copy_of_ind
        b.locals.push(LocalDecl { ty: fn_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
    }
    let st = |kind| Statement { span, node: None, kind, debug: None, region: RegionId(0) };
    let mk_cl = |dst: u32, name: &str| {
        st(StmtKind::Assign(
            Place::local(Local(dst)),
            Rvalue::Closure { function: name.into(), captures: vec![], modes: vec![], owned_refs: vec![], arena: ArenaTarget::Root },
        ))
    };
    b.blocks.truncate(1);
    b.blocks[0].stmts = vec![
        mk_cl(1, "orig_fn"),
        st(StmtKind::Move { dst: Place::local(Local(2)), src: Place::local(Local(1)) }),
        st(StmtKind::Assign(
            Place::local(Local(0)),
            Rvalue::Closure {
                function: "writer".into(),
                captures: vec![Operand::Copy(Place::local(Local(2)))],
                modes: vec![CaptureMode::ByAddress],
                owned_refs: vec![false],
                arena: ArenaTarget::Root,
            },
        )),
        st(StmtKind::Move { dst: Place::local(Local(3)), src: Place::local(Local(2)) }),
        mk_cl(4, "ind_fn"),
        st(StmtKind::Move { dst: Place::local(Local(5)), src: Place::local(Local(4)) }),
    ];
    b.blocks[0].term = Some(Terminator {
        span,
        node: None,
        kind: TermKind::CallClosure { callee: Operand::Copy(Place::local(Local(3))), args: vec![], hidden: vec![], dest: Place::local(Local(0)), target: None },
        region: RegionId(0),
    });
    let got = envs::literals(&b);
    assert_eq!(got.get(&Local(1)).map(String::as_str), Some("orig_fn"), "unmodified source must remain known: {got:?}");
    assert!(!got.contains_key(&Local(2)), "exposed copy target must be dropped: {got:?}");
    assert!(!got.contains_key(&Local(3)), "copy downstream of exposed local must be dropped: {got:?}");
    assert_eq!(got.get(&Local(4)).map(String::as_str), Some("ind_fn"));
    assert_eq!(got.get(&Local(5)).map(String::as_str), Some("ind_fn"));
}

#[test]
fn malformed_env_modes_exceeding_params_rejected_without_panic() {
    let src = "fun main(): i32 {\n    val k = 5\n    val f = move (k) { -> k }\n    return f()\n}\n";
    let (tcx, mut bodies) = build(src);
    let cl = bodies.iter_mut().find(|b| !b.env_modes.is_empty()).expect("closure body");
    cl.env_modes.push(crate::hir::CaptureMode::ByValue);
    cl.env_modes.push(crate::hir::CaptureMode::ByValue);
    let err = verify_program(bodies, &tcx).err().expect("malformed env_modes must be rejected");
    assert!(
        err.errors.iter().any(|e| e.message.contains("env capture count")),
        "expected env capture count error, got: {err:?}"
    );
}

#[test]
fn pr4_activates_env_lifetime_and_size_budget() {
    assert!(std::mem::size_of::<S>() <= 1656, "S must be <= 1656 B after removing flocal_env*: {}", std::mem::size_of::<S>());
    let viafn = "class N { id: i32 }\nfun main(): i32 {\n\
    var s: N? = None\n\
    var f: FnMut() -> i32 = { -> 0 }\n\
    if (true) {\n\
        val g = move (s) { ->\n\
            s = Some(N(5))\n\
            5\n\
        }\n\
        f = move g\n\
    }\n\
    return f()\n}\n";
    let (tcx, bodies) = build(viafn);
    let err = verify_program(bodies, &tcx).err().expect("PR 4 must refuse viafn in production verify_program");
    assert!(err.is_env_lifetime_only(), "viafn must be EnvLifetime-only: {err:?}");
}

#[test]
fn d9_a2_may_extend_and_borrow_views_in_production() {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/mir/data/573/d9/sources");
    for name in ["A01_union_ok", "A02_union_ok_no_rd", "A03_union_ok_in_if_no_ref", "A21_union_ok_captured_ref_helper"] {
        let src = std::fs::read_to_string(dir.join(format!("{name}.bork"))).unwrap();
        let (tcx, bodies) = build(&src);
        assert!(verify_program(bodies, &tcx).is_ok(), "{name} must be accepted by D9 A2");
    }
    let build_no_escape = |src: &str| {
        let mut c = crate::frontend::check_with(src, false);
        assert!(c.is_ok(), "{:?}", c.diagnostics);
        let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
        let mono = crate::mono::monomorphize_unchecked(&hir, &mut c.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &c.tcx).unwrap();
        (c.tcx, bodies)
    };
    for name in [
        "A07_union_keep_BAD",
        "A08_union_keep_branch_BAD",
        "A09_union_keep_before_put_BAD",
        "A10_union_keep_alias_BAD",
        "A11_union_keep_fn_ref_BAD",
        "A15_union_mkh_if_ref_BAD",
        "A16_union_mkh_obj_if_ref_BAD",
    ] {
        let src = std::fs::read_to_string(dir.join(format!("{name}.bork"))).unwrap();
        let (tcx, bodies) = build_no_escape(&src);
        let err = verify_program(bodies, &tcx).err().unwrap_or_else(|| panic!("{name} must be refused"));
        assert!(err.is_env_lifetime_only(), "{name} must be EnvLifetime-only: {err:?}");
    }
    // `r1_cb2.bork` (mutation 93): even when `h`'s dynamic arena is unextendable, `source` in `r1` does not outlive fixed root `r0`.
    let cb2_src = std::fs::read_to_string(dir.parent().unwrap().join("sources_573/r1_cb2.bork")).unwrap();
    let (tcx_cb2, bodies_cb2) = build_no_escape(&cb2_src);
    let err_cb2 = verify_program(bodies_cb2, &tcx_cb2).err().expect("r1_cb2 must be refused");
    assert!(err_cb2.is_env_lifetime_only(), "r1_cb2: {err_cb2:?}");
    assert!(err_cb2.errors.iter().any(|e| e.message.contains("E2D short")), "r1_cb2 must fail E2D short: {err_cb2:?}");
    // `Key::Of` as source (mutation 87) and incomparable `Dyn` arenas (mutation 88).
    let (tcx_of, bodies_of) = build("fun main(): i32 { return 0 }");
    let sums_of = Summaries::of(&bodies_of, &tcx_of);
    let main_of = bodies_of.iter().find(|b| b.name == "main").unwrap();
    let cx_of = make_ctx(main_of, &tcx_of, None, &sums_of);
    assert!(!cx_of.env_outlives(&S::default(), Key::Of(Local(0)), Key::At(Own::Lex(RegionId(0)))), "Key::Of must never outlive Lex");
    assert!(!cx_of.env_outlives(&S::default(), Key::At(Own::Dyn(Local(10))), Key::At(Own::Dyn(Local(11)))), "incomparable Dyn arenas must not outlive");
    // Unextendable arena must refuse when passed to a `may_extend` callee with no other escape in `main` (mutation 94).
    let ext_call_src = "class N { id: i32 }\nclass H { cb: () -> i32 }\nfun keep(q: &rw H): i32 {\n\
    val f = { -> q.cb() }\n\
    return 0\n\
}\n\
fun main(): i32 {\n\
    var h = H({ -> 1 })\n\
    val p: (&rw H, N) -> i32 = { q, o -> q.cb = move (o) { -> o.id }\n 0 }\n\
    val top = N(5)\n\
    val u = p(&rw h, top)\n\
    val k = keep(&rw h)\n\
    return h.cb() + k\n}\n";
    let (tcx_ec, bodies_ec) = build_no_escape(ext_call_src);
    let err_ec = verify_program(bodies_ec, &tcx_ec).err().expect("may_extend callee must block unextendable_root_region");
    assert!(err_ec.is_env_lifetime_only(), "ext_call: {err_ec:?}");
    // Object allocated in `ObjectArena(h)` (same dynamic arena as `h`) and passed to a `may_extend` callee must also block `unextendable_root_region`.
    let child_ext_src = "class N { id: i32 }\nclass Child { x: i32 }\nclass H { cb: () -> i32 }\nfun keep(q: Child): i32 {\n\
    val r: ArenaRef<Child> = q\n\
    return 0\n\
}\n\
fun main(): i32 {\n\
    var h = H({ -> 1 })\n\
    val p: (&rw H, N) -> i32 = { q, o -> q.cb = move (o) { -> o.id }\n 0 }\n\
    val top = N(5)\n\
    val u = p(&rw h, top)\n\
    val c = Child(7)\n\
    val k = keep(c)\n\
    return h.cb() + k\n}\n";
    let (tcx_ce, mut bodies_ce) = build_no_escape(child_ext_src);
    let h_local = {
        let m = bodies_ce.iter().find(|b| b.name == "main").unwrap();
        m.locals.iter().enumerate().find(|(_, d)| d.name.as_deref() == Some("h")).map(|(i, _)| Local(i as u32)).unwrap()
    };
    let mut patched = false;
    let m = bodies_ce.iter_mut().find(|b| b.name == "main").unwrap();
    for s in m.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        if let StmtKind::Alloc { kind: AllocKind::Object { class }, arena, .. } = &mut s.kind {
            if class == "Child" {
                *arena = ArenaTarget::ObjectArena(h_local);
                patched = true;
            }
        }
    }
    assert!(patched, "must patch Child alloc to ObjectArena(h)");
    let err_ce = verify_program(bodies_ce, &tcx_ce).err().expect("ObjectArena(h) child passed to may_extend callee must block unextendable_root_region");
    assert!(err_ce.is_env_lifetime_only(), "child_ext: {err_ce:?}");
    // Direct check of incomparable Dyn arenas (mutations 88 & 94): `A07_union_keep_BAD` must report E2D short at `p(&rw h, top)`.
    let a07_src = std::fs::read_to_string(dir.join("A07_union_keep_BAD.bork")).unwrap();
    let (tcx_a07, bodies_a07) = build_no_escape(&a07_src);
    let (sums_a07, _) = Summaries::of_checked(&bodies_a07, &tcx_a07).expect("A07 certifies");
    let (_, e2d_a07) = run_e2d(&bodies_a07, &tcx_a07, &sums_a07);
    assert!(e2d_a07.iter().any(|(n, _, _, m)| n == "main" && m.contains("E2D short")), "A07 must fail E2D short in main: {e2d_a07:?}");
    // Unextendable arena must refuse when passed to a `may_extend` callee (mutation 94): `A11_union_keep_fn_ref_BAD`.
    let a11_src = std::fs::read_to_string(dir.join("A11_union_keep_fn_ref_BAD.bork")).unwrap();
    let (tcx_a11, bodies_a11) = build_no_escape(&a11_src);
    let (sums_a11, _) = Summaries::of_checked(&bodies_a11, &tcx_a11).expect("A11 certifies");
    let (_, e2d_a11) = run_e2d(&bodies_a11, &tcx_a11, &sums_a11);
    assert!(e2d_a11.iter().any(|(n, _, _, m)| n == "main" && m.contains("E2D short")), "A11 must fail E2D short in main: {e2d_a11:?}");
    // Borrow table premise: `views()` keeps single-def unexposed sources and drops multi-def / exposed / invoked-dest sources.
    let single_src = "class N { id: i32 }\nclass H { cb: () -> i32 }\nfun put(q: &rw H, o: N): i32 {\n\
    q.cb = move (o) { -> o.id }\n\
    return 0\n\
}\n\
fun main(): i32 {\n\
    var h = H({ -> 1 })\n\
    val top = N(5)\n\
    val u = put(&rw h, top)\n\
    return h.cb()\n}\n";
    let (_, single_bodies) = build(single_src);
    let single_main = single_bodies.iter().find(|b| b.name == "main").unwrap();
    assert!(!envs::views(single_main).is_empty(), "single-def unexposed borrow must stay in views");

    let multi_src = "class N { id: i32 }\nclass H { cb: () -> i32 }\nfun mkh(): H { return H({ -> 1 }) }\nfun put(q: &rw H, o: N): i32 {\n\
    q.cb = move (o) { -> o.id }\n\
    return 0\n\
}\n\
fun main(): i32 {\n\
    var h = mkh()\n\
    val top = N(5)\n\
    val u = put(&rw h, top)\n\
    if (true) { h = mkh() }\n\
    return h.cb()\n}\n";
    let (_, multi_bodies) = build(multi_src);
    let multi_main = multi_bodies.iter().find(|b| b.name == "main").unwrap();
    assert!(envs::views(multi_main).is_empty(), "multi-def borrow source must be omitted from views");

    let exposed_src = "class N { id: i32 }\nclass H { cb: () -> i32 }\nfun put(q: &rw H, o: N): i32 {\n\
    q.cb = move (o) { -> o.id }\n\
    return 0\n\
}\n\
fun main(): i32 {\n\
    var h = H({ -> 1 })\n\
    val g = { -> h = H({ -> 2 }) }\n\
    val u = put(&rw h, N(5))\n\
    g()\n\
    return h.cb()\n}\n";
    let (_, exp_bodies) = build(exposed_src);
    let exp_main = exp_bodies.iter().find(|b| b.name == "main").unwrap();
    assert!(envs::views(exp_main).is_empty(), "by-address exposed borrow source must be omitted from views");
}

#[test]
fn d9_b2_whole_ret_and_family_c_in_production() {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/mir/data/573/d9/sources");
    for name in [
        "B00_mkq_opt",
        "B01_opt_leaf_inert",
        "B02_opt_nested_inert",
        "B03_opt_deep_nested_inert",
        "B08_opt_obj_with_opt_field",
        "B09_opt_obj_with_nested_opt",
        "B12_opt_in_fn_param_direct",
        "B15_enum_leaf_with_ref",
        "B16_enum_cb_variant_read",
        "B18_opt_obj_nested_BAD_two_steps",
    ] {
        let src = std::fs::read_to_string(dir.join(format!("{name}.bork"))).unwrap();
        let (tcx, bodies) = build(&src);
        if let Err(err) = verify_program(bodies, &tcx) {
            panic!("{name} must be accepted by D9 B2: {err:?}");
        }
    }
    for name in [
        "B04_opt_leaf_active",
        "B05_opt_nested_active",
        "B10_opt_obj_with_cb",
        "B06_opt_from_if_block_leaf",
        "B07_opt_from_if_block_nested",
        "B17_enum_Z_only_with_cb",
        "B13_enum_leaf_no_ref_BAD",
        "B14_enum_nested_ref_BAD",
        "C01_nocall",
        "C02_init_nocall",
        "C03_viafn_BAD",
        "C04_init_viafn_BAD",
    ] {
        let src = std::fs::read_to_string(dir.join(format!("{name}.bork"))).unwrap();
        let (tcx, bodies) = build(&src);
        let err = verify_program(bodies, &tcx).err().unwrap_or_else(|| panic!("{name} must stay refused"));
        assert!(err.is_env_lifetime_only(), "{name} must be EnvLifetime-only: {err:?}");
    }
}

#[test]
fn d9_a2_may_extend_c5_recursion_rollback_and_monotonicity() {
    // 1. Mixed signature class: safe + extending closure => class contract marks Arg(0) may extend.
    let mixed_src = "\
class H { cb: () -> i32 }\n\
fun go(f: (H) -> i32, h: H): i32 { return f(h) }\n\
fun main(): i32 {\n\
    val h = H({ -> 1 })\n\
    val safe: (H) -> i32 = { q -> 1 }\n\
    val ext: (H) -> i32 = { q ->\n\
        val r: ArenaRef<H> = q\n\
        0\n\
    }\n\
    return go(safe, h) + go(ext, h)\n\
}\n";
    let (tcx, bodies) = build(mixed_src);
    let (sums, ev) = Summaries::of_checked(&bodies, &tcx).expect("mixed certifies");
    assert!(certify::check_program_c5(&bodies, &tcx, &sums, ev.as_ref()).is_none());
    let (ci, _) = {
        let t = sums.envs.borrow();
        assert!(t.by.iter().any(|(n, (c, _))| n.contains("closure") && c.may_extend.as_ref().is_some_and(|s| s.is_empty())), "expected safe closure: {:?}", t.by);
        let ext_name = t.by.iter().find(|(n, (c, _))| n.contains("closure") && c.may_extend.as_ref().is_some_and(|s| s.contains(&envs::ExtArg::Arg(0)))).map(|(n, _)| n.clone()).expect("expected extending closure");
        t.class_of[&ext_name]
    };
    assert!(sums.envs.borrow().class[ci as usize].0.may_extend.as_ref().is_some_and(|s| s.contains(&envs::ExtArg::Arg(0))));
    // C5 catches tampered class `may_extend`.
    let bad_cls = sums.clone();
    bad_cls.envs.borrow_mut().tamper_class_may_extend_clear(ci as usize);
    assert!(certify::check_program_c5(&bodies, &tcx, &bad_cls, ev.as_ref()).is_some(), "C5 must reject cleared class may_extend");
    // C5 rejects tampered body `may_extend` (checked per body by `verify_with_contracts`).
    let ext_body = sums.envs.borrow().by.iter().find(|(n, (c, _))| n.contains("closure") && c.may_extend.as_ref().is_some_and(|s| s.contains(&envs::ExtArg::Arg(0)))).map(|(n, _)| n.clone()).unwrap();
    let bad_body = sums.clone();
    bad_body.envs.borrow_mut().tamper_may_extend_clear(&ext_body);
    assert!(verify_with_contracts(bodies.clone(), &tcx, &bad_body, ev.as_ref()).is_err(), "C5 must reject cleared body may_extend");

    // 2. Recursive `may_extend`: safe recursion stays empty; extending recursion propagates Arg(0).
    let rec_src = "\
class H { cb: () -> i32 }\n\
fun r_safe(h: H, n: i32): i32 {\n\
    if (n <= 0) { return h.cb() }\n\
    return r_safe(h, n - 1)\n\
}\n\
fun r_ext(h: H, n: i32): i32 {\n\
    if (n <= 0) {\n\
        val r: ArenaRef<H> = h\n\
        return 0\n\
    }\n\
    return r_ext(h, n - 1)\n\
}\n\
fun main(): i32 {\n\
    val h = H({ -> 5 })\n\
    return r_safe(h, 2) + r_ext(h, 2)\n\
}\n";
    let (tcx_r, bodies_r) = build(rec_src);
    let (sums_r, ev_r) = Summaries::of_checked(&bodies_r, &tcx_r).expect("rec certifies");
    assert!(certify::check_program_c5(&bodies_r, &tcx_r, &sums_r, ev_r.as_ref()).is_none());
    assert!(sums_r.envs.borrow().by["r_safe"].0.may_extend.as_ref().is_some_and(|s| s.is_empty()), "r_safe must not extend: {:?}", sums_r.envs.borrow().by["r_safe"].0);
    assert!(sums_r.envs.borrow().by["r_ext"].0.may_extend.as_ref().is_some_and(|s| s.contains(&envs::ExtArg::Arg(0))), "r_ext must extend Arg(0): {:?}", sums_r.envs.borrow().by["r_ext"].0);

    // 2b. Unknown callee (memberless signature class, mutation 95) marks passed arg in `may_extend`.
    let unk_ext_src = "\
class H { cb: () -> i32 }\n\
class BoxF { f: (H) -> i32 }\n\
fun call_unk(b: BoxF?, h: H): i32 {\n\
    val x = b!!\n\
    return x.f(h)\n\
}\n\
fun main(): i32 {\n\
    val h = H({ -> 1 })\n\
    return call_unk(None, h)\n\
}\n";
    let (tcx_u, bodies_u) = build(unk_ext_src);
    let (sums_u, _) = Summaries::of_checked(&bodies_u, &tcx_u).expect("unk certifies");
    assert!(
        sums_u.envs.borrow().by["call_unk"].0.may_extend.as_ref().is_some_and(|s| s.contains(&envs::ExtArg::Arg(1))),
        "unknown callee must mark Arg(1) may_extend: {:?}",
        sums_u.envs.borrow().by["call_unk"].0
    );

    // 3. Monotonicity: dropping `may_extend` (`None`) on `A01_union_ok` only adds refusals.
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/mir/data/573/d9/sources");
    let src_a01 = std::fs::read_to_string(dir.join("A01_union_ok.bork")).unwrap();
    let (tcx_a, bodies_a) = build(&src_a01);
    let (sums_a, _) = Summaries::of_checked(&bodies_a, &tcx_a).expect("A01 certifies");
    let (_, base_e2d) = run_e2d(&bodies_a, &tcx_a, &sums_a);
    assert!(base_e2d.is_empty(), "A01 must pass with may_extend: {base_e2d:?}");
    let dropped = sums_a.clone();
    dropped.envs.borrow_mut().drop_d9_props(true, false);
    let (_, drop_e2d) = run_e2d(&bodies_a, &tcx_a, &dropped);
    assert!(!drop_e2d.is_empty(), "dropping may_extend must refuse A01");
}

#[test]
fn d9_b2_whole_ret_c5_active_contract_and_monotonicity() {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/mir/data/573/d9/sources");
    // 1. B04/B05/B10 prove `whole_ret == true` on `mkx` while the program itself remains refused (D9 B2 decision).
    for name in ["B04_opt_leaf_active", "B05_opt_nested_active", "B10_opt_obj_with_cb"] {
        let src = std::fs::read_to_string(dir.join(format!("{name}.bork"))).unwrap();
        let (tcx, bodies) = build(&src);
        let (sums, ev) = Summaries::of_checked(&bodies, &tcx).expect("certifies");
        assert!(certify::check_program_c5(&bodies, &tcx, &sums, ev.as_ref()).is_none());
        assert!(sums.envs.borrow().whole_rets.contains("mkx"), "{name}: mkx must prove whole_ret; whole_rets={:?}; mkx={:?}", sums.envs.borrow().whole_rets, bodies.iter().find(|b| b.name == "mkx"));
        assert!(sums.envs.borrow().by["mkx"].0.whole_ret, "{name}: mkx EnvContract.whole_ret must be true");
        // Mutation 100: `B04`/`B05`/`B10` have `Key::Old` in `mkx.result.stays`, so `mkq` must keep `Sink` in `stays`.
        if let Some((mkq_c, _)) = sums.envs.borrow().by.get("mkq") {
            let res = mkq_c.result.as_ref().expect("mkq result");
            assert!(res.stays.contains(&Key::At(Own::Sink)), "{name}: mkq must keep Sink in stays while mkx has Key::Old: {res:?}");
        }
        let err = verify_program(bodies, &tcx).err().unwrap_or_else(|| panic!("{name} must stay refused"));
        assert!(err.is_env_lifetime_only(), "{name}: {err:?}");
    }
    // Mutation 97: plain enum (`!enum_holds_ref`) must remain `whole_ret == false` even when payload is in `Fresh` (`Ar::Dyn`).
    let b13 = std::fs::read_to_string(dir.join("B13_enum_leaf_no_ref_BAD.bork")).unwrap();
    let (mut tcx_b13, mut bodies_b13) = build(&b13);
    let mkx_b13 = bodies_b13.iter_mut().find(|b| b.name == "mkx").unwrap();
    let dyn_l = Local(mkx_b13.locals.len() as u32);
    let unit_ty = tcx_b13.unit();
    mkx_b13.locals.push(LocalDecl { ty: unit_ty, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
    let tpl = mkx_b13.blocks[0].stmts.iter().find(|s| matches!(s.kind, StmtKind::Alloc { kind: AllocKind::Object { .. }, .. })).unwrap().clone();
    let create = Statement { kind: StmtKind::ArenaCreateDynamic { dst: dyn_l, parent: ArenaTarget::Root, scoped: false }, ..tpl.clone() };
    let root = Statement { kind: StmtKind::RegisterStrongRoot { owner: ArenaTarget::ResultSink, arena: dyn_l }, ..tpl };
    for s in &mut mkx_b13.blocks[0].stmts {
        if let StmtKind::Alloc { kind: AllocKind::Object { class }, arena, .. } = &mut s.kind {
            if class == "N" {
                *arena = ArenaTarget::Fresh(dyn_l.0);
            }
        }
    }
    let pos = mkx_b13.blocks[0].stmts.iter().position(|s| matches!(s.kind, StmtKind::Alloc { kind: AllocKind::Object { .. }, .. })).unwrap();
    mkx_b13.blocks[0].stmts.splice(pos..pos, [create, root]);
    let (sums_b13, _) = Summaries::of_checked(&bodies_b13, &tcx_b13).expect("edited B13 certifies");
    assert!(!sums_b13.envs.borrow().whole_rets.contains("mkx"), "plain enum with Dyn payload must still have whole_ret=false");
    // Mutation 100: `result_of` must NOT promote `Sink` from `stays` to `moves` when `res.stays` contains `Key::Old`.
    let (tcx_old, bodies_old) = build("fun main(): i32 { return 0 }");
    let sums_old = Summaries::of(&bodies_old, &tcx_old);
    let cx_old = make_ctx(bodies_old.iter().find(|b| b.name == "main").unwrap(), &tcx_old, None, &sums_old);
    assert!(!cx_old.env_outlives(&S::default(), Key::Old, Key::At(Own::Lex(RegionId(0)))), "Key::Old must never outlive Lex");
    assert!(!cx_old.env_outlives(&S::default(), Key::Old, Key::At(Own::Sink)), "Key::Old must never outlive Sink");
    let c_old = EnvContract {
        result: Some(Envs { moves: BTreeSet::new(), stays: BTreeSet::from([Key::At(Own::Sink), Key::Old]), refills: false }),
        whole_ret: true,
        ..EnvContract::default()
    };
    let r_old = cx_old.result_of(Some(&c_old), &[], None, Some(Key::At(Own::Dyn(Local(1)))), false, false);
    assert!(!r_old.moves.contains(&Key::At(Own::Dyn(Local(1)))), "must not promote Sink when res has Key::Old: {r_old:?}");

    // 2. Edited MIR: `Some(N(5))` with `N` allocated in `ResultSink` (not `Dyn`) must NOT prove `whole_ret`.
    let b01 = std::fs::read_to_string(dir.join("B01_opt_leaf_inert.bork")).unwrap();
    let (tcx_e, mut bodies_e) = build(&b01);
    let mkx_e = bodies_e.iter_mut().find(|b| b.name == "mkx").unwrap();
    let mut edited = false;
    for s in mkx_e.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        if let StmtKind::Alloc { kind: AllocKind::Object { class }, arena, .. } = &mut s.kind {
            if class == "N" {
                *arena = ArenaTarget::ResultSink;
                edited = true;
            }
        }
    }
    assert!(edited, "expected N allocation in B01::mkx");
    let (sums_e, _) = Summaries::of_checked(&bodies_e, &tcx_e).expect("edited B01 certifies");
    assert!(!sums_e.envs.borrow().whole_rets.contains("mkx"), "ResultSink payload must not prove whole_ret");

    // 3. C5 rejects tampered `whole_rets` and tampered class `whole_ret`.
    let bad_wr = sums_e.clone();
    bad_wr.envs.borrow_mut().tamper_whole_rets_insert("mkx".into());
    assert!(certify::check_program_c5(&bodies_e, &tcx_e, &bad_wr, None).is_some(), "C5 must reject tampered whole_rets");

    let cls_src = "\
class N { id: i32 }\n\
fun make_n(f: () -> N?): N? { return f() }\n\
fun main(): i32 {\n\
    val bad: () -> N? = { -> Some(N(5)) }\n\
    val x = make_n(bad)\n\
    return if val y = x { y.id } else { 0 }\n\
}\n";
    let (tcx_c, mut bodies_c) = build(cls_src);
    let mut edited_c = false;
    for s in bodies_c.iter_mut().filter(|b| b.name.contains("closure")).flat_map(|b| &mut b.blocks).flat_map(|b| &mut b.stmts) {
        if let StmtKind::Alloc { kind: AllocKind::Object { class }, arena, .. } = &mut s.kind {
            if class == "N" {
                *arena = ArenaTarget::ResultSink;
                edited_c = true;
            }
        }
    }
    assert!(edited_c, "expected N allocation in closure");
    let (sums_c, _) = Summaries::of_checked(&bodies_c, &tcx_c).expect("cls_src certifies");
    let (ci, _) = *sums_c.envs.borrow().class_of.values().next().expect("closure class");
    assert!(!sums_c.envs.borrow().class[ci as usize].0.whole_ret, "class contract must have whole_ret=false");
    let bad_cls = sums_c.clone();
    bad_cls.envs.borrow_mut().tamper_class_whole_ret_true(ci as usize);
    assert!(certify::check_program_c5(&bodies_c, &tcx_c, &bad_cls, None).is_some(), "C5 must reject tampered class whole_ret");

    // 4. Monotonicity: dropping `whole_ret` on `B12_opt_in_fn_param_direct` (where `main` calls `mkx` directly) only adds refusals.
    let b12 = std::fs::read_to_string(dir.join("B12_opt_in_fn_param_direct.bork")).unwrap();
    let (tcx_b, bodies_b) = build(&b12);
    let (sums_b, _) = Summaries::of_checked(&bodies_b, &tcx_b).expect("B12 certifies");
    let (_, base_e2d) = run_e2d(&bodies_b, &tcx_b, &sums_b);
    assert!(base_e2d.is_empty(), "B12 must pass with whole_ret: {base_e2d:?}");
    let dropped_b = sums_b.clone();
    dropped_b.envs.borrow_mut().drop_d9_props(false, true);
    let (_, drop_e2d) = run_e2d(&bodies_b, &tcx_b, &dropped_b);
    assert!(!drop_e2d.is_empty(), "dropping whole_ret must refuse B12");
}

#[test]
fn pr4_review_whole_ret_cfg_alias_call_and_invalidation() {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/mir/data/573/d9/sources");
    // 1. Alias mutation (`val a = h; a.n = n; return h`) must invalidate `h` (`whole_ret == false`, CodeRabbit Thread 5).
    //    First prove the same `mkx` shape WITH a local `N(6)` (valid store) DOES prove `whole_ret == true`,
    //    so mutation 107 (dropping `taint_all` on failed alias store) flips the assertion.
    let alias_ok_src = "\
class N { id: i32 }\n\
class M { n: N }\n\
fun mkx(): M? {\n\
    val m = M(N(5))\n\
    val a = move m\n\
    a.n = N(6)\n\
    return Some(a)\n\
}\n\
fun main(): i32 {\n\
    var q: () -> i32 = { -> 0 }\n\
    if (true) {\n\
        val t = mkx()\n\
        val g = move (t) { -> if val y = t { y.n.id } else { 0 } }\n\
        q = move g\n\
    }\n\
    return q()\n\
}\n";
    let (tcx_ao, bodies_ao) = build(alias_ok_src);
    let (sums_ao, _) = Summaries::of_checked(&bodies_ao, &tcx_ao).expect("alias ok certifies");
    assert!(sums_ao.envs.borrow().whole_rets.contains("mkx"), "valid alias store must keep whole_ret=true");
    // Now test `val a = m; a.n = move ext; return Some(m)` directly on MIR (since Bork ownership moves `m` into `a`),
    // cloning `m`'s handle into `a` so `a.n = move ext` writes through an alias while `Some(m)` returns the original local.
    let alias_src = "\
class N { id: i32 }\n\
class M { n: N }\n\
fun mkx(ext: N): M? {\n\
    val m = M(N(5))\n\
    m.n = move ext\n\
    return Some(m)\n\
}\n\
fun main(): i32 {\n\
    var q: () -> i32 = { -> 0 }\n\
    if (true) {\n\
        val t = mkx(N(9))\n\
        val g = move (t) { -> if val y = t { y.n.id } else { 0 } }\n\
        q = move g\n\
    }\n\
    return q()\n\
}\n";
    let (tcx_a, mut bodies_a) = build(alias_src);
    {
        let mkx_a = bodies_a.iter_mut().find(|b| b.name == "mkx").unwrap();
        let m_local = mkx_a.locals.iter().enumerate().find(|(_, d)| d.name.as_deref() == Some("m")).map(|(i, _)| Local(i as u32)).unwrap();
        let m_ty = mkx_a.locals[m_local.0 as usize].ty;
        let a_local = Local(mkx_a.locals.len() as u32);
        mkx_a.locals.push(LocalDecl { ty: m_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let stmts = &mut mkx_a.blocks[0].stmts;
        let store_pos = stmts.iter().position(|s| matches!(&s.kind, StmtKind::Assign(dst, _) if !dst.is_bare() && dst.local == m_local)).expect("m.n = ext store");
        let tpl = stmts[store_pos].clone();
        if let StmtKind::Assign(dst, _) = &mut stmts[store_pos].kind {
            dst.local = a_local;
        }
        stmts.insert(store_pos, Statement { kind: StmtKind::Assign(Place::local(a_local), Rvalue::Use(Operand::Copy(Place::local(m_local)))), ..tpl });
    }
    let unique_a: BTreeMap<&str, &Body> = bodies_a.iter().map(|b| (b.name.as_str(), b)).collect();
    assert!(!envs::compute_whole_rets_for_test(&unique_a, &tcx_a).contains("mkx"), "alias store of caller param must invalidate whole_ret");
    // End-to-end check: closure capturing `mkx(short_n)` cannot leave `if` region.
    let alias_e2e = "\
class N { id: i32 }\n\
class M { n: N }\n\
fun mkx(ext: N): M? {\n\
    val m = M(N(5))\n\
    val a = m\n\
    a.n = move ext\n\
    return Some(m)\n\
}\n\
fun main(): i32 {\n\
    var q: () -> i32 = { -> 0 }\n\
    if (true) {\n\
        val short = N(7)\n\
        val x = mkx(short)\n\
        val g = move (x) { -> if val y = x { y.n.id } else { 0 } }\n\
        q = move g\n\
    }\n\
    return q()\n\
}\n";
    let (tcx_ae, bodies_ae) = build(alias_e2e);
    assert!(verify_program(bodies_ae, &tcx_ae).is_err(), "alias-mutated mkx return must not outlive caller arg");

    // 2. Call mutation (`put(&rw m, ext)` and `put_ref(r, ext)`) must invalidate `whole_ret`.
    let call_src = "\
class N { id: i32 }\n\
class M { n: N }\n\
fun put(m: M, ext: N): i32 { m.n = move ext\n return 0 }\n\
fun mkx(ext: N): M? {\n\
    val m = M(N(5))\n\
    val z = put(m, ext)\n\
    return Some(m)\n\
}\n\
fun main(): i32 {\n\
    val x = mkx(N(9))\n\
    return if val y = x { y.n.id } else { 0 }\n\
}\n";
    let (tcx_c, bodies_c) = build(call_src);
    let (sums_c, _) = Summaries::of_checked(&bodies_c, &tcx_c).expect("call certifies");
    assert!(!sums_c.envs.borrow().whole_rets.contains("mkx"), "call with non-plain arg must invalidate whole_ret");

    // 3. Managed `Ref<M>` call arg must also invalidate `whole_ret`.
    let ref_call_src = "\
class N { id: i32 }\n\
class M { n: N }\n\
fun put_r(r: Ref<M>, ext: N): i32 { return 0 }\n\
fun mkx(ext: N): M? {\n\
    val m = M(N(5))\n\
    val r: Ref<M> = m\n\
    val z = put_r(r, ext)\n\
    return Some(m)\n\
}\n\
fun main(): i32 {\n\
    val x = mkx(N(9))\n\
    return if val y = x { y.n.id } else { 0 }\n\
}\n";
    let (tcx_rc, bodies_rc) = build(ref_call_src);
    let (sums_rc, _) = Summaries::of_checked(&bodies_rc, &tcx_rc).expect("ref call certifies");
    assert!(!sums_rc.envs.borrow().whole_rets.contains("mkx"), "call with Ref arg must invalidate whole_ret");

    // 4. Per-block `roots` at CFG join (mutation 106): branch 1 roots `d -> ResultSink`, branch 2 does NOT.
    //    `d` must NOT stay rooted after join -> `whole_ret == false`.
    let b01 = std::fs::read_to_string(dir.join("B01_opt_leaf_inert.bork")).unwrap();
    let (mut tcx_j, mut bodies_j) = build(&b01);
    let mkx_j = bodies_j.iter_mut().find(|b| b.name == "mkx").unwrap();
    let n_dyn = Local(mkx_j.locals.len() as u32);
    let unit_ty = tcx_j.unit();
    mkx_j.locals.push(LocalDecl { ty: unit_ty, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
    let mut b0 = mkx_j.blocks[0].clone();
    let tpl = b0.stmts.iter().find(|s| matches!(s.kind, StmtKind::Alloc { .. })).unwrap().clone();
    let alloc_n_pos = b0.stmts.iter().position(|s| matches!(s.kind, StmtKind::Alloc { kind: AllocKind::Object { .. }, .. })).unwrap();
    let alloc_n_local = match &b0.stmts[alloc_n_pos].kind {
        StmtKind::Alloc { dst, .. } => dst.local,
        _ => unreachable!(),
    };
    let mut b1 = Block { stmts: vec![], term: Some(Terminator { span: crate::Span::default(), node: None, kind: TermKind::Goto(BlockId(3)), region: RegionId(0) }) };
    let b2 = Block { stmts: vec![], term: Some(Terminator { span: crate::Span::default(), node: None, kind: TermKind::Goto(BlockId(3)), region: RegionId(0) }) };
    let mut b3 = Block { stmts: b0.stmts.split_off(alloc_n_pos), term: b0.term.take() };
    b0.stmts.push(Statement { kind: StmtKind::ArenaCreateDynamic { dst: n_dyn, parent: ArenaTarget::Root, scoped: false }, ..tpl.clone() });
    b0.term = Some(Terminator { span: crate::Span::default(), node: None, kind: TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) }, region: RegionId(0) });
    // Only branch 1 registers `ResultSink <- n_dyn`; branch 2 leaves `n_dyn` unrooted.
    b1.stmts.push(Statement { kind: StmtKind::RegisterStrongRoot { owner: ArenaTarget::ResultSink, arena: n_dyn }, ..tpl.clone() });
    // In `b3`, allocate `N` in `fresh(n_dyn)` and store into `Some` in `ResultSink`: requires `outlives(n_dyn, Sink)`.
    for s in &mut b3.stmts {
        if let StmtKind::Alloc { dst, kind: AllocKind::Object { .. }, arena } = &mut s.kind {
            if dst.local == alloc_n_local {
                *arena = ArenaTarget::Fresh(n_dyn.0);
            }
        }
    }
    mkx_j.blocks = vec![b0, b1, b2, b3];
    let (sums_j, _) = Summaries::of_checked(&bodies_j, &tcx_j).expect("join certifies");
    assert!(!sums_j.envs.borrow().whole_rets.contains("mkx"), "unrooted branch at CFG join must clear roots and refuse whole_ret");
    // Also verify block-reordering / body-order independence and `callers_of` re-enqueueing (mutation 113).
    // `a_mid` discards `z_top()` and returns `Some(M(N(5)))`; `z_top` returns `a_mid()`.
    // DFS starts at `a_mid`, producing postorder `[z_top, a_mid]`, so `z_top` is popped BEFORE `a_mid`
    // and can only prove `whole_ret=true` when `a_mid` re-enqueues `callers_of["a_mid"]`.
    let chain_src = "\
class N { id: i32 }\n\
class M { n: N }\n\
fun a_mid(k: i32): M? {\n    if (k > 0) { val _d = z_top(k - 1) }\n    return Some(M(N(5)))\n}\n\
fun z_top(k: i32): M? { return a_mid(k) }\n\
fun c_leaf(): M? { return Some(M(N(5))) }\n\
fun b_mid(): M? { return c_leaf() }\n\
fun a_top(): M? { return b_mid() }\n\
fun y_cyc2(k: i32): M? { return w_cyc1(k) }\n\
fun w_cyc1(k: i32): M? { return y_cyc2(k) }\n\
fun main(): i32 {\n var q: () -> i32 = { -> 1 }\n if (true) {\n val t = a_top()\n val g = move (t) { -> if val x = t { x.n.id } else { 0 } }\n q = move g\n }\n var q2: () -> i32 = { -> 1 }\n if (true) {\n val t2 = z_top(1)\n val g2 = move (t2) { -> if val x2 = t2 { x2.n.id } else { 0 } }\n q2 = move g2\n }\n val u = w_cyc1(1)\n val b = if val y = u { y.n.id } else { 0 }\n return q() + q2() + b }\n";
    let (tcx_ch, bodies_ch) = build(chain_src);
    let (sums_ch, _) = Summaries::of_checked(&bodies_ch, &tcx_ch).expect("chain certifies");
    let wr = &sums_ch.envs.borrow().whole_rets;
    assert!(wr.contains("a_top") && wr.contains("b_mid") && wr.contains("c_leaf"), "reverse-dep chain must prove all 3: {wr:?}");
    assert!(wr.contains("a_mid") && wr.contains("z_top"), "callers_of must re-enqueue z_top after a_mid proves whole_ret: {wr:?}");
    assert!(!wr.contains("w_cyc1") && !wr.contains("y_cyc2"), "pure cycle must stay whole_ret=false: {wr:?}");
    let mut rev_bodies = bodies_ch.clone();
    rev_bodies.reverse();
    let (sums_rev, _) = Summaries::of_checked(&rev_bodies, &tcx_ch).expect("rev chain certifies");
    assert_eq!(*wr, sums_rev.envs.borrow().whole_rets, "body order must not change whole_rets");

    // 5. `RegionExit`/`RegionReset` invalidation (mutation 109): object in `Dyn` rooted in `Lex(r0)`
    //    and `EnumSlot` in `Lex(r0)` prove `whole_ret=true` BEFORE `RegionReset(r0)` is inserted,
    //    and must turn `whole_ret=false` once `RegionReset(r0)` invalidates `Lex(r0)` and its rooted `Dyn`.
    let (mut tcx_rr, mut bodies_rr) = build(&b01);
    let mkx_rr = bodies_rr.iter_mut().find(|b| b.name == "mkx").unwrap();
    let d_rr = Local(mkx_rr.locals.len() as u32);
    let r_rr = Local(mkx_rr.locals.len() as u32 + 1);
    let unit_rr = tcx_rr.unit();
    mkx_rr.locals.push(LocalDecl { ty: unit_rr, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
    mkx_rr.locals.push(LocalDecl { ty: unit_rr, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
    let tpl_rr = mkx_rr.blocks[0].stmts.iter().find(|s| matches!(s.kind, StmtKind::Alloc { kind: AllocKind::Object { .. }, .. })).unwrap().clone();
    let pos_rr = mkx_rr.blocks[0].stmts.iter().position(|s| matches!(s.kind, StmtKind::Alloc { kind: AllocKind::Object { .. }, .. })).unwrap();
    let mut stmts_rr = mkx_rr.blocks[0].stmts.clone();
    let mut opt_local = None;
    for s in &mut stmts_rr {
        match &mut s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { .. }, arena, .. } => *arena = ArenaTarget::Fresh(d_rr.0),
            StmtKind::Alloc { dst, kind: AllocKind::EnumSlot { .. }, arena } => {
                *arena = ArenaTarget::Region(RegionId(0));
                opt_local = Some(dst.local);
            }
            _ => {}
        }
    }
    let opt_local = opt_local.expect("EnumSlot in B01::mkx");
    stmts_rr.splice(
        pos_rr..pos_rr,
        [
            Statement { kind: StmtKind::ArenaCreateDynamic { dst: d_rr, parent: ArenaTarget::Root, scoped: false }, ..tpl_rr.clone() },
            Statement { kind: StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d_rr }, ..tpl_rr.clone() },
        ],
    );
    let ret_pos = stmts_rr.iter().position(|s| matches!(s.kind, StmtKind::RegionExit(RegionId(0)))).unwrap();
    let ret_l = mkx_rr.ret;
    stmts_rr.insert(ret_pos, Statement { kind: StmtKind::CopyInto { dst: Place::local(ret_l), src: Place::local(opt_local), arena: ArenaTarget::ResultSink }, ..tpl_rr.clone() });
    mkx_rr.blocks[0].stmts = stmts_rr.clone();
    let unique_rr_ok: BTreeMap<&str, &Body> = bodies_rr.iter().map(|b| (b.name.as_str(), b)).collect();
    assert!(envs::compute_whole_rets_for_test(&unique_rr_ok, &tcx_rr).contains("mkx"), "before RegionReset(r0), Dyn rooted in Lex(r0) copied to Sink must prove whole_ret");
    // Now insert `RegionReset(r0)` strictly before `CopyInto(ret, opt, ResultSink)`.
    let mkx_rr = bodies_rr.iter_mut().find(|b| b.name == "mkx").unwrap();
    mkx_rr.blocks[0].stmts.insert(ret_pos, Statement { kind: StmtKind::RegionReset { region: RegionId(0), dst: r_rr }, ..tpl_rr });
    let unique_rr: BTreeMap<&str, &Body> = bodies_rr.iter().map(|b| (b.name.as_str(), b)).collect();
    assert!(!envs::compute_whole_rets_for_test(&unique_rr, &tcx_rr).contains("mkx"), "RegionReset(r0) must invalidate Dyn rooted in Lex(r0)");
}

#[test]
fn pr4_review_may_extend_hidden_slotview_and_unext_checks() {
    // 1. `Invoke.hidden` carrying `ObjectArena(arg)` marks `arg` in `may_extend` (mutation 110).
    let (tcx_h2, mut bodies_h2) = build(
        "class N { id: i32 }\nclass H { cb: () -> i32 }\nfun helper(): N { return N(5) }\nfun pass_hidden(q: &rw H): i32 { val x = helper()\n return x.id }\nfun main(): i32 { var h = H({ -> 1 })\n return pass_hidden(&rw h) }\n",
    );
    let q2 = {
        let m = bodies_h2.iter().find(|b| b.name == "pass_hidden").unwrap();
        m.locals.iter().enumerate().find(|(_, d)| d.name.as_deref() == Some("q")).map(|(i, _)| Local(i as u32)).unwrap()
    };
    let ph = bodies_h2.iter_mut().find(|b| b.name == "pass_hidden").unwrap();
    let mut patched = false;
    for blk in &mut ph.blocks {
        if let Some(TermKind::Call { hidden, .. }) = blk.term.as_mut().map(|t| &mut t.kind) {
            hidden.push(ArenaTarget::ObjectArena(q2));
            patched = true;
        }
    }
    assert!(patched, "must patch hidden sink");
    let (sums_h2, _) = Summaries::of_checked(&bodies_h2, &tcx_h2).expect("pass_hidden certifies");
    assert!(
        sums_h2.envs.borrow().by["pass_hidden"].0.may_extend.as_ref().is_some_and(|s| s.contains(&envs::ExtArg::Arg(0))),
        "Invoke.hidden ObjectArena(arg) must mark arg may_extend: {:?}",
        sums_h2.envs.borrow().by["pass_hidden"].0
    );

    // 2. `SlotView`/`SlotViewRw` alias propagation marks buffer arg in `may_extend` (mutation 111).
    let sv_src = "\
class N { id: i32 }\n\
fun keep(n: ArenaRef<N>): i32 { val r: ArenaRef<N> = n\n return 0 }\n\
fun view_ext(v: &Vec<ArenaRef<N>>, _f: () -> i32): i32 { val x = v[0]\n return keep(x) }\n\
fun main(): i32 { var v: Vec<ArenaRef<N>> = vecNew()\n val n: ArenaRef<N> = N(5)\n v.push(n)\n return view_ext(&v, { -> 0 }) }\n";
    let (mut tcx_sv, mut bodies_sv) = build(sv_src);
    {
        let ve = bodies_sv.iter_mut().find(|b| b.name == "view_ext").unwrap();
        let v_local = ve.locals.iter().enumerate().find(|(_, d)| d.name.as_deref() == Some("v")).map(|(i, _)| Local(i as u32)).unwrap();
        let x_local = ve.locals.iter().enumerate().find(|(_, d)| d.name.as_deref() == Some("x")).map(|(i, _)| Local(i as u32)).unwrap();
        let tpl = ve.blocks[0].stmts[0].clone();
        let unit_sv = tcx_sv.unit();
        let buf_local = Local(ve.locals.len() as u32);
        ve.locals.push(LocalDecl { ty: unit_sv, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let buf_place = Place { local: v_local, proj: vec![Proj::Deref, Proj::Field(0)] };
        // Build `buf = (*v).buf; x = SlotView(v, buf, 0); return keep(x)` directly so mutation 111 tests `SlotView` (not `Vec.get`).
        let mut new_stmts = vec![
            Statement { kind: StmtKind::Assign(Place::local(buf_local), Rvalue::Use(Operand::Copy(buf_place))), ..tpl.clone() },
            Statement {
                kind: StmtKind::Intrinsic {
                    dst: Some(Place::local(x_local)),
                    op: IntrinsicOp::SlotView,
                    args: vec![Operand::Copy(Place::local(v_local)), Operand::Copy(Place::local(buf_local)), Operand::Const(Const::Int(0))],
                    arena: None,
                },
                ..tpl
            },
        ];
        let ret_term = ve.blocks.iter().find_map(|b| b.term.as_ref().filter(|t| matches!(&t.kind, TermKind::Call { callee, .. } if callee == "keep"))).cloned().expect("call keep");
        let ret_blk = ve.blocks.iter().find_map(|b| b.term.as_ref().filter(|t| matches!(t.kind, TermKind::Return))).cloned().expect("return");
        new_stmts.shrink_to_fit();
        let mut call_t = ret_term;
        if let TermKind::Call { args, target, .. } = &mut call_t.kind {
            *args = vec![Operand::Copy(Place::local(x_local))];
            *target = Some(BlockId(1));
        }
        ve.blocks = vec![Block { stmts: new_stmts, term: Some(call_t) }, Block { stmts: vec![], term: Some(ret_blk) }];
    }
    let ve_body = bodies_sv.iter().find(|b| b.name == "view_ext").unwrap();
    assert!(
        ve_body.blocks.iter().flat_map(|b| &b.stmts).any(|s| matches!(s.kind, StmtKind::Intrinsic { op: IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw, .. })),
        "view_ext must emit SlotView/SlotViewRw: {ve_body:?}"
    );
    let (sums_sv, _) = Summaries::of_checked(&bodies_sv, &tcx_sv).expect("view_ext certifies");
    assert!(
        sums_sv.envs.borrow().by["view_ext"].0.may_extend.as_ref().is_some_and(|s| s.contains(&envs::ExtArg::Arg(0))),
        "SlotView alias passed to may_extend callee must mark Vec arg may_extend: {:?}",
        sums_sv.envs.borrow().by["view_ext"].0
    );

    // 3. `unextendable_roots` refuses `fixed_r` if `RegionReset(fixed_r)` appears in body (mutation 112).
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/mir/data/573/d9/sources");
    let a01 = std::fs::read_to_string(dir.join("A01_union_ok.bork")).unwrap();
    let (mut tcx_u, mut bodies_u) = build(&a01);
    let m_u = bodies_u.iter_mut().find(|b| b.name == "main").unwrap();
    let dummy = Local(m_u.locals.len() as u32);
    let unit_u = tcx_u.unit();
    m_u.locals.push(LocalDecl { ty: unit_u, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
    let tpl_u = m_u.blocks[0].stmts[0].clone();
    let root_rs: BTreeSet<RegionId> = m_u.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| match &s.kind {
        StmtKind::RegisterStrongRoot { owner: ArenaTarget::Current, .. } => Some(s.region),
        StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(r), .. } => Some(*r),
        _ => None,
    }).collect();
    assert!(!root_rs.is_empty(), "RegisterStrongRoot in A01 main");
    for rr in root_rs {
        m_u.blocks[0].stmts.insert(2, Statement { kind: StmtKind::RegionReset { region: rr, dst: dummy }, ..tpl_u.clone() });
    }
    let (sums_u, _) = Summaries::of_checked(&bodies_u, &tcx_u).expect("reset A01 certifies");
    let tab_u = sums_u.envs.borrow();
    let m_u_ro = bodies_u.iter().find(|b| b.name == "main").unwrap();
    assert!(envs::unextendable_roots_for_test(m_u_ro, &tcx_u, tab_u.meta_for(m_u_ro, &tcx_u).as_deref(), &tab_u).is_empty(), "RegionReset(fixed_r) must block unextendable_roots");

    // 4. `env_owner` poisoning: overwriting a closure local allocated in `ObjectArena(a)` with another closure
    //    must still mark `may_extend` on `a.cb = cl` (mutation 114).
    let own_poison_src = "\
class H { cb: () -> i32 }\n\
fun poison(a: H, b: H, cond: bool): i32 {\n\
    var cl: () -> i32 = { -> 1 }\n\
    if (cond) { cl = b.cb }\n\
    a.cb = move cl\n\
    return 0\n\
}\n\
fun main(): i32 {\n\
    val a = H({ -> 1 })\n\
    val b = H({ -> 2 })\n\
    return poison(a, b, true)\n\
}\n";
    let (tcx_op, bodies_op) = build(own_poison_src);
    let (sums_op, _) = Summaries::of_checked(&bodies_op, &tcx_op).expect("poison certifies");
    assert!(
        sums_op.envs.borrow().by["poison"].0.may_extend.as_ref().is_some_and(|s| s.contains(&envs::ExtArg::Arg(1))),
        "reassigned closure stored into a.cb must mark Arg(1) may_extend: {:?}",
        sums_op.envs.borrow().by["poison"].0
    );
}

#[test]
fn pr4_d9_scaling_tests() {
    fn run_chain(n: usize, reverse_names: bool) -> (usize, usize, f64) {
        let mut src = String::from("class N { id: i32 }\nclass M { n: N }\n");
        let name = |i: usize| if reverse_names { format!("f{:05}", n - 1 - i) } else { format!("f{:05}", i) };
        for i in 0..n - 1 {
            src.push_str(&format!("fun {}(): M? {{ return {}() }}\n", name(i), name(i + 1)));
        }
        src.push_str(&format!("fun {}(): M? {{ return Some(M(N(5))) }}\n", name(n - 1)));
        // Match `B00_mkq_opt`: capture `t` and escape `g` from `if (true)` so `mir::plan` allocates `M`/`N` dynamically.
        src.push_str(&format!("fun main(): i32 {{\n    var q: () -> i32 = {{ -> 1 }}\n    if (true) {{\n        val t = {}()\n        val g = move (t) {{ -> if val x = t {{ x.n.id }} else {{ 0 }} }}\n        q = move g\n    }}\n    return q()\n}}\n", name(0)));
        let (tcx, bodies) = build(&src);
        let unique: BTreeMap<&str, &Body> = bodies.iter().map(|b| (b.name.as_str(), b)).collect();
        envs::reset_d9_counters();
        let t0 = std::time::Instant::now();
        let wr = envs::compute_whole_rets_for_test(&unique, &tcx);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let c = envs::get_d9_counters();
        assert_eq!(wr.len(), n, "all {n} chain bodies must prove whole_ret");
        (c.whole_bodies, c.whole_stmts, ms)
    }
    for n in [100usize, 500, 1000] {
        let (wb_fwd, ws_fwd, ms_fwd) = run_chain(n, false);
        let (wb_rev, ws_rev, ms_rev) = run_chain(n, true);
        assert_eq!(wb_fwd, n, "forward chain must analyze each body once (N={n})");
        assert_eq!(wb_rev, n, "reverse-named chain must analyze each body once (N={n})");
        eprintln!("SCALE whole_ret_chain N={n}: fwd bodies={wb_fwd} stmts={ws_fwd} {ms_fwd:.2}ms | rev bodies={wb_rev} stmts={ws_rev} {ms_rev:.2}ms");
    }
    // Many dynamic arenas in one body: duplicate a single-arena MIR template N times so we measure `unextendable_roots` directly (not `mir::plan`).
    for n in [100usize, 500, 1000] {
        let (mut tcx, mut bodies) = build("class N { id: i32 }\nfun main(): i32 {\n    val r0: ArenaRef<N> = N(0)\n    return r0?.id ?: 0\n}\n");
        let unit_ty = tcx.unit();
        let m = bodies.iter_mut().find(|b| b.name == "main").unwrap();
        let tpl = m.blocks[0].stmts.iter().find(|s| matches!(s.kind, StmtKind::Alloc { kind: AllocKind::Object { .. }, .. })).unwrap().clone();
        let n_ty = match &tpl.kind {
            StmtKind::Alloc { dst, .. } => m.locals[dst.local.0 as usize].ty,
            _ => unreachable!(),
        };
        m.blocks[0].stmts.retain(|s| matches!(s.kind, StmtKind::RegionEnter(_) | StmtKind::RegionExit(_) | StmtKind::StorageLive(_) | StmtKind::StorageDead(_)));
        let insert_at = m.blocks[0].stmts.iter().position(|s| matches!(s.kind, StmtKind::RegionEnter(_))).unwrap() + 1;
        let mut added = Vec::with_capacity(n * 3);
        for _ in 0..n {
            let d = Local(m.locals.len() as u32);
            m.locals.push(LocalDecl { ty: unit_ty, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
            let o = Local(m.locals.len() as u32);
            m.locals.push(LocalDecl { ty: n_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
            added.push(Statement { kind: StmtKind::ArenaCreateDynamic { dst: d, parent: ArenaTarget::Root, scoped: false }, ..tpl.clone() });
            added.push(Statement { kind: StmtKind::RegisterStrongRoot { owner: ArenaTarget::Current, arena: d }, ..tpl.clone() });
            added.push(Statement { kind: StmtKind::Alloc { dst: Place::local(o), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d.0) }, ..tpl.clone() });
        }
        m.blocks[0].stmts.splice(insert_at..insert_at, added);
        let sums = Summaries::default();
        let tab = sums.envs.borrow();
        let m_ro = bodies.iter().find(|b| b.name == "main").unwrap();
        envs::reset_d9_counters();
        let t0 = std::time::Instant::now();
        let got = envs::unextendable_roots_for_test(m_ro, &tcx, None, &tab);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let c = envs::get_d9_counters();
        assert_eq!(c.unext_scans, 1, "must scan body exactly once regardless of arena count");
        assert_eq!(got.len(), n, "all {n} disjoint arenas must be proven unextendable");
        eprintln!(
            "SCALE unext_arenas N={n}: arenas={n} scans={} body_passes={} cfg_blocks={} cfg_edges={} stmts={} owner_updates={} {ms:.2}ms",
            c.unext_scans, c.unext_body_passes, c.unext_cfg_blocks, c.unext_cfg_edges, c.unext_stmts, c.unext_owner_updates
        );
    }
    // Many aliases & branches in one `whole_ret` function (guaranteed termination, no `steps > 500` cap).
    for n in [100usize, 500] {
        let mut src = String::from("class N { id: i32 }\nclass M { n: N }\nfun mkx(cond: bool): M? {\n    val x0 = M(N(1))\n");
        for i in 0..n {
            src.push_str(&format!("    val a{i} = move x{i}\n    val x{} = if (cond) {{ move a{i} }} else {{ move a{i} }}\n", i + 1));
        }
        src.push_str(&format!("    return Some(x{n})\n}}\nfun main(): i32 {{\n    var q: () -> i32 = {{ -> 1 }}\n    if (true) {{\n        val t = mkx(true)\n        val g = move (t) {{ -> if val y = t {{ y.n.id }} else {{ 0 }} }}\n        q = move g\n    }}\n    return q()\n}}\n"));
        let (tcx, bodies) = build(&src);
        let unique: BTreeMap<&str, &Body> = bodies.iter().map(|b| (b.name.as_str(), b)).collect();
        envs::reset_d9_counters();
        let t0 = std::time::Instant::now();
        let wr = envs::compute_whole_rets_for_test(&unique, &tcx);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let c = envs::get_d9_counters();
        assert!(wr.contains("mkx"), "alias/branch mkx (N={n}) must terminate and prove whole_ret");
        eprintln!("SCALE whole_ret_aliases N={n}: bodies={} stmts={} {ms:.2}ms", c.whole_bodies, c.whole_stmts);
    }
}

#[test]
#[ignore]
fn pr4_d9_scaling_10000_ignored() {
    let n = 10000usize;
    let mut src = String::from("class N { id: i32 }\nclass M { n: N }\n");
    for i in 0..n - 1 {
        src.push_str(&format!("fun f{i:05}(): M? {{ return f{:05}() }}\n", i + 1));
    }
    src.push_str(&format!("fun f{:05}(): M? {{ return Some(M(N(5))) }}\n", n - 1));
    src.push_str("fun main(): i32 {\n    var q: () -> i32 = { -> 1 }\n    if (true) {\n        val t = f00000()\n        val g = move (t) { -> if val x = t { x.n.id } else { 0 } }\n        q = move g\n    }\n    return q()\n}\n");
    let (tcx, bodies) = build(&src);
    let unique: BTreeMap<&str, &Body> = bodies.iter().map(|b| (b.name.as_str(), b)).collect();
    envs::reset_d9_counters();
    let t0 = std::time::Instant::now();
    let wr = envs::compute_whole_rets_for_test(&unique, &tcx);
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let c = envs::get_d9_counters();
    assert_eq!(wr.len(), n);
    assert_eq!(c.whole_bodies, n);
    eprintln!("SCALE whole_ret_chain N={n}: bodies={} stmts={} {ms:.2}ms", c.whole_bodies, c.whole_stmts);
}

fn vm_hwm_kb() -> usize {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

fn remap_block_order(body: &mut Body, perm: &[usize]) {
    let mut inv = vec![0usize; perm.len()];
    for (new_i, &old_i) in perm.iter().enumerate() {
        inv[old_i] = new_i;
    }
    let old_blocks = std::mem::take(&mut body.blocks);
    let mut slots: Vec<Option<Block>> = old_blocks.into_iter().map(Some).collect();
    body.blocks = perm
        .iter()
        .map(|&old_i| {
            let mut b = slots[old_i].take().expect("perm bijection");
            if let Some(t) = &mut b.term {
                match &mut t.kind {
                    TermKind::Goto(dst) => *dst = BlockId(inv[dst.0 as usize] as u32),
                    TermKind::Switch { cases, otherwise, .. } => {
                        for (_, dst) in cases {
                            *dst = BlockId(inv[dst.0 as usize] as u32);
                        }
                        *otherwise = BlockId(inv[otherwise.0 as usize] as u32);
                    }
                    _ => {}
                }
            }
            b
        })
        .collect();
}

#[test]
fn pr4_a2_b2_cfg_and_alias_scaling() {
    let filter_case = std::env::var("D9_SCALE_CASE").ok();
    let filter_n: Option<usize> = std::env::var("D9_SCALE_N").ok().and_then(|s| s.parse().ok());
    let should_run = |case: &str, n: usize| {
        filter_case.as_deref().is_none_or(|c| c == case) && filter_n.is_none_or(|x| x == n)
    };
    let ns: Vec<usize> = match filter_n {
        Some(n) => vec![n],
        None => vec![100, 500, 1000],
    };

    let (mut tcx_base, bodies_base) = build("class N { id: i32 }\nfun main(): i32 {\n    val r0: ArenaRef<N> = N(0)\n    return r0?.id ?: 0\n}\n");
    let unit_ty = tcx_base.unit();
    let main_base = bodies_base.iter().find(|b| b.name == "main").unwrap();
    let tpl_base = main_base.blocks[0].stmts.iter().find(|s| matches!(s.kind, StmtKind::Alloc { kind: AllocKind::Object { .. }, .. })).unwrap().clone();
    let n_ty = match &tpl_base.kind {
        StmtKind::Alloc { dst, .. } => main_base.locals[dst.local.0 as usize].ty,
        _ => unreachable!(),
    };
    let span = tpl_base.span;
    let sums = Summaries::default();
    let tab = sums.envs.borrow();
    let mk_term = |kind| Terminator { span, node: None, kind, region: RegionId(0) };
    let mk_stmt = |kind| Statement { kind, ..tpl_base.clone() };
    let mk_arena_block = |m: &mut Body, with_alias: Option<(Local, Local)>| -> (Local, Local, Vec<Statement>) {
        let d = Local(m.locals.len() as u32);
        m.locals.push(LocalDecl { ty: unit_ty, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        let o = Local(m.locals.len() as u32);
        m.locals.push(LocalDecl { ty: n_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let mut stmts = vec![
            mk_stmt(StmtKind::ArenaCreateDynamic { dst: d, parent: ArenaTarget::Root, scoped: false }),
            mk_stmt(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Current, arena: d }),
            mk_stmt(StmtKind::Alloc { dst: Place::local(o), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d.0) }),
        ];
        if let Some((dst, src)) = with_alias {
            stmts.push(mk_stmt(StmtKind::Move { dst: Place::local(dst), src: Place::local(src) }));
        }
        (d, o, stmts)
    };

    // 1. Long linear chain of N CFG blocks, each holding a dynamic arena (plus optional tail loop check).
    for &n in &ns {
        if !should_run("a2_chain", n) {
            continue;
        }
        let mut m = main_base.clone();
        m.blocks.clear();
        m.blocks.push(Block { stmts: vec![mk_stmt(StmtKind::RegionEnter(RegionId(0)))], term: Some(mk_term(TermKind::Goto(BlockId(1)))) });
        for i in 0..n {
            let (_, _, stmts) = mk_arena_block(&mut m, None);
            m.blocks.push(Block { stmts, term: Some(mk_term(TermKind::Goto(BlockId((i + 2) as u32)))) });
        }
        m.blocks.push(Block { stmts: vec![mk_stmt(StmtKind::RegionExit(RegionId(0)))], term: Some(mk_term(TermKind::Return)) });
        envs::reset_d9_counters();
        let t0 = std::time::Instant::now();
        let got = envs::unextendable_roots_for_test(&m, &tcx_base, None, &tab);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let c = envs::get_d9_counters();
        assert_eq!(got.len(), n);
        assert_eq!(c.unext_body_passes, 3);
        assert!(c.unext_cfg_blocks <= m.blocks.len());
        assert!(c.unext_cfg_edges <= n);
        eprintln!(
            "SCALE a2_chain N={n}: scans={} body_passes={} cfg_blocks={} cfg_edges={} stmts={} owner_updates={} {ms:.2}ms hwm_kb={}",
            c.unext_scans, c.unext_body_passes, c.unext_cfg_blocks, c.unext_cfg_edges, c.unext_stmts, c.unext_owner_updates, vm_hwm_kb()
        );
    }

    // 2. N diamond branches & joins (each stage splits into left/right arenas and rejoins).
    for &n in &ns {
        if !should_run("a2_diamond", n) {
            continue;
        }
        let mut m = main_base.clone();
        m.blocks.clear();
        m.blocks.push(Block { stmts: vec![mk_stmt(StmtKind::RegionEnter(RegionId(0)))], term: Some(mk_term(TermKind::Goto(BlockId(1)))) });
        for i in 0..n {
            let head = 1 + i * 3;
            let left = head + 1;
            let right = head + 2;
            let next = head + 3;
            let (_, _, l_stmts) = mk_arena_block(&mut m, None);
            let (_, _, r_stmts) = mk_arena_block(&mut m, None);
            m.blocks.push(Block {
                stmts: vec![],
                term: Some(mk_term(TermKind::Switch {
                    value: Operand::Const(Const::Bool(true)),
                    cases: vec![(1, BlockId(left as u32))],
                    otherwise: BlockId(right as u32),
                })),
            });
            m.blocks.push(Block { stmts: l_stmts, term: Some(mk_term(TermKind::Goto(BlockId(next as u32)))) });
            m.blocks.push(Block { stmts: r_stmts, term: Some(mk_term(TermKind::Goto(BlockId(next as u32)))) });
        }
        m.blocks.push(Block { stmts: vec![mk_stmt(StmtKind::RegionExit(RegionId(0)))], term: Some(mk_term(TermKind::Return)) });
        envs::reset_d9_counters();
        let t0 = std::time::Instant::now();
        let got = envs::unextendable_roots_for_test(&m, &tcx_base, None, &tab);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let c = envs::get_d9_counters();
        assert_eq!(got.len(), 2 * n);
        assert_eq!(c.unext_body_passes, 3);
        assert!(c.unext_cfg_blocks <= m.blocks.len());
        eprintln!(
            "SCALE a2_diamond N={n}: arenas={} scans={} body_passes={} cfg_blocks={} cfg_edges={} stmts={} owner_updates={} {ms:.2}ms hwm_kb={}",
            2 * n, c.unext_scans, c.unext_body_passes, c.unext_cfg_blocks, c.unext_cfg_edges, c.unext_stmts, c.unext_owner_updates, vm_hwm_kb()
        );
    }

    // 3. Reverse-order alias dependency chain across N blocks (`x_0 <- x_1 <- ... <- x_{N-1} <- d0`).
    for &n in &ns {
        if !should_run("a2_alias_rev", n) {
            continue;
        }
        let mut m = main_base.clone();
        m.blocks.clear();
        let mut xs = Vec::with_capacity(n);
        for _ in 0..n {
            let x = Local(m.locals.len() as u32);
            m.locals.push(LocalDecl { ty: n_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
            xs.push(x);
        }
        let d0 = Local(m.locals.len() as u32);
        m.locals.push(LocalDecl { ty: unit_ty, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        m.blocks.push(Block { stmts: vec![mk_stmt(StmtKind::RegionEnter(RegionId(0)))], term: Some(mk_term(TermKind::Goto(BlockId(1)))) });
        for i in 0..n - 1 {
            m.blocks.push(Block {
                stmts: vec![mk_stmt(StmtKind::Move { dst: Place::local(xs[i]), src: Place::local(xs[i + 1]) })],
                term: Some(mk_term(TermKind::Goto(BlockId((i + 2) as u32)))),
            });
        }
        m.blocks.push(Block {
            stmts: vec![
                mk_stmt(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
                mk_stmt(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Current, arena: d0 }),
                mk_stmt(StmtKind::Alloc { dst: Place::local(xs[n - 1]), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d0.0) }),
            ],
            term: Some(mk_term(TermKind::Goto(BlockId((n + 1) as u32)))),
        });
        m.blocks.push(Block { stmts: vec![mk_stmt(StmtKind::RegionExit(RegionId(0)))], term: Some(mk_term(TermKind::Return)) });
        envs::reset_d9_counters();
        let t0 = std::time::Instant::now();
        let got = envs::unextendable_roots_for_test(&m, &tcx_base, None, &tab);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let c = envs::get_d9_counters();
        assert_eq!(got.len(), 1);
        assert_eq!(c.unext_body_passes, 3);
        assert!(c.unext_cfg_blocks <= m.blocks.len());
        eprintln!(
            "SCALE a2_alias_rev N={n}: scans={} body_passes={} cfg_blocks={} cfg_edges={} stmts={} owner_updates={} {ms:.2}ms hwm_kb={}",
            c.unext_scans, c.unext_body_passes, c.unext_cfg_blocks, c.unext_cfg_edges, c.unext_stmts, c.unext_owner_updates, vm_hwm_kb()
        );
    }

    // 4. Same CFG (N blocks, arenas + reverse aliases) under 3 admissible block orders (fwd, rev-interior, interleaved).
    for &n in &ns {
        if !should_run("a2_orders", n) {
            continue;
        }
        let mut base_m = main_base.clone();
        base_m.blocks.clear();
        let mut xs = Vec::with_capacity(n);
        for _ in 0..n {
            let x = Local(base_m.locals.len() as u32);
            base_m.locals.push(LocalDecl { ty: n_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
            xs.push(x);
        }
        let d0 = Local(base_m.locals.len() as u32);
        base_m.locals.push(LocalDecl { ty: unit_ty, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        base_m.blocks.push(Block { stmts: vec![mk_stmt(StmtKind::RegionEnter(RegionId(0)))], term: Some(mk_term(TermKind::Goto(BlockId(1)))) });
        for i in 0..n - 1 {
            let (_, _, mut stmts) = mk_arena_block(&mut base_m, Some((xs[i], xs[i + 1])));
            base_m.blocks.push(Block { stmts: std::mem::take(&mut stmts), term: Some(mk_term(TermKind::Goto(BlockId((i + 2) as u32)))) });
        }
        base_m.blocks.push(Block {
            stmts: vec![
                mk_stmt(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
                mk_stmt(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Current, arena: d0 }),
                mk_stmt(StmtKind::Alloc { dst: Place::local(xs[n - 1]), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d0.0) }),
            ],
            term: Some(mk_term(TermKind::Goto(BlockId((n + 1) as u32)))),
        });
        base_m.blocks.push(Block { stmts: vec![mk_stmt(StmtKind::RegionExit(RegionId(0)))], term: Some(mk_term(TermKind::Return)) });
        let total = base_m.blocks.len();
        let fwd: Vec<usize> = (0..total).collect();
        let mut rev = vec![0];
        rev.extend((1..total - 1).rev());
        rev.push(total - 1);
        let mut inter = vec![0];
        inter.extend((1..total - 1).filter(|i| i % 2 == 1));
        inter.extend((1..total - 1).filter(|i| i % 2 == 0));
        inter.push(total - 1);
        let mut expected = None;
        for (label, perm) in [("fwd", fwd), ("rev", rev), ("interleaved", inter)] {
            let mut m = base_m.clone();
            remap_block_order(&mut m, &perm);
            envs::reset_d9_counters();
            let t0 = std::time::Instant::now();
            let got = envs::unextendable_roots_for_test(&m, &tcx_base, None, &tab);
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            let c = envs::get_d9_counters();
            if let Some(exp) = &expected {
                assert_eq!(&got, exp, "block order {label} must yield identical unextendable_roots");
            } else {
                assert_eq!(got.len(), n);
                expected = Some(got);
            }
            assert_eq!(c.unext_body_passes, 3);
            assert!(c.unext_cfg_blocks <= m.blocks.len());
            eprintln!(
                "SCALE a2_orders[{label}] N={n}: scans={} body_passes={} cfg_blocks={} cfg_edges={} stmts={} owner_updates={} {ms:.2}ms hwm_kb={}",
                c.unext_scans, c.unext_body_passes, c.unext_cfg_blocks, c.unext_cfg_edges, c.unext_stmts, c.unext_owner_updates, vm_hwm_kb()
            );
        }
    }

    // 5. B2 `invalidate_dyns` scaling on a chain of N dependent dynamic arenas + RegionReset(r0).
    let (mut tcx_b2, bodies_b2) = build("class N { id: i32 }\nfun mkx(): N? {\n    val x = N(1)\n    return Some(x)\n}\nfun main(): i32 {\n    val y = mkx()\n    return if val z = y { z.id } else { 0 }\n}\n");
    let unit_b2 = tcx_b2.unit();
    for &n in &ns {
        if !should_run("b2_inv_chain", n) {
            continue;
        }
        let mut m = bodies_b2.iter().find(|b| b.name == "mkx").unwrap().clone();
        let ret_ty = m.local(m.ret).unwrap().ty;
        let tpl = m.blocks[0].stmts[0].clone();
        let mk_s = |kind| Statement { kind, ..tpl.clone() };
        let mut stmts = vec![mk_s(StmtKind::RegionEnter(RegionId(0)))];
        let mut prev_owner = ArenaTarget::Region(RegionId(0));
        // Reserve arena locals in reverse order so BTreeMap iteration visits child before parent (worst-case wave count).
        let base_local = m.locals.len() as u32;
        for _ in 0..n {
            m.locals.push(LocalDecl { ty: unit_b2, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        }
        for i in (0..n).rev() {
            let d = Local(base_local + i as u32);
            let o = Local(m.locals.len() as u32);
            m.locals.push(LocalDecl { ty: ret_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
            stmts.push(mk_s(StmtKind::ArenaCreateDynamic { dst: d, parent: ArenaTarget::Root, scoped: false }));
            stmts.push(mk_s(StmtKind::RegisterStrongRoot { owner: prev_owner, arena: d }));
            stmts.push(mk_s(StmtKind::Alloc { dst: Place::local(o), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d.0) }));
            prev_owner = ArenaTarget::Fresh(d.0);
        }
        let dummy = Local(m.locals.len() as u32);
        m.locals.push(LocalDecl { ty: unit_b2, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        stmts.push(mk_s(StmtKind::RegionReset { region: RegionId(0), dst: dummy }));
        stmts.push(mk_s(StmtKind::RegionExit(RegionId(0))));
        m.blocks = vec![Block { stmts, term: Some(Terminator { span: tpl.span, node: None, kind: TermKind::Return, region: RegionId(0) }) }];
        let unique: BTreeMap<&str, &Body> = BTreeMap::from([("mkx", &m)]);
        envs::reset_d9_counters();
        let t0 = std::time::Instant::now();
        let wr = envs::compute_whole_rets_for_test(&unique, &tcx_b2);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let c = envs::get_d9_counters();
        assert!(!wr.contains("mkx"));
        assert_eq!(c.whole_inv_fast, n, "all N first-time ArenaCreateDynamic calls must hit fast-path");
        assert_eq!(c.whole_inv_passes, 2, "only the final RegionReset and RegionExit must run invalidate_dyns");
        eprintln!(
            "SCALE b2_inv_chain N={n}: bodies={} stmts={} inv_passes={} inv_checks={} inv_fast={} {ms:.2}ms hwm_kb={}",
            c.whole_bodies, c.whole_stmts, c.whole_inv_passes, c.whole_inv_checks, c.whole_inv_fast, vm_hwm_kb()
        );
    }

    // 5b. B2 `invalidate_dyns` scaling with real bottom-up arena recreations (must stay on full path).
    for &n in &ns {
        if !should_run("b2_inv_recreate", n) {
            continue;
        }
        let mut m = bodies_b2.iter().find(|b| b.name == "mkx").unwrap().clone();
        let ret_ty = m.local(m.ret).unwrap().ty;
        let tpl = m.blocks[0].stmts[0].clone();
        let mk_s = |kind| Statement { kind, ..tpl.clone() };
        let mut stmts = vec![mk_s(StmtKind::RegionEnter(RegionId(0)))];
        let mut prev_owner = ArenaTarget::Region(RegionId(0));
        let base_local = m.locals.len() as u32;
        for _ in 0..n {
            m.locals.push(LocalDecl { ty: unit_b2, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        }
        for i in (0..n).rev() {
            let d = Local(base_local + i as u32);
            let o = Local(m.locals.len() as u32);
            m.locals.push(LocalDecl { ty: ret_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
            stmts.push(mk_s(StmtKind::ArenaCreateDynamic { dst: d, parent: ArenaTarget::Root, scoped: false }));
            stmts.push(mk_s(StmtKind::RegisterStrongRoot { owner: prev_owner, arena: d }));
            stmts.push(mk_s(StmtKind::Alloc { dst: Place::local(o), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d.0) }));
            prev_owner = ArenaTarget::Fresh(d.0);
        }
        for i in 0..n {
            let d = Local(base_local + i as u32);
            stmts.push(mk_s(StmtKind::ArenaCreateDynamic { dst: d, parent: ArenaTarget::Root, scoped: false }));
        }
        let dummy = Local(m.locals.len() as u32);
        m.locals.push(LocalDecl { ty: unit_b2, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        stmts.push(mk_s(StmtKind::RegionReset { region: RegionId(0), dst: dummy }));
        stmts.push(mk_s(StmtKind::RegionExit(RegionId(0))));
        m.blocks = vec![Block { stmts, term: Some(Terminator { span: tpl.span, node: None, kind: TermKind::Return, region: RegionId(0) }) }];
        let unique: BTreeMap<&str, &Body> = BTreeMap::from([("mkx", &m)]);
        envs::reset_d9_counters();
        let t0 = std::time::Instant::now();
        let wr = envs::compute_whole_rets_for_test(&unique, &tcx_b2);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let c = envs::get_d9_counters();
        assert!(!wr.contains("mkx"));
        assert_eq!(c.whole_inv_fast, n, "only the first N creates hit fast-path");
        assert_eq!(c.whole_inv_passes, n - 1, "first N-1 bottom-up recreates scan non-empty st.roots");
        eprintln!(
            "SCALE b2_inv_recreate N={n}: bodies={} stmts={} inv_passes={} inv_checks={} inv_fast={} {ms:.2}ms hwm_kb={}",
            c.whole_bodies, c.whole_stmts, c.whole_inv_passes, c.whole_inv_checks, c.whole_inv_fast, vm_hwm_kb()
        );
    }

    // 6. Correctness tests for Tarjan SCC (self-loop, 2-node cycle, acyclic block), alias cycle + non-bare taint,
    //    and B2 `invalidate_dyns` cascading through a 3-deep `Dyn` chain on `RegionReset(r0)`.
    if filter_case.is_none() {
        let mut m = main_base.clone();
        m.blocks.clear();
        let (d_acyc, _, s_acyc) = mk_arena_block(&mut m, None);
        let (d_self, _, s_self) = mk_arena_block(&mut m, None);
        let (d_cyc_a, _, s_cyc_a) = mk_arena_block(&mut m, None);
        let (d_cyc_b, _, s_cyc_b) = mk_arena_block(&mut m, None);
        // bb0 (acyclic) -> bb1 (self-loop or goto bb2) -> bb2 <-> bb3 -> bb4 (exit)
        m.blocks.push(Block {
            stmts: [vec![mk_stmt(StmtKind::RegionEnter(RegionId(0)))], s_acyc].concat(),
            term: Some(mk_term(TermKind::Goto(BlockId(1)))),
        });
        m.blocks.push(Block {
            stmts: s_self,
            term: Some(mk_term(TermKind::Switch { value: Operand::Const(Const::Bool(false)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) })),
        });
        m.blocks.push(Block { stmts: s_cyc_a, term: Some(mk_term(TermKind::Goto(BlockId(3)))) });
        m.blocks.push(Block {
            stmts: s_cyc_b,
            term: Some(mk_term(TermKind::Switch { value: Operand::Const(Const::Bool(false)), cases: vec![(1, BlockId(2))], otherwise: BlockId(4) })),
        });
        m.blocks.push(Block { stmts: vec![mk_stmt(StmtKind::RegionExit(RegionId(0)))], term: Some(mk_term(TermKind::Return)) });
        let got_scc = envs::unextendable_roots_for_test(&m, &tcx_base, None, &tab);
        assert!(got_scc.contains_key(&d_acyc), "acyclic block arena must stay unextendable");
        assert!(!got_scc.contains_key(&d_self), "self-loop block arena must be rejected");
        assert!(!got_scc.contains_key(&d_cyc_a), "2-node cycle arena A must be rejected");
        assert!(!got_scc.contains_key(&d_cyc_b), "2-node cycle arena B must be rejected");

        // Alias cycle (`x <-> y`) + non-bare field store taint (`holder.0 = y`).
        let mut mc = main_base.clone();
        mc.blocks.clear();
        let x = Local(mc.locals.len() as u32);
        mc.locals.push(LocalDecl { ty: n_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let y = Local(mc.locals.len() as u32);
        mc.locals.push(LocalDecl { ty: n_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let (d_cyc_ok, _, mut sc_ok) = mk_arena_block(&mut mc, None);
        let (d_cyc_bad, _, mut sc_bad) = mk_arena_block(&mut mc, None);
        let o_ok = Local(d_cyc_ok.0 + 1);
        let o_bad = Local(d_cyc_bad.0 + 1);
        sc_ok.push(mk_stmt(StmtKind::Move { dst: Place::local(x), src: Place::local(o_ok) }));
        sc_ok.push(mk_stmt(StmtKind::Move { dst: Place::local(y), src: Place::local(x) }));
        sc_ok.push(mk_stmt(StmtKind::Move { dst: Place::local(x), src: Place::local(y) }));
        sc_bad.push(mk_stmt(StmtKind::Move { dst: Place::local(x), src: Place::local(o_bad) }));
        sc_bad.push(mk_stmt(StmtKind::Move { dst: Place::local(y), src: Place::local(x) }));
        sc_bad.push(mk_stmt(StmtKind::Move { dst: Place::local(x), src: Place::local(y) }));
        sc_bad.push(mk_stmt(StmtKind::Assign(Place { local: o_bad, proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place::local(y))))));
        mc.blocks.push(Block {
            stmts: [vec![mk_stmt(StmtKind::RegionEnter(RegionId(0)))], sc_ok, vec![mk_stmt(StmtKind::RegionExit(RegionId(0)))]].concat(),
            term: Some(mk_term(TermKind::Return)),
        });
        assert!(envs::unextendable_roots_for_test(&mc, &tcx_base, None, &tab).contains_key(&d_cyc_ok), "clean alias cycle must terminate and stay unextendable");
        mc.blocks[0].stmts = [vec![mk_stmt(StmtKind::RegionEnter(RegionId(0)))], sc_bad, vec![mk_stmt(StmtKind::RegionExit(RegionId(0)))]].concat();
        assert!(!envs::unextendable_roots_for_test(&mc, &tcx_base, None, &tab).contains_key(&d_cyc_bad), "tainted alias cycle must drop arena");

        // B2 `invalidate_dyns` BFS cascade: `d2 -> d1 -> d0 -> Lex(r0)`, leaf `Some(N)` in `d2` copied to `ResultSink`.
        let mut mb = bodies_b2.iter().find(|b| b.name == "mkx").unwrap().clone();
        let ret_ty = mb.local(mb.ret).unwrap().ty;
        let tpl = mb.blocks[0].stmts[0].clone();
        let mk_s = |kind| Statement { kind, ..tpl.clone() };
        let base_l = mb.locals.len() as u32;
        for _ in 0..3 {
            mb.locals.push(LocalDecl { ty: unit_b2, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        }
        let (d0, d1, d2) = (Local(base_l + 2), Local(base_l + 1), Local(base_l)); // reverse IDs force multi-wave on old impl
        let opt_l = Local(mb.locals.len() as u32);
        mb.locals.push(LocalDecl { ty: ret_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let dummy = Local(mb.locals.len() as u32);
        mb.locals.push(LocalDecl { ty: unit_b2, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        let mut stmts = vec![
            mk_s(StmtKind::RegionEnter(RegionId(0))),
            mk_s(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
            mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d0 }),
            mk_s(StmtKind::ArenaCreateDynamic { dst: d1, parent: ArenaTarget::Root, scoped: false }),
            mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Fresh(d0.0), arena: d1 }),
            mk_s(StmtKind::ArenaCreateDynamic { dst: d2, parent: ArenaTarget::Root, scoped: false }),
            mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Fresh(d1.0), arena: d2 }),
            mk_s(StmtKind::Alloc { dst: Place::local(opt_l), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d2.0) }),
        ];
        let copy_ret = mk_s(StmtKind::CopyInto { dst: Place::local(mb.ret), src: Place::local(opt_l), arena: ArenaTarget::ResultSink });
        let term = Some(Terminator { span: tpl.span, node: None, kind: TermKind::Return, region: RegionId(0) });
        mb.blocks = vec![Block { stmts: [stmts.clone(), vec![copy_ret.clone()]].concat(), term: term.clone() }];
        assert!(envs::compute_whole_rets_for_test(&BTreeMap::from([("mkx", &mb)]), &tcx_b2).contains("mkx"), "live 3-deep chain must prove whole_ret");
        stmts.push(mk_s(StmtKind::RegionReset { region: RegionId(0), dst: dummy }));
        stmts.push(copy_ret);
        mb.blocks = vec![Block { stmts, term }];
        assert!(!envs::compute_whole_rets_for_test(&BTreeMap::from([("mkx", &mb)]), &tcx_b2).contains("mkx"), "RegionReset(r0) must cascade through 3-deep Dyn chain");
    }
}

#[test]
fn pr4_b2_first_create_fast_path() {
    let (mut tcx, bodies) = build(
        "class N { id: i32 }\n\
         fun leaf(): N? {\n    return Some(N(1))\n}\n\
         fun mkx(): N? {\n    val x = leaf()\n    return x\n}\n\
         fun main(): i32 {\n    val y = mkx()\n    return if val z = y { z.id } else { 0 }\n}\n",
    );
    let unit = tcx.unit();
    let leaf = bodies.iter().find(|b| b.name == "leaf").unwrap().clone();
    let mkx_base = bodies.iter().find(|b| b.name == "mkx").unwrap().clone();
    let ret_ty = mkx_base.local(mkx_base.ret).unwrap().ty;
    let tpl = mkx_base.blocks[0].stmts[0].clone();
    let mk_s = |kind| Statement { kind, ..tpl.clone() };
    let mk_t = |kind| Terminator { span: tpl.span, node: None, kind, region: RegionId(0) };
    let call_term = mkx_base
        .blocks
        .iter()
        .filter_map(|b| b.term.as_ref())
        .find(|t| matches!(t.kind, TermKind::Call { ref callee, .. } if callee == "leaf"))
        .unwrap()
        .clone();
    let run_mkx = |m: &Body| {
        let unique = BTreeMap::from([("leaf", &leaf), ("mkx", m)]);
        envs::reset_d9_counters();
        let wr = envs::compute_whole_rets_for_test(&unique, &tcx);
        (wr.contains("mkx"), envs::get_d9_counters())
    };
    let run_mkx_only = |m: &Body| {
        let unique = BTreeMap::from([("mkx", m)]);
        envs::reset_d9_counters();
        let wr = envs::compute_whole_rets_for_test(&unique, &tcx);
        (wr.contains("mkx"), envs::get_d9_counters())
    };
    let push_dyn = |m: &mut Body| -> Local {
        let l = Local(m.locals.len() as u32);
        m.locals.push(LocalDecl { ty: unit, kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: RegionId(0) });
        l
    };
    let push_opt = |m: &mut Body| -> Local {
        let l = Local(m.locals.len() as u32);
        m.locals.push(LocalDecl { ty: ret_ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        l
    };

    // 1. Multiple fresh, independent dynamic arenas skip invalidate_dyns completely.
    {
        let mut m = mkx_base.clone();
        let mut stmts = vec![mk_s(StmtKind::RegionEnter(RegionId(0)))];
        let mut last_opt = None;
        for _ in 0..20 {
            let d = push_dyn(&mut m);
            let o = push_opt(&mut m);
            stmts.push(mk_s(StmtKind::ArenaCreateDynamic { dst: d, parent: ArenaTarget::Root, scoped: false }));
            stmts.push(mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d }));
            stmts.push(mk_s(StmtKind::Alloc { dst: Place::local(o), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d.0) }));
            last_opt = Some(o);
        }
        stmts.push(mk_s(StmtKind::CopyInto { dst: Place::local(m.ret), src: Place::local(last_opt.unwrap()), arena: ArenaTarget::ResultSink }));
        m.blocks = vec![Block { stmts, term: Some(mk_t(TermKind::Return)) }];
        let (is_whole, c) = run_mkx_only(&m);
        assert!(is_whole, "independent fresh arenas rooted in r0 must prove whole_ret");
        assert_eq!(c.whole_inv_fast, 20, "all 20 fresh creates must use fast-path");
        assert_eq!(c.whole_inv_passes, 0, "fresh creates must not scan roots or locals");
        assert_eq!(c.whole_inv_checks, 0, "fresh creates must perform zero invalidation checks");
    }

    // 2a. Recreating the same arena runs full invalidation and kills live objects in it.
    {
        let mut m = mkx_base.clone();
        let d0 = push_dyn(&mut m);
        let opt = push_opt(&mut m);
        m.blocks = vec![Block {
            stmts: vec![
                mk_s(StmtKind::RegionEnter(RegionId(0))),
                mk_s(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
                mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d0 }),
                mk_s(StmtKind::Alloc { dst: Place::local(opt), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d0.0) }),
                mk_s(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
                mk_s(StmtKind::CopyInto { dst: Place::local(m.ret), src: Place::local(opt), arena: ArenaTarget::ResultSink }),
            ],
            term: Some(mk_t(TermKind::Return)),
        }];
        let (is_whole, c) = run_mkx_only(&m);
        assert!(!is_whole, "recreating d0 must invalidate opt allocated in d0");
        assert_eq!(c.whole_inv_fast, 1);
        assert!(c.whole_inv_checks > 0, "recreating d0 must execute invalidate_dyns");
    }

    // 2b. Adversarial/malformed MIR referencing Fresh(d) or RegisterStrongRoot(arena: d) before ArenaCreateDynamic(d),
    //     plus out-of-bounds Local(999), must never take the fast-path.
    for case in ["alloc_fresh", "root_owner_fresh", "root_arena", "copy_fresh", "call_hidden_fresh", "oob_local"] {
        let mut m = mkx_base.clone();
        let d0 = if case == "oob_local" { Local(999) } else { push_dyn(&mut m) };
        let d1 = push_dyn(&mut m);
        let opt = push_opt(&mut m);
        let seed = push_opt(&mut m);
        let copy_ret = mk_s(StmtKind::CopyInto { dst: Place::local(m.ret), src: Place::local(opt), arena: ArenaTarget::ResultSink });
        let create_d0 = mk_s(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false });
        m.blocks = match case {
            "alloc_fresh" | "oob_local" => vec![Block {
                stmts: vec![
                    mk_s(StmtKind::RegionEnter(RegionId(0))),
                    mk_s(StmtKind::Alloc { dst: Place::local(opt), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d0.0) }),
                    create_d0,
                    copy_ret,
                ],
                term: Some(mk_t(TermKind::Return)),
            }],
            "root_owner_fresh" => vec![Block {
                stmts: vec![
                    mk_s(StmtKind::RegionEnter(RegionId(0))),
                    mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Fresh(d0.0), arena: d1 }),
                    mk_s(StmtKind::Alloc { dst: Place::local(opt), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d1.0) }),
                    create_d0,
                    copy_ret,
                ],
                term: Some(mk_t(TermKind::Return)),
            }],
            "root_arena" => vec![Block {
                stmts: vec![
                    mk_s(StmtKind::RegionEnter(RegionId(0))),
                    mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d0 }),
                    mk_s(StmtKind::Alloc { dst: Place::local(opt), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d0.0) }),
                    create_d0,
                    copy_ret,
                ],
                term: Some(mk_t(TermKind::Return)),
            }],
            "copy_fresh" => vec![Block {
                stmts: vec![
                    mk_s(StmtKind::RegionEnter(RegionId(0))),
                    mk_s(StmtKind::Alloc { dst: Place::local(seed), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Region(RegionId(0)) }),
                    mk_s(StmtKind::CopyInto { dst: Place::local(opt), src: Place::local(seed), arena: ArenaTarget::Fresh(d0.0) }),
                    create_d0,
                    copy_ret,
                ],
                term: Some(mk_t(TermKind::Return)),
            }],
            "call_hidden_fresh" => {
                let mut call = call_term.clone();
                if let TermKind::Call { hidden, dest, target, .. } = &mut call.kind {
                    *hidden = vec![ArenaTarget::Fresh(d0.0)];
                    *dest = Place::local(opt);
                    *target = Some(BlockId(1));
                }
                vec![
                    Block { stmts: vec![mk_s(StmtKind::RegionEnter(RegionId(0)))], term: Some(call) },
                    Block { stmts: vec![create_d0, copy_ret], term: Some(mk_t(TermKind::Return)) },
                ]
            }
            _ => unreachable!(),
        };
        let (is_whole, c) = if case == "call_hidden_fresh" { run_mkx(&m) } else { run_mkx_only(&m) };
        assert!(!is_whole, "case {case}: ArenaCreateDynamic after prior reference must invalidate");
        assert_eq!(c.whole_inv_fast, 0, "case {case}: must never take fast-path");
        assert!(c.whole_inv_checks > 0, "case {case}: must run full invalidate_dyns");
    }

    // 3. Loop back-edge propagates seen_dyn so iteration 2 runs full invalidation.
    //    `d_keep` stays in `st.roots` across `d0` recreate so `whole_inv_passes` counts the scan directly.
    {
        let mut m = mkx_base.clone();
        let d_keep = push_dyn(&mut m);
        let d0 = push_dyn(&mut m);
        let opt = push_opt(&mut m);
        m.blocks = vec![
            Block {
                stmts: vec![
                    mk_s(StmtKind::RegionEnter(RegionId(0))),
                    mk_s(StmtKind::ArenaCreateDynamic { dst: d_keep, parent: ArenaTarget::Root, scoped: false }),
                    mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d_keep }),
                ],
                term: Some(mk_t(TermKind::Goto(BlockId(1)))),
            },
            Block {
                stmts: vec![
                    mk_s(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
                    mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d0 }),
                    mk_s(StmtKind::Alloc { dst: Place::local(opt), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d0.0) }),
                ],
                term: Some(mk_t(TermKind::Switch { value: Operand::Const(Const::Bool(false)), cases: vec![(1, BlockId(2))], otherwise: BlockId(3) })),
            },
            Block { stmts: vec![], term: Some(mk_t(TermKind::Goto(BlockId(1)))) },
            Block {
                stmts: vec![mk_s(StmtKind::CopyInto { dst: Place::local(m.ret), src: Place::local(opt), arena: ArenaTarget::ResultSink })],
                term: Some(mk_t(TermKind::Return)),
            },
        ];
        let (is_whole, c) = run_mkx_only(&m);
        assert!(is_whole, "loop allocating fresh opt after recreate in d0 stays whole_ret");
        assert_eq!(c.whole_inv_fast, 2, "first creation of d_keep and d0 each use fast-path once");
        assert!(c.whole_inv_passes >= 1, "second iteration after back-edge must run full invalidate_dyns");
    }

    // 4. CFG join of paths with different creation history keeps seen_dyn in BOTH block orders.
    //    A relay block on `b_with` ensures `bb_join` runs once with `seen_dyn[d0] == 0` before `b_with` arrives.
    for without_first in [false, true] {
        let mut m = mkx_base.clone();
        let d_keep = push_dyn(&mut m);
        let d0 = push_dyn(&mut m);
        let opt = push_opt(&mut m);
        let opt2 = push_opt(&mut m);
        let b_with = Block {
            stmts: vec![
                mk_s(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
                mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d0 }),
                mk_s(StmtKind::Alloc { dst: Place::local(opt), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d0.0) }),
            ],
            term: Some(mk_t(TermKind::Goto(BlockId(3)))),
        };
        let b_without = Block { stmts: vec![], term: Some(mk_t(TermKind::Goto(BlockId(3)))) };
        let b_join = Block {
            stmts: vec![
                mk_s(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
                mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d0 }),
                mk_s(StmtKind::Alloc { dst: Place::local(opt2), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d0.0) }),
                mk_s(StmtKind::CopyInto { dst: Place::local(m.ret), src: Place::local(opt2), arena: ArenaTarget::ResultSink }),
            ],
            term: Some(mk_t(TermKind::Return)),
        };
        let entry = Block {
            stmts: vec![
                mk_s(StmtKind::RegionEnter(RegionId(0))),
                mk_s(StmtKind::ArenaCreateDynamic { dst: d_keep, parent: ArenaTarget::Root, scoped: false }),
                mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d_keep }),
            ],
            term: Some(mk_t(TermKind::Switch { value: Operand::Const(Const::Bool(false)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) })),
        };
        m.blocks = if without_first {
            vec![entry, b_without, Block { stmts: vec![], term: Some(mk_t(TermKind::Goto(BlockId(4)))) }, b_join, b_with]
        } else {
            vec![entry, b_with, b_without, b_join]
        };
        let (is_whole, c) = run_mkx_only(&m);
        assert!(is_whole, "without_first={without_first}: opt2 freshly allocated after recreate stays whole_ret");
        assert!(c.whole_inv_passes >= 1, "without_first={without_first}: join must keep seen_dyn and run invalidate_dyns");
    }

    // 5. Recreating parent d0 cascades through d1 -> d2 and invalidates opt in d2.
    {
        let mut m = mkx_base.clone();
        let (d0, d1, d2) = (push_dyn(&mut m), push_dyn(&mut m), push_dyn(&mut m));
        let opt = push_opt(&mut m);
        m.blocks = vec![Block {
            stmts: vec![
                mk_s(StmtKind::RegionEnter(RegionId(0))),
                mk_s(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
                mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: d0 }),
                mk_s(StmtKind::ArenaCreateDynamic { dst: d1, parent: ArenaTarget::Root, scoped: false }),
                mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Fresh(d0.0), arena: d1 }),
                mk_s(StmtKind::ArenaCreateDynamic { dst: d2, parent: ArenaTarget::Root, scoped: false }),
                mk_s(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Fresh(d1.0), arena: d2 }),
                mk_s(StmtKind::Alloc { dst: Place::local(opt), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Fresh(d2.0) }),
                mk_s(StmtKind::ArenaCreateDynamic { dst: d0, parent: ArenaTarget::Root, scoped: false }),
                mk_s(StmtKind::CopyInto { dst: Place::local(m.ret), src: Place::local(opt), arena: ArenaTarget::ResultSink }),
            ],
            term: Some(mk_t(TermKind::Return)),
        }];
        let (is_whole, c) = run_mkx_only(&m);
        assert!(!is_whole, "recreating d0 must cascade through d1 -> d2 and invalidate opt");
        assert_eq!(c.whole_inv_fast, 3, "only the 3 initial creates hit fast-path");
        assert_eq!(c.whole_inv_passes, 1, "recreating d0 must run full cascading invalidation");
    }
}
