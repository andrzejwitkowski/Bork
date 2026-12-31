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
    ];
    let orders = [
        QueueOrder::Fifo,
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
            let snap = snapshot_tab(&sums.envs.borrow());
            if let Some((b_snap, b_prod, b_e2d)) = &baseline {
                assert_eq!(&snap, b_snap, "{name} {order:?} contract mismatch");
                assert_eq!(&prod, b_prod, "{name} {order:?} prod verdict mismatch");
                assert_eq!(&e2d, b_e2d, "{name} {order:?} e2d mismatch");
            } else {
                baseline = Some((snap, prod, e2d));
            }
            if order == QueueOrder::Fifo {
                let fresh = fresh_solve(&bodies, &tcx, &sums);
                let ft = fresh.envs.borrow();
                let zt = sums.envs.borrow();
                assert_eq!(ft.by.len(), zt.by.len(), "{name}: fresh missing contracts: ft={:?} zt={:?}", ft.by.keys(), zt.by.keys());
                for (bname, (fc, _)) in &ft.by {
                    let (zc, _) = zt.by.get(bname).expect("frozen entry");
                    assert!(zc.covers(fc), "{name}/{bname}: fresh {fc:?} not covered by frozen {zc:?}");
                }
                for (i, ((fc, _, fm), (zc, _, zm))) in ft.class.iter().zip(zt.class.iter()).enumerate() {
                    assert_eq!(fm, zm);
                    assert!(zc.covers(fc), "{name} class {i}: fresh {fc:?} not covered by frozen {zc:?}");
                }
                drop(ft);
                drop(zt);
                let (f_prod, _) = run_e2d(&bodies, &tcx, &fresh);
                assert_eq!(f_prod, baseline.as_ref().unwrap().1, "{name}: fresh vs frozen prod verdicts");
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
    let (tcx, bodies) = build(src);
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
    );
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
