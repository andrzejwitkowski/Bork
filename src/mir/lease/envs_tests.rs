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
            assert!(!msg.message.starts_with("E2D"), "production leaked E2D diagnostic: {msg}");
            prod.push((b.name.clone(), msg.message));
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
    // 16 existing bools fill 16 bytes exactly; the 17th bool (`unmoved`) pads to 24 bytes (+8 B).
    // `envs` (24 B) replaces `local_env` (24 B) with zero net growth. PR 4 drops `flocal_env*` (-48 B, -2 bools -> <= 1656 B).
    assert_eq!(s_size, 1664, "unexpected S size: {s_size}");
}

#[test]
fn envs_algebra_laws() {
    let k1 = Key::At(Own::Lex(RegionId(0)));
    let k2 = Key::At(Own::Lex(RegionId(1)));
    let k3 = Key::Rest(0);
    let samples = [
        Envs::default(),
        Envs { moves: BTreeSet::from([k1]), stays: BTreeSet::new(), refills: false, legacy_local: false },
        Envs { moves: BTreeSet::new(), stays: BTreeSet::from([k1]), refills: false, legacy_local: false },
        Envs { moves: BTreeSet::from([k2]), stays: BTreeSet::from([k3]), refills: true, legacy_local: false },
        Envs { moves: BTreeSet::from([Key::Dead]), stays: BTreeSet::from([Key::Old]), refills: false, legacy_local: false },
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
    let mut dead = Envs { moves: BTreeSet::from([Key::Dead]), stays: BTreeSet::new(), refills: false, legacy_local: false };
    dead.forget(k1);
    assert!(dead.moves.contains(&Key::Dead));
    assert!(!dead.stays.contains(&Key::Old));
    dead.forget(Key::Dead);
    assert!(dead.stays.contains(&Key::Old));

    // `EnvContract` lattice laws: `Some ⊑ None`, `false ⊑ true`, subset ordering.
    let c_empty = EnvContract::default();
    let c_pair = EnvContract { keeps: Some(BTreeSet::from([(EFrom::Whole(0), EInto::Arg(1))])), result: Some(samples[1].clone()), unmoved: false };
    let c_unk = EnvContract { keeps: None, result: None, unmoved: true };
    assert!(c_pair.covers(&c_empty));
    assert!(!c_empty.covers(&c_pair));
    assert!(c_unk.covers(&c_pair));
    assert!(!c_pair.covers(&c_unk));
    assert!(c_unk.covers(&c_empty));
    let mut j = c_pair.clone();
    j.add(&EnvContract { keeps: Some(BTreeSet::new()), result: None, unmoved: false });
    assert!(j.keeps.is_some() && j.result.is_none());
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
        err.errors.iter().any(|e| e.message.contains("Conf: a closure environment from a local region is returned")),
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
