//! Targeted unit and integration tests for #533 (E2b) PR 3: R3 lattice laws, weaker-root
//! propagation, `Pv::Many`, `Lex`/`scoped` limits, `Writes` algebra, C3/C4/C5 certification,
//! Phase C rollback, `can_reuse`, queue-order independence, and `Own::SlotHome` (U2).

use std::collections::{BTreeMap, BTreeSet};

use super::addressed::{edges_of, normalize_pv_for, Addressed, WriteVal, MAX_ADDR};
use super::buf_tests::{body_named, program_bodies};
use super::calls::{covers, CaptureWrite, Writes};
use super::certify::{
    self, fault_guard, order_guard, rollbacks, rollbacks_reset, QueueOrder, Rule, SolverFault,
};
use super::ends::{End, Ends};
use super::*;
use crate::mir::safepoint::{verify_executable_with, verify_program, verify_with_contracts};

fn by_sink() -> Root {
    Root::By(BTreeSet::from([Own::Sink]))
}

fn scope_nth(body: &mut Body, class: &str, k: usize) -> Local {
    let arena = body
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .filter_map(|s| match &s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { class: c }, arena: ArenaTarget::Fresh(n), .. } if c == class => Some(Local(*n)),
            _ => None,
        })
        .nth(k)
        .unwrap_or_else(|| panic!("no arena #{k} for {class} in {}", body.name));
    for s in body.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
        if let StmtKind::ArenaCreateDynamic { dst, parent, scoped } = &mut s.kind {
            if *dst == arena {
                *parent = ArenaTarget::Current;
                *scoped = true;
            }
        }
    }
    arena
}

fn owner_current(body: &mut Body, k: usize) {
    let mut stores = body.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()).filter_map(|s| match &mut s.kind {
        StmtKind::Ref(RefOp::Store { owner: owner @ ArenaTarget::Home(_), .. }) => Some(owner),
        _ => None,
    });
    *stores.nth(k).expect("a store owned by home(x)") = ArenaTarget::Current;
}

fn local_named(body: &Body, name: &str) -> Local {
    Local(body.locals.iter().position(|l| l.name.as_deref() == Some(name)).unwrap_or_else(|| panic!("no local `{name}`")) as u32)
}

fn single_ref_edge_ctx(src: &str) -> (TyCtx, Vec<Body>, Summaries, Local, Local, Local) {
    let (tcx, bodies) = program_bodies(src);
    let sums = Summaries::of(&bodies, &tcx);
    let main = body_named(&bodies, "main");
    let (a, v, n) = (local_named(main, "a"), local_named(main, "v"), local_named(main, "n"));
    (tcx, bodies, sums, a, v, n)
}

// --- Final addendum §1: weaker root of the same target

#[test]
fn a_weaker_root_of_the_same_target_reaches_what_a_closure_copies_it_to() {
    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(7)\n\
    var a: ArenaRef<N> = n\n\
    var v: ArenaRef<N> = n\n\
    val f = { -> v = a }\n\
    f()\n\
    if val x = v {\n\
        return x.id\n\
    }\n\
    return 0\n\
}\n";
    let (tcx, bodies, sums, a, v, _) = single_ref_edge_ctx(src);
    let main = body_named(&bodies, "main");
    let cx = make_ctx(main, &tcx, None, &sums);
    let arena = main
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .find_map(|s| match s.kind {
            StmtKind::ArenaCreateDynamic { dst, .. } => Some(dst),
            _ => None,
        })
        .expect("dynamic arena for N");

    let mk_state = |open: bool, a_root: Root, v_root: Root| {
        let mut st = S::default();
        st.addr_open = open;
        st.refs.insert(a, BTreeSet::from([Own::Dyn(arena)]));
        st.refs.insert(v, BTreeSet::from([Own::Dyn(arena)]));
        st.pv.insert(a, Pv::of_pairs(Some(BTreeMap::from([(arena, a_root)]))));
        st.pv.insert(v, Pv::of_pairs(Some(BTreeMap::from([(arena, v_root)]))));
        st
    };

    // Open path has `a = v = {n}` protected by `Sink`; closed path has `a = {n}` unrooted.
    let open = mk_state(true, by_sink(), by_sink());
    let closed = mk_state(false, Root::Unrooted, by_sink());
    let joined = cx.addressed.join(&open, &closed);
    assert_eq!(joined.pv[&v], Pv::of_pairs(Some(BTreeMap::from([(arena, Root::Unrooted)]))), "weaker root must propagate to v");

    // SP rejects a payload handle derived from `v` after the weaker root reaches it; with `Sink` on both paths, it stays protected.
    let x_obj = Local(main.locals.iter().position(|d| tcx.holds_object(d.ty) && !tcx.is_managed_ref(d.ty)).expect("non-Ref payload local") as u32);
    let mut sp_st = joined.clone();
    sp_st.pv.insert(x_obj, joined.pv[&v].clone());
    let mut sp_bad = Vec::new();
    cx.sp_check(&sp_st, &BTreeSet::from([x_obj]), "call", &mut |_, m| sp_bad.push(m), None);
    let both_rooted = cx.addressed.join(&open, &mk_state(false, by_sink(), by_sink()));
    let mut sp_ok_st = both_rooted.clone();
    sp_ok_st.pv.insert(x_obj, both_rooted.pv[&v].clone());
    let mut sp_ok = Vec::new();
    cx.sp_check(&sp_ok_st, &BTreeSet::from([x_obj]), "call", &mut |_, m| sp_ok.push(m), None);
    assert!(sp_bad.iter().any(|m| m.contains("has no protected strong root")), "{sp_bad:?}");
    assert!(sp_ok.is_empty(), "{sp_ok:?}");

    // A handcrafted `Solution` keeping stronger `pv(v)` while `pv(a)` is `Unrooted` fails C4.
    let mut synth = main.clone();
    let tpl = synth.blocks[0].term.as_ref().unwrap().clone();
    synth.blocks = vec![Block { stmts: vec![], term: Some(Terminator { kind: TermKind::Return, ..tpl }) }];
    // Keep one closure statement so `edges_of` sees `a -> v`.
    let cl_stmt = main.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }))).unwrap().clone();
    synth.blocks[0].stmts.push(cl_stmt);
    let cx_c4 = make_ctx(&synth, &tcx, None, &sums);
    let entry = mk_state(true, Root::Unrooted, by_sink());
    let mut sol = certify::solve(entry.clone(), &|i| cx_c4.succs(i), &|_, _, _| {}, &|i, s| cx_c4.edges(i, s), &|x, y| cx_c4.addressed.join(x, y));
    sol.insert_for_test(0, entry.clone());
    let err = certify::certify(&cx_c4, &entry, &sol, false).err().expect("stronger pv(v) must fail C4");
    assert_eq!(err.rule, Rule::C4, "{err:?}");
}

#[test]
fn grow_always_adds_unknown_end_even_without_growth() {
    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(1)\n\
    var a: ArenaRef<N> = n\n\
    var v: ArenaRef<N> = n\n\
    val f = { -> v = a }\n\
    f()\n\
    return if val x = v { x.id } else { 0 }\n\
}\n";
    let (tcx, bodies, sums, _, v, _) = single_ref_edge_ctx(src);
    let cx = make_ctx(body_named(&bodies, "main"), &tcx, None, &sums);
    let lex = Own::Lex(RegionId(0));
    let mut st = S::default();
    st.refs.insert(v, BTreeSet::from([lex]));
    st.carrier.insert(v, BTreeSet::from([End::Arena(lex), End::Pin(Local(5))]));
    st.pv.insert(v, Pv::of_pairs(Some(BTreeMap::new())));
    let same = WriteVal { tg: BTreeSet::from([lex]), old: BTreeSet::new(), pairs: Some(BTreeMap::new()) };
    assert!(!cx.addressed.grow(&mut st, v, &same), "identical fact must report no growth");
    assert!(st.carrier[&v].contains(&End::Arena(Own::AnyScoped)), "unknown_end must still be added: {:?}", st.carrier[&v]);
    assert!(st.carrier[&v].contains(&End::Pin(Local(5))), "existing Pin must survive");
}

#[test]
fn an_old_instance_mark_crosses_a_join() {
    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(1)\n\
    var a: ArenaRef<N> = n\n\
    var v: ArenaRef<N> = n\n\
    val f = { -> v = a }\n\
    f()\n\
    return if val x = v { x.id } else { 0 }\n\
}\n";
    let (tcx, bodies, sums, a, v, _) = single_ref_edge_ctx(src);
    let main = body_named(&bodies, "main");
    let cx = make_ctx(main, &tcx, None, &sums);
    let d = main.blocks.iter().flat_map(|b| &b.stmts).find_map(|s| match s.kind { StmtKind::ArenaCreateDynamic { dst, .. } => Some(dst), _ => None }).unwrap();

    // Closed path has `a` with `ref_old = {d}` and `Root::Old(None)`; open path has `a = v = {d}` current.
    let mut open = S::default();
    open.addr_open = true;
    for l in [a, v] {
        open.refs.insert(l, BTreeSet::from([Own::Dyn(d)]));
        open.pv.insert(l, Pv::of_pairs(Some(BTreeMap::from([(d, by_sink())]))));
    }
    let mut closed = S::default();
    closed.refs.insert(a, BTreeSet::from([Own::Dyn(d)]));
    closed.ref_old.insert(a, BTreeSet::from([d]));
    closed.pv.insert(a, Pv::of_pairs(Some(BTreeMap::from([(d, Root::Old(None))]))));

    let joined = cx.addressed.join(&open, &closed);
    assert!(joined.ref_old.get(&v).is_some_and(|s| s.contains(&d)), "ref_old must propagate to v: {:?}", joined.ref_old);
    assert_eq!(joined.pv[&v], Pv::of_pairs(Some(BTreeMap::from([(d, Root::Old(None))]))));

    // One-sided join where `a` is missing on `open` must also preserve `ref_old` from `closed` and propagate it.
    let mut open_missing = S::default();
    open_missing.addr_open = true;
    open_missing.refs.insert(v, BTreeSet::from([Own::Dyn(d)]));
    open_missing.pv.insert(v, Pv::of_pairs(Some(BTreeMap::from([(d, by_sink())]))));
    let joined_one = cx.addressed.join(&open_missing, &closed);
    assert!(joined_one.ref_old.get(&a).is_some_and(|s| s.contains(&d)), "one-sided ref_old must survive join");
    assert!(joined_one.ref_old.get(&v).is_some_and(|s| s.contains(&d)), "one-sided ref_old must propagate to v");
}

#[test]
fn nine_lexical_targets_are_all_kept_and_scoped_witnesses_cap_at_eight() {
    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(1)\n\
    var a: ArenaRef<N> = n\n\
    var v: ArenaRef<N> = n\n\
    val f = { -> v = a }\n\
    f()\n\
    return if val x = v { x.id } else { 0 }\n\
}\n";
    let (tcx, bodies, sums, _, v, _) = single_ref_edge_ctx(src);
    let main = body_named(&bodies, "main");
    let scoped_locals: Vec<Local> = (200..209).map(Local).collect();
    let mut cx = make_ctx(main, &tcx, None, &sums);
    let scoped_map: BTreeMap<Local, Option<RegionId>> = scoped_locals.iter().map(|&l| (l, Some(RegionId(0)))).collect();
    cx.addressed = Addressed::of(main, &tcx, &sums, &scoped_map);

    // 9 lexical targets: none dropped (D1).
    let mut tg = Tg::new();
    for r in 0..9 {
        cx.addressed.add_target(&mut tg, Own::Lex(RegionId(r)));
    }
    assert_eq!(tg.len(), 9, "all 9 Lex targets must stay: {tg:?}");
    assert!(!tg.contains(&Own::AnyScoped));

    // 9 scoped targets: 8 witnesses remain alongside `AnyScoped`.
    let mut stg = Tg::new();
    for &s in &scoped_locals {
        cx.addressed.add_target(&mut stg, Own::Dyn(s));
    }
    assert_eq!(stg.iter().filter(|o| matches!(o, Own::Dyn(_))).count(), MAX_ADDR);
    assert!(stg.contains(&Own::AnyScoped));

    // `fact_leq` agrees with `add_target`: `{S9}` is NOT covered by `{S1, AnyScoped}` (count < 8), IS covered by `{S1..S8, AnyScoped}`.
    let s9 = WriteVal { tg: BTreeSet::from([Own::Dyn(scoped_locals[8])]), old: BTreeSet::new(), pairs: None };
    let partial = WriteVal { tg: BTreeSet::from([Own::Dyn(scoped_locals[0]), Own::AnyScoped]), old: BTreeSet::new(), pairs: None };
    let full = WriteVal { tg: stg, old: BTreeSet::new(), pairs: None };
    assert!(!cx.addressed.fact_leq(&s9, &partial), "count < 8 must not swallow S9");
    assert!(cx.addressed.fact_leq(&s9, &full), "8 witnesses + U covers S9");

    // `Ends` (`Pin`, `Gone`) survive open/closed join untouched.
    let mut open = S::default();
    open.addr_open = true;
    open.refs.insert(v, BTreeSet::from([Own::Lex(RegionId(0))]));
    open.carrier.insert(v, BTreeSet::from([End::Pin(Local(7)), End::Gone(Local(8))]));
    let mut closed = S::default();
    closed.refs.insert(v, BTreeSet::from([Own::Lex(RegionId(1))]));
    closed.carrier.insert(v, BTreeSet::from([End::Arena(Own::Lex(RegionId(1)))]));
    let joined = cx.addressed.join(&open, &closed);
    assert_eq!(
        joined.carrier[&v],
        BTreeSet::from([End::Pin(Local(7)), End::Gone(Local(8)), End::Arena(Own::Lex(RegionId(1)))])
    );
}

#[test]
fn pv_many_claims_survive_open_grow_join_and_normalize() {
    let many_true = Pv::Many { claims: true };
    assert_eq!(normalize_pv_for(many_true.clone(), false), many_true);
    assert_eq!(normalize_pv_for(many_true.clone(), true), many_true);

    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(1)\n\
    var a: ArenaRef<N> = n\n\
    var v: ArenaRef<N> = n\n\
    val f = { -> v = a }\n\
    f()\n\
    return if val x = v { x.id } else { 0 }\n\
}\n";
    let (tcx, bodies, sums, a, v, _) = single_ref_edge_ctx(src);
    let cx = make_ctx(body_named(&bodies, "main"), &tcx, None, &sums);

    let mut open = S::default();
    open.addr_open = true;
    open.refs.insert(v, BTreeSet::from([Own::Lex(RegionId(0))]));
    open.pv.insert(v, Pv::Many { claims: true });
    let mut closed = S::default();
    closed.refs.insert(a, BTreeSet::from([Own::Lex(RegionId(0))]));
    closed.pv.insert(a, Pv::of_pairs(Some(BTreeMap::new())));
    let joined = cx.addressed.join(&open, &closed);
    assert_eq!(joined.pv[&v], Pv::Many { claims: true });

    // `grow` on `Many { claims: false }` receiving a dynamic arena promotes `claims` to `true` without leaving `Many`.
    let mut st = S::default();
    st.refs.insert(v, BTreeSet::from([Own::Lex(RegionId(0))]));
    st.pv.insert(v, Pv::Many { claims: false });
    let grew = cx.addressed.grow(&mut st, v, &WriteVal { tg: BTreeSet::from([Own::Dyn(Local(9))]), old: BTreeSet::new(), pairs: None });
    assert!(grew);
    assert_eq!(st.pv[&v], Pv::Many { claims: true });
}

#[test]
fn an_edge_is_judged_when_nothing_grows() {
    // Outer closure already holds `RefArg` for `a` and `v`; inner closure copies `a -> v` without growing `v` in `outer`,
    // yet `certify` still judges the edge and records `writes` for `v`.
    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    var a: ArenaRef<N> = N(1)\n\
    var v: ArenaRef<N> = a\n\
    val outer = { ->\n\
        val f = { -> v = a }\n\
        f()\n\
    }\n\
    outer()\n\
    return if val x = v { x.id } else { 0 }\n\
}\n";
    let (tcx, bodies) = program_bodies(src);
    let sums = Summaries::of(&bodies, &tcx);
    let outer_name = sums.closure_writes.keys().find(|k| k.ends_with("$closure0")).expect("outer closure summary");
    assert_eq!(sums.closure_writes[outer_name].get(&1), Some(&CaptureWrite::Targets(BTreeSet::from([RefTarget::Arg(0)]))), "{:?}", sums.closure_writes[outer_name]);

    // Direct check on `main` style body where `a` and `v` already hold the same scoped arena before `{ -> v = a }`.
    let esc_src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    var v: ArenaRef<N> = None\n\
    if (true) {\n\
        val m: ArenaRef<N> = N(1)\n\
        var a: ArenaRef<N> = m\n\
        v = a\n\
        val f = { -> v = a }\n\
        f()\n\
    }\n\
    return if val x = v { x.id } else { 0 }\n\
}\n";
    let (tcx2, mut bodies2) = program_bodies(esc_src);
    let main2 = bodies2.iter_mut().find(|b| b.name == "main").unwrap();
    let sc = scope_nth(main2, "N", 0);
    owner_current(main2, 0);
    let sums2 = Summaries::of(&bodies2, &tcx2);
    let errs = verify_executable_with(body_named(&bodies2, "main"), &tcx2, &sums2);
    // `main` fails (triggering rollback so `closure_writes` clears to Unknown); also verify with `main$closure0`'s
    // exact `Targets({Arg(0)})` contract that the non-growing edge reports the specific scoped arena `sc`.
    assert!(errs.iter().any(|e| e.message.contains("Conf: a closure may store")), "{errs:?}");
    let mut exact_sums = sums2;
    let main2 = body_named(&bodies2, "main");
    let cl_name = bodies2.iter().find(|b| b.name.starts_with("main$")).unwrap().name.clone();
    let cl_modes = &exact_sums.env_modes[&cl_name];
    let v_pos = cl_modes.iter().rposition(|m| *m == crate::hir::CaptureMode::ByAddress).expect("v pos");
    let a_pos = usize::from(v_pos == 0);
    exact_sums.closure_writes.insert(cl_name, BTreeMap::from([(v_pos, CaptureWrite::Targets(BTreeSet::from([RefTarget::Arg(a_pos)])))]));
    let exact_errs = verify_executable_with(main2, &tcx2, &exact_sums);
    assert!(exact_errs.iter().any(|e| e.message.contains("Conf: a closure may store") && e.message.contains(&format!("Dyn(Local({}))", sc.0))), "{exact_errs:?}");

    // Direct check that `raise` records a non-growing write in `BlockOut::raises` (for C3), even when `grow` returns `false`.
    let none_src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    var w: ArenaRef<N> = None\n\
    val f = { -> w = None }\n\
    f()\n\
    return if val x = w { x.id } else { 0 }\n\
}\n";
    let (tcx_n, bodies_n) = program_bodies(none_src);
    let sums_n = Summaries::of(&bodies_n, &tcx_n);
    let main_n = body_named(&bodies_n, "main");
    let w_n = local_named(main_n, "w");
    let cx_n = make_ctx(main_n, &tcx_n, None, &sums_n);
    let cl_bi = main_n.blocks.iter().position(|b| b.stmts.iter().any(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. })))).expect("closure block");
    let mut st_n = S::default();
    st_n.addr_open = true;
    st_n.refs.insert(w_n, Tg::new());
    st_n.pv.insert(w_n, Pv::of_pairs(Some(BTreeMap::new())));
    let out_n = cx_n.block(cl_bi, &mut st_n, &mut |_, _| {});
    assert!(out_n.raises.iter().any(|(l, v)| *l == w_n && v.tg.is_empty()), "raise must be recorded even when grow returns false: {:?}", out_n.raises);
}

#[test]
fn leq_changes_neither_side_and_join_is_idempotent_on_random_states() {
    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(1)\n\
    var a: ArenaRef<N> = n\n\
    var v: ArenaRef<N> = n\n\
    val f = { -> v = a }\n\
    f()\n\
    return if val x = v { x.id } else { 0 }\n\
}\n";
    let (tcx, bodies, sums, a, v, _) = single_ref_edge_ctx(src);
    let main = body_named(&bodies, "main");
    let d = main.blocks.iter().flat_map(|b| &b.stmts).find_map(|s| match s.kind { StmtKind::ArenaCreateDynamic { dst, .. } => Some(dst), _ => None }).unwrap();
    let cx = make_ctx(main, &tcx, None, &sums);

    let mut rng = 0x533u64;
    let mut next = |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng % n as u64) as usize
    };
    let targets = [
        None,
        Some(Tg::new()),
        Some(BTreeSet::from([Own::Dyn(d)])),
        Some(BTreeSet::from([Own::Lex(RegionId(0))])),
        Some(BTreeSet::from([Own::AnyScoped])),
    ];
    let pvs = [
        None,
        Some(Pv::of_pairs(Some(BTreeMap::new()))),
        Some(Pv::of_pairs(Some(BTreeMap::from([(d, by_sink())])))),
        Some(Pv::of_pairs(Some(BTreeMap::from([(d, Root::Unrooted)])))),
        Some(Pv::of_pairs(Some(BTreeMap::from([(d, Root::Old(None))])))),
        Some(Pv::Many { claims: false }),
        Some(Pv::Many { claims: true }),
    ];
    let mut rand_state = || {
        let mut st = S::default();
        st.addr_open = next(2) == 1;
        for l in [a, v] {
            if let Some(tg) = targets[next(targets.len())].clone() {
                let has_u = tg.contains(&Own::AnyScoped);
                if tg.contains(&Own::Dyn(d)) && next(2) == 1 {
                    st.ref_old.insert(l, BTreeSet::from([d]));
                }
                st.refs.insert(l, tg);
                if let Some(pv) = pvs[next(pvs.len())].clone() {
                    st.pv.insert(l, if st.addr_open { normalize_pv_for(pv, has_u) } else { pv });
                }
            }
        }
        st
    };

    for _ in 0..400 {
        let (x, y) = (rand_state(), rand_state());
        let (x_before, y_before) = (x.clone(), y.clone());
        let join_fn = |p: &S, q: &S| cx.addressed.join(p, q);
        let _ = certify::leq(&x, &y, &join_fn);
        assert!(x == x_before && y == y_before, "leq must not mutate either argument");
        let xy = cx.addressed.join(&x, &y);
        // Normalize via self-join once (for open states whose edges were not yet closed).
        let x_norm = cx.addressed.join(&x, &x);
        assert!(cx.addressed.join(&x_norm, &x_norm) == x_norm, "join must be idempotent");
        assert!(certify::leq(&x, &xy, &join_fn) && certify::leq(&y, &xy, &join_fn), "join must be an upper bound");
    }
}

// --- U3: full `Writes` algebra

#[test]
fn writes_algebra_covers_every_join_and_covers_cell() {
    use CaptureWrite::{InHome, Targets, Unknown};
    let empty = Targets(BTreeSet::new());
    let b_set = Targets(BTreeSet::from([RefTarget::Arg(0)]));
    let a_set = Targets(BTreeSet::from([RefTarget::Arg(0), RefTarget::Arg(1)]));
    let c_set = Targets(BTreeSet::from([RefTarget::Arg(2)]));
    let join_pair = |x: &Option<CaptureWrite>, y: &Option<CaptureWrite>| match (x, y) {
        (None, other) | (other, None) => other.clone(),
        (Some(a), Some(b)) => {
            let mut m = a.clone();
            m.join(b.clone());
            Some(m)
        }
    };
    let cases = [None, Some(empty.clone()), Some(b_set.clone()), Some(InHome), Some(Unknown)];
    let expected: [[Option<CaptureWrite>; 5]; 5] = [
        [None, Some(empty.clone()), Some(b_set.clone()), Some(InHome), Some(Unknown)],
        [Some(empty.clone()), Some(empty.clone()), Some(b_set.clone()), Some(Unknown), Some(Unknown)],
        [Some(b_set.clone()), Some(b_set.clone()), Some(b_set.clone()), Some(Unknown), Some(Unknown)],
        [Some(InHome), Some(Unknown), Some(Unknown), Some(InHome), Some(Unknown)],
        [Some(Unknown), Some(Unknown), Some(Unknown), Some(Unknown), Some(Unknown)],
    ];
    for (i, row) in expected.iter().enumerate() {
        for (j, want) in row.iter().enumerate() {
            assert_eq!(&join_pair(&cases[i], &cases[j]), want, "join ({i}, {j})");
        }
    }
    // >8 targets widens to Unknown.
    let mut eight = Targets((0..MAX_ADDR).map(RefTarget::Arg).collect());
    eight.join(Targets(BTreeSet::from([RefTarget::Arg(MAX_ADDR)])));
    assert_eq!(eight, Unknown);

    // Entire 5x5 coverage matrix (rows = contract, cols = recomputed; absent key = Never).
    let to_map = |w: &Option<CaptureWrite>| w.clone().map(|v| BTreeMap::from([(0usize, v)])).unwrap_or_default();
    let cover_want = [
        [true, false, false, false, false],
        [true, true, false, false, false],
        [true, true, true, false, false],
        [true, false, false, true, false],
        [true, true, true, true, true],
    ];
    for (i, row) in cover_want.iter().enumerate() {
        for (j, &want) in row.iter().enumerate() {
            assert_eq!(covers(&to_map(&cases[i]), &to_map(&cases[j])), want, "covers ({i}, {j})");
        }
    }
    assert!(covers(&BTreeMap::from([(0, a_set.clone())]), &BTreeMap::from([(0, b_set)])));
    assert!(!covers(&BTreeMap::from([(0, a_set)]), &BTreeMap::from([(0, c_set)])));
}

#[test]
fn writes_distinguishes_absent_contract_never_none_branch_and_partial_unknown() {
    // `None` on one branch and `n` on the other -> `Targets({Arg(n)})`; `Targets(∅)` alone opens state and removes `oid`.
    let src = "class N { id: i32 }\n\
fun branch_write(flag: bool): i32 {\n\
    val n: ArenaRef<N> = N(7)\n\
    var w: ArenaRef<N> = None\n\
    val f = { ->\n\
        if (flag) {\n\
            w = None\n\
        } else {\n\
            w = n\n\
        }\n\
    }\n\
    f()\n\
    return if val x = w { x.id } else { 0 }\n\
}\n\
fun none_only(): i32 {\n\
    var w: ArenaRef<N> = N(5)\n\
    val f = { -> w = None }\n\
    f()\n\
    return if val x = w { x.id } else { 0 }\n\
}\n\
fun main(): i32 { return branch_write(false) + none_only() }\n";
    let (tcx, bodies) = program_bodies(src);
    let sums = Summaries::of(&bodies, &tcx);
    let bw = sums.closure_writes.keys().find(|k| k.starts_with("branch_write$")).expect("branch_write closure");
    let no = sums.closure_writes.keys().find(|k| k.starts_with("none_only$")).expect("none_only closure");
    let bw_pos = sums.env_modes[bw].iter().rposition(|m| *m == crate::hir::CaptureMode::ByAddress).expect("w capture");
    assert_eq!(sums.closure_writes[bw].get(&bw_pos), Some(&CaptureWrite::Targets(BTreeSet::from([RefTarget::Arg(1)]))), "{:?}", sums.closure_writes[bw]);
    assert_eq!(sums.closure_writes[no].get(&0), Some(&CaptureWrite::Targets(BTreeSet::new())), "None-only must be Targets(empty), not Never: {:?}", sums.closure_writes[no]);

    // Partial unknown: capture `u` gets `Unknown`, capture `z` still keeps `Targets(empty)`.
    let part_src = "class N { id: i32 }\n\
fun mk(): ArenaRef<N> { return N(3) }\n\
fun main(): i32 {\n\
    var u: ArenaRef<N> = None\n\
    var z: ArenaRef<N> = None\n\
    val f = { ->\n\
        u = mk()\n\
        z = None\n\
    }\n\
    f()\n\
    return 0\n\
}\n";
    let (tcx_p, bodies_p) = program_bodies(part_src);
    let sums_p = Summaries::of(&bodies_p, &tcx_p);
    let cl_p = sums_p.closure_writes.keys().find(|k| k.starts_with("main$")).expect("partial closure");
    let vals: BTreeSet<String> = sums_p.closure_writes[cl_p].values().map(|w| format!("{w:?}")).collect();
    assert_eq!(vals, BTreeSet::from(["Unknown".to_string(), "Targets({})".to_string()]), "{:?}", sums_p.closure_writes[cl_p]);

    // Absent whole contract is treated as `Unknown` (refused beside unrelated scoped arena).
    let abs_src = "class N { id: i32 }\n\
class Other { id: i32 }\n\
fun use(a: ArenaRef<N>): i32 { return if val x = a { x.id } else { 0 } }\n\
fun main(): i32 {\n\
    val o: ArenaRef<Other> = Other(1)\n\
    var w: ArenaRef<N> = None\n\
    val f = { -> w = None }\n\
    f()\n\
    return use(w)\n\
}\n";
    let (tcx2, bodies2) = program_bodies(abs_src);
    let mut empty_sums = Summaries::of(&bodies2, &tcx2);
    empty_sums.closure_writes.clear();
    let errs = verify_executable_with(body_named(&bodies2, "main"), &tcx2, &empty_sums);
    assert!(errs.iter().any(|e| e.message.contains("Conf: a Ref that may point into scoped arena")), "absent contract must fail closed as Unknown: {errs:?}");
    let real_sums = Summaries::of(&bodies2, &tcx2);
    assert!(verify_executable_with(body_named(&bodies2, "main"), &tcx2, &real_sums).is_empty(), "Targets(empty) alone beside scoped passes");
    let main2 = body_named(&bodies2, "main");
    let w2 = local_named(main2, "w");
    let cx2 = make_ctx(main2, &tcx2, None, &real_sums);
    let cl_bi2 = main2.blocks.iter().position(|b| b.stmts.iter().any(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. })))).expect("closure block");
    let mut st2 = S::default();
    st2.oid.insert(w2, 42);
    st2.refs.insert(w2, Tg::new());
    st2.pv.insert(w2, Pv::of_pairs(Some(BTreeMap::new())));
    let out2 = cx2.block(cl_bi2, &mut st2, &mut |_, _| {});
    assert!(st2.addr_open && !st2.oid.contains_key(&w2), "Targets(empty) must open state and drop oid");
    assert!(out2.raises.iter().any(|(l, v)| *l == w2 && v.tg.is_empty()), "Targets(empty) must raise None: {:?}", out2.raises);
    assert!(st2.carrier.get(&w2).is_some_and(|c| c.contains(&End::Arena(Own::AnyScoped))), "Targets(empty) must add unknown_end");

    // `can_reuse` must re-run a body that creates a writer closure in Phase C even when `fx.adapts` is empty and no closure is called.
    let cr_src = "class N { id: i32 }\n\
fun relay(a: Ref<N>): Ref<N> {\n\
    var w: Ref<N> = None\n\
    val f = { -> w = a }\n\
    return w\n\
}\n\
fun main(): i32 {\n\
    val n: Ref<N> = N(7)\n\
    val r = relay(n)\n\
    return if val x = r { x.id } else { 0 }\n\
}\n";
    let (tcx_cr, bodies_cr) = program_bodies(cr_src);
    let sums_cr = Summaries::of(&bodies_cr, &tcx_cr);
    assert_eq!(sums_cr.ref_results.get("relay"), Some(&BTreeSet::from([RefTarget::Arg(0)])), "relay must be re-run in Phase C: {:?}", sums_cr.ref_results);
}

#[test]
fn ret_origin_fresh_is_never_trusted_as_fresh_free() {
    let src = "class N { id: i32 }\n\
fun mk(): ArenaRef<N> { return N(7) }\n\
fun ret_mk(): ArenaRef<N> { return mk() }\n\
fun main(): i32 {\n\
    var w: ArenaRef<N> = None\n\
    val f = { -> w = mk() }\n\
    f()\n\
    val _r = ret_mk()\n\
    return if val x = w { x.id } else { 0 }\n\
}\n";
    let (tcx, mut bodies) = program_bodies(src);
    for t in bodies.iter_mut().flat_map(|b| b.blocks.iter_mut()).filter_map(|b| b.term.as_mut()) {
        if let TermKind::Call { callee, ret_origin, .. } = &mut t.kind {
            if callee == "mk" {
                *ret_origin = RetOrigin::Fresh;
            }
        }
    }
    let sums = Summaries::of(&bodies, &tcx);
    let cl = sums.closure_writes.keys().find(|k| k.starts_with("main$")).expect("closure");
    // `mk` has no unscoped `ref_results` proof (it returns an `ArenaRef` without `ResultSink` rehome), so `RetOrigin::Fresh` must NOT yield `FreshFree`.
    assert_eq!(sums.closure_writes[cl].get(&0), Some(&CaptureWrite::Unknown), "{:?}", sums.closure_writes[cl]);
    assert!(sums.ref_results.get("ret_mk").is_none(), "RetOrigin::Fresh must not yield FreshFree ref_results: {:?}", sums.ref_results.get("ret_mk"));
    let cx_r = make_ctx(body_named(&bodies, "ret_mk"), &tcx, None, &sums);
    assert_eq!(cx_r.ref_target_of(&S::default(), Own::AnyScoped), None);
}

// --- C3 / C4 / C5, rollback, `can_reuse`, frozen independence, queue orders

#[test]
fn c3_and_c4_reject_broken_solver_and_c4_uses_independent_edges() {
    let src = "class N { id: i32 }\n\
fun branch(flag: bool): i32 {\n\
    var a: ArenaRef<N> = None\n\
    var v: ArenaRef<N> = None\n\
    if (flag) {\n\
        val m: ArenaRef<N> = N(1)\n\
        a = m\n\
    } else {\n\
        val n: ArenaRef<N> = N(2)\n\
        a = n\n\
        val f = { -> v = a }\n\
        f()\n\
    }\n\
    return if val x = v { x.id } else { 0 }\n\
}\n\
fun main(): i32 { return branch(true) }\n";
    let (tcx, bodies) = program_bodies(src);
    let sums = Summaries::of(&bodies, &tcx);
    let main = body_named(&bodies, "branch");
    let edges = edges_of(main, &tcx, &sums);
    assert!(!edges.is_empty(), "fixture must have an independent C4 edge");

    {
        let _g = fault_guard(SolverFault { skip_edge_close: true, ..Default::default() });
        let err = verify_program(bodies.clone(), &tcx).err().expect("skip_edge_close must fail");
        assert!(!err.is_env_lifetime_only(), "C2/C4 must stay Internal: {err:?}");
        assert!(matches!(err.errors[0].message.as_str(), m if m.contains("(C2)") || m.contains("(C4)")), "{err:?}");
    }
    {
        let _g = fault_guard(SolverFault { drop_addr_grow: true, ..Default::default() });
        let err = verify_program(bodies.clone(), &tcx).err().expect("drop_addr_grow must fail C3");
        assert!(!err.is_env_lifetime_only(), "C3 must stay Internal: {err:?}");
        assert!(err.errors[0].message.contains("(C3)"), "{err:?}");
    }

    // `certify::leq` uses `addressed.join` (which disagrees with `super::join` on one-sided ref and open/closed joins).
    let cx = make_ctx(main, &tcx, None, &sums);
    let (a, v) = (local_named(main, "a"), local_named(main, "v"));
    let mut open = S::default();
    open.addr_open = true;
    open.refs.insert(a, BTreeSet::from([Own::Lex(RegionId(0))]));
    let mut closed = S::default();
    closed.refs.insert(v, BTreeSet::from([Own::Lex(RegionId(0))]));
    assert!(!certify::leq(&closed, &open, &|x, y| cx.addressed.join(x, y)));
    assert!(certify::leq(&open, &open, &|x, y| cx.addressed.join(x, y)));

    // Direct exit C4 check: 1-block body with indirect chain `a -> b -> v` opens `addr_open` inside the block.
    // With `skip_edge_close`, `open_addr` raises `b` directly from `a` (C3 holds) but leaves `b -> v` unclosed at block exit.
    // Declare `b` before `a` so `open_addr` visits `b` (empty) before `a` raises `b`, leaving `b -> v` for `close`.
    let chain_src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    var b: ArenaRef<N> = None\n\
    var a: ArenaRef<N> = N(1)\n\
    var v: ArenaRef<N> = None\n\
    val f1 = { -> b = a }\n\
    val f2 = { -> v = b }\n\
    f1()\n\
    f2()\n\
    return if val x = v { x.id } else { 0 }\n\
}\n";
    let (tcx_c, bodies_c) = program_bodies(chain_src);
    let sums_c = Summaries::of(&bodies_c, &tcx_c);
    let main_c = body_named(&bodies_c, "main");
    let a_c = local_named(main_c, "a");
    let mut exit_body = main_c.clone();
    let mut cl_stmts: Vec<Statement> = main_c.blocks.iter().flat_map(|b| &b.stmts).filter(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }))).cloned().collect();
    assert_eq!(cl_stmts.len(), 2);
    // Run `f2` (`v = b`) first while `b` is empty, then `f1` (`b = a`) raises `b` with `close` skipped.
    cl_stmts.reverse();
    exit_body.blocks = vec![Block { stmts: cl_stmts, term: Some(Terminator { kind: TermKind::Return, ..main_c.blocks[0].term.as_ref().unwrap().clone() }) }];
    let cx_exit = make_ctx(&exit_body, &tcx_c, None, &sums_c);
    let mut entry_c = S::default();
    entry_c.refs.insert(a_c, BTreeSet::from([Own::Lex(RegionId(0))]));
    {
        let _g = fault_guard(SolverFault { skip_edge_close: true, ..Default::default() });
        let sol_c = certify::solve(entry_c.clone(), &|i| cx_exit.succs(i), &|i, s, r| { cx_exit.block(i, s, r); }, &|i, s| cx_exit.edges(i, s), &|p, q| cx_exit.addressed.join(p, q));
        let err = certify::certify(&cx_exit, &entry_c, &sol_c, false).err().expect("exit C4 must catch unclosed b -> v");
        assert_eq!(err.rule, Rule::C4, "{err:?}");
        assert!(err.what.contains("block exit"), "{err:?}");
    }

    // Direct entry judge check: entry holds `a = v = {scoped}` (open, valid C4), then block overwrites read-only `a` with `None`
    // so exit sees `a = {}` and only entry `judge_edge` reports the escape into `v`.
    let j_src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    var v: ArenaRef<N> = None\n\
    if (true) {\n\
        var a: ArenaRef<N> = N(1)\n\
        val f = { -> v = a }\n\
        a = None\n\
        f()\n\
    }\n\
    return if val x = v { x.id } else { 0 }\n\
}\n";
    let (tcx_j, mut bodies_j) = program_bodies(j_src);
    let sums_j = Summaries::of(&bodies_j, &tcx_j);
    let sc_j = scope_nth(bodies_j.iter_mut().find(|b| b.name == "main").unwrap(), "N", 0);
    let main_j = body_named(&bodies_j, "main");
    let (a_j, v_j) = (local_named(main_j, "a"), local_named(main_j, "v"));
    let mut j_body = main_j.clone();
    let cl_j = main_j.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }))).unwrap().clone();
    let set_none = Statement {
        span: Default::default(),
        node: None,
        kind: StmtKind::Assign(Place::local(a_j), Rvalue::Use(Operand::Const(Const::None))),
        debug: None,
        region: RegionId(0),
    };
    // Run `set_none` before `cl_j` so `addr_closure` and exit `judge_edge` both see `a = {}`; only entry `judge_edge` sees `Dyn(sc_j)`.
    j_body.blocks = vec![Block { stmts: vec![set_none, cl_j], term: Some(Terminator { kind: TermKind::Return, ..main_j.blocks[0].term.as_ref().unwrap().clone() }) }];
    let sc_region = main_j.blocks.iter().flat_map(|b| &b.stmts).find_map(|s| match s.kind { StmtKind::ArenaCreateDynamic { dst, .. } if dst == sc_j => Some(s.region), _ => None }).unwrap();
    let mut cx_j = make_ctx(&j_body, &tcx_j, None, &sums_j);
    cx_j.scoped.insert(sc_j, Some(sc_region));
    assert!(!edges_of(&j_body, &tcx_j, &sums_j).is_empty(), "j_body must have edge a -> v");
    let mut entry_j = S::default();
    entry_j.addr_open = true;
    entry_j.refs.insert(a_j, BTreeSet::from([Own::Dyn(sc_j)]));
    entry_j.refs.insert(v_j, BTreeSet::from([Own::Dyn(sc_j)]));
    let sol_j = certify::solve(entry_j.clone(), &|i| cx_j.succs(i), &|_, _, _| {}, &|i, s| cx_j.edges(i, s), &|p, q| cx_j.addressed.join(p, q));
    let found_j = certify::certify(&cx_j, &entry_j, &sol_j, false).expect("certified").into_parts().0;
    assert!(found_j.iter().any(|(_, _, m)| m.contains("Conf: a closure may store") && m.contains(&format!("Dyn(Local({}))", sc_j.0))), "entry judge_edge must fire even when a is cleared before exit: {found_j:?}");
}

#[test]
fn c5_rejects_bad_closure_writes_and_rollback_discards_dependent_facts() {
    let src = "class N { id: i32 }\n\
fun writer(): i32 {\n\
    var w: ArenaRef<N> = None\n\
    val f = { -> w = None }\n\
    f()\n\
    return if val x = w { x.id } else { 0 }\n\
}\n\
fun main(): i32 { return writer() }\n";
    let (tcx, bodies) = program_bodies(src);
    let (sums, ev) = Summaries::of_checked(&bodies, &tcx).expect("valid");
    let cl = sums.closure_writes.keys().next().expect("closure_writes entry").clone();
    assert!(verify_with_contracts(bodies.clone(), &tcx, &sums, ev.as_ref()).is_ok());

    // Forged `Never` when body stores `None`.
    let mut bad = sums.clone();
    bad.closure_writes.insert(cl.clone(), Writes::new());
    let err = verify_with_contracts(bodies.clone(), &tcx, &bad, ev.as_ref()).err().expect("Never must fail C5");
    assert!(err.errors[0].message.contains("(C5)") && err.errors[0].message.contains("closure_writes"), "{err:?}");

    // Forged `InHome` when body stores `None`.
    let mut bad_home = sums.clone();
    bad_home.closure_writes.insert(cl.clone(), BTreeMap::from([(0, CaptureWrite::InHome)]));
    let err = verify_with_contracts(bodies.clone(), &tcx, &bad_home, ev.as_ref()).err().expect("InHome must fail C5");
    assert!(err.errors[0].message.contains("(C5)") && err.errors[0].message.contains("closure_writes"), "{err:?}");

    // Non-closure key in `closure_writes`.
    let mut bad_key = sums.clone();
    bad_key.closure_writes.insert("writer".into(), Writes::new());
    let err = verify_with_contracts(bodies.clone(), &tcx, &bad_key, ev.as_ref()).err().expect("non-closure key must fail C5");
    assert!(err.errors[0].message.contains("(C5)"), "{err:?}");

    // Unknown key in `closure_writes`.
    let mut bad_missing = sums.clone();
    bad_missing.closure_writes.insert("nonexistent".into(), Writes::new());
    let err = verify_with_contracts(bodies.clone(), &tcx, &bad_missing, ev.as_ref()).err().expect("unknown key must fail C5");
    assert!(err.errors[0].message.contains("(C5)"), "{err:?}");

    // Rollback when another body fails Phase C while `closure_writes` is non-empty: `closure_writes` and `closures_keep` are cleared.
    let rb_src = "class N { id: i32 }\n\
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
fun main(): i32 { return writer() + bad() }\n";
    let (rb_tcx, mut rb_bodies) = program_bodies(rb_src);
    let bad_b = rb_bodies.iter_mut().find(|b| b.name == "bad").unwrap();
    scope_nth(bad_b, "N", 0);
    for s in bad_b.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        if let StmtKind::RegisterStrongRoot { owner, .. } = &mut s.kind {
            *owner = ArenaTarget::Root;
        }
    }
    rollbacks_reset();
    let (rb_sums, rb_ev) = Summaries::of_checked(&rb_bodies, &rb_tcx).expect("certifies");
    assert_eq!(rollbacks(), 1, "rollback must fire when closure_writes is non-empty");
    assert!(rb_sums.closure_writes.is_empty(), "rollback must discard closure_writes");
    assert!(!rb_sums.closures_keep, "rollback must discard closures_keep");
    assert!(rb_ev.is_none());
}

#[test]
fn adaptive_escape_reported_in_verify_executable_with() {
    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    var w: Ref<N> = None\n\
    if (true) {\n\
        val m: ArenaRef<N> = N(1)\n\
        val f = { -> w = m }\n\
        f()\n\
    }\n\
    return if val x = w { x.id } else { 0 }\n\
}\n";
    let (tcx, mut bodies) = program_bodies(src);
    let main = bodies.iter_mut().find(|b| b.name == "main").unwrap();
    scope_nth(main, "N", 0);
    let sums = Summaries::of(&bodies, &tcx);
    let errs = verify_executable_with(body_named(&bodies, "main"), &tcx, &sums);
    assert!(errs.iter().any(|e| e.message.contains("Conf: a closure may store")), "{errs:?}");
}

#[test]
fn queue_orders_agree_on_r3_cases() {
    let sources = [
        include_str!("../../../docs/mir/data/569/programs/s7_block.bork"),
        include_str!("../../../docs/mir/data/569/programs/s7_closure.bork"),
        include_str!("../../../docs/mir/data/569/programs/rev_write.bork"),
        include_str!("../../../docs/mir/data/569/programs/rev_write_nested.bork"),
        include_str!("../../../docs/mir/data/569/programs/p4_none.bork"),
        include_str!("../../../docs/mir/data/569/programs/d3.bork"),
        include_str!("../../../docs/mir/data/569/programs/b_vec.bork"),
    ];
    let orders = [QueueOrder::Fifo, QueueOrder::Lifo, QueueOrder::Random(1), QueueOrder::Random(2), QueueOrder::Random(3), QueueOrder::Random(4), QueueOrder::Random(5)];
    for (idx, src) in sources.iter().enumerate() {
        let (tcx, bodies) = program_bodies(src);
        let mut baseline = None;
        for order in orders {
            let _g = order_guard(order);
            let res = verify_program(bodies.clone(), &tcx).map(|_| ()).map_err(|r| (r.function, r.errors));
            match &baseline {
                None => baseline = Some(res),
                Some(b) => assert_eq!(&res, b, "case {idx} order {order:?}"),
            }
        }
    }
}

#[test]
fn frozen_ignores_the_solver_and_does_not_mutate_solution() {
    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    var w: ArenaRef<N> = None\n\
    if (true) {\n\
        val m: ArenaRef<N> = N(1)\n\
        val f = { -> w = m }\n\
        f()\n\
    }\n\
    return if val x = w { x.id } else { 0 }\n\
}\n";
    let (tcx, mut bodies) = program_bodies(src);
    scope_nth(bodies.iter_mut().find(|b| b.name == "main").unwrap(), "N", 0);
    let sums = Summaries::of(&bodies, &tcx);
    let main = body_named(&bodies, "main");
    let cx = make_ctx(main, &tcx, None, &sums);
    let entry = entry_state(&cx);
    let sol = certify::solve(entry.clone(), &|i| cx.succs(i), &|i, s, r| { cx.block(i, s, r); }, &|i, s| cx.edges(i, s), &|a, b| cx.addressed.join(a, b));
    let before: Vec<(usize, S)> = sol.iter().map(|(i, s)| (i, s.clone())).collect();
    let res1 = certify::certify(&cx, &entry, &sol, false).expect("certified").into_parts().0;
    let res2 = certify::certify(&cx, &entry, &sol, false).expect("certified").into_parts().0;
    let after: Vec<(usize, S)> = sol.iter().map(|(i, s)| (i, s.clone())).collect();
    assert!(before == after, "certify must never mutate Solution");
    assert_eq!(res1, res2);
    assert!(res1.iter().any(|(_, _, m)| m.contains("Conf: a closure may store")), "{res1:?}");
}

// --- U2: Own::SlotHome

#[test]
fn slot_home_is_distinct_from_param_and_body_region_across_all_consumers() {
    // Capture homed variables (`Ref`, `String`, array, callable) and a non-homed object (`N`).
    let src = "class N { id: i32 }\n\
fun mk_cb(): () -> i32 { return { -> 1 } }\n\
fun use_all(): i32 {\n\
    var r: ArenaRef<N> = None\n\
    val s: String = \"hi\"\n\
    val arr: [i32; 2] = [1, 2]\n\
    val cb: () -> i32 = mk_cb()\n\
    val obj = N(7)\n\
    val f = { ->\n\
        r = None\n\
        val _s = s\n\
        val _a = arr[0]\n\
        val _c = cb()\n\
        obj.id\n\
    }\n\
    return f()\n\
}\n\
fun main(): i32 { return use_all() }\n";
    let (tcx, bodies) = program_bodies(src);
    let sums = Summaries::of(&bodies, &tcx);
    let cl = bodies.iter().find(|b| b.name.starts_with("use_all$")).expect("closure body");
    let cx = make_ctx(cl, &tcx, None, &sums);

    let args: Vec<(usize, Local)> = cl.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).take(cl.env_modes.len()).enumerate().map(|(i, (li, _))| (i, Local(li as u32))).collect();
    assert!(!args.is_empty());
    let mut saw_homed = 0;
    let mut saw_object = 0;
    let mut st = entry_state(&cx);
    for (i, l) in args {
        let ty = cl.local(l).unwrap().ty;
        let id = cx.ident(&ArenaTarget::Home(l), RegionId(0), &st);
        if tcx.is_homed(ty) {
            saw_homed += 1;
            assert_ne!(cl.env_modes[i], crate::hir::CaptureMode::ByValue);
            assert_eq!(id, Ident::Cur(Own::SlotHome(l)), "homed capture {i} ({:?}) must be SlotHome", cl.env_modes[i]);
            assert_eq!(cx.resolve(&ArenaTarget::Home(l), RegionId(0), &st), None, "resolve(Home) stays None");
            assert!(cx.names_current_instance(&st, &ArenaTarget::Home(l), RegionId(0)));
            assert_eq!(cx.outlives(&Tg::new(), &Ends::from([End::Arena(Own::SlotHome(l))]), RegionId(0)), None);
            assert!(!cx.in_scope(Own::SlotHome(l), RegionId(0)));
            assert_eq!(cx.scoped_parent(Own::SlotHome(l)), None);
            // `chain` accepts `SlotHome` as a valid caller root end owner.
            st.rooted.insert(Local(90), Own::SlotHome(l));
            assert_eq!(Ctx::chain(&st, Local(90), &mut BTreeSet::new()), Some(BTreeSet::from([Own::SlotHome(l)])));
            // `adapt` treats `SlotHome` as unknown caller arena (`None`).
            cx.adapt(&mut st, &BTreeSet::from([Own::SlotHome(l)]));
            assert!(cx.cur.borrow().fx.adapts.contains(&None));
            // `ObservationRegister` in `Home(l)` is rejected.
            let mut obs_st = S::default();
            obs_st.obs.insert(Local(50), Obs { born: BTreeSet::from([RegionId(0)]), target: Tg::new(), st: BTreeSet::from([ObsSt::Pinned]) });
            let mut msgs = Vec::new();
            let reg = Statement { span: Default::default(), node: None, kind: StmtKind::ObservationRegister { arena: ArenaTarget::Home(l), obs: Local(50) }, debug: None, region: RegionId(0) };
            cx.stmt(&mut obs_st, &reg, 999, 0, &mut |_, m| msgs.push(m));
            assert!(msgs.iter().any(|m| m.contains("can outlive the slot")), "{msgs:?}");
            // `SlotHome` never enters `f`, `refs`, `placed`, or contracts (via `ArenaOf` or `Call` `ResultSink`).
            let mut ao_st = S::default();
            let mut gens = Vec::new();
            cx.intrinsic(&mut ao_st, Some(&Place::local(Local(0))), IntrinsicOp::ArenaOf, &[], Some(&ArenaTarget::Home(l)), RegionId(0), 998, &mut |_, _| {}, 0, &mut gens, &mut Vec::new(), &mut Vec::new());
            assert!(gens.iter().all(|g| !matches!(g.own, Some(Own::SlotHome(_)))), "ArenaOf must not store SlotHome in f");
            // `BufGrow` and `SegGrow` on an empty buffer with `arena = Home(l)` must not leak `SlotHome` into `Gen.own`.
            for op in [IntrinsicOp::BufGrow, IntrinsicOp::SegGrow] {
                let mut bg_st = S::default();
                let empty_buf = Local(0);
                bg_st.bufs.make_empty(empty_buf, 1);
                let mut bg_gens = Vec::new();
                cx.intrinsic(&mut bg_st, Some(&Place::local(Local(0))), op, &[Operand::Copy(Place::local(empty_buf))], Some(&ArenaTarget::Home(l)), RegionId(0), 997, &mut |_, _| {}, 0, &mut bg_gens, &mut Vec::new(), &mut Vec::new());
                assert!(bg_gens.iter().all(|g| !matches!(g.own, Some(Own::SlotHome(_)))), "{op:?} on empty buffer must not store SlotHome in f");
            }
            let mut sink_sums = sums.clone();
            sink_sums.ret_in_sink.insert("mk_obj".into());
            let mut call_body = cl.clone();
            let tpl = call_body.blocks[0].term.as_ref().unwrap().clone();
            let obj_dst = call_body.locals.iter().enumerate().find_map(|(li, d)| (tcx.holds_object(d.ty) && !tcx.is_managed_ref(d.ty)).then_some(Local(li as u32))).unwrap();
            call_body.blocks = vec![Block {
                stmts: vec![],
                term: Some(Terminator {
                    kind: TermKind::Call { callee: "mk_obj".into(), args: vec![], hidden: vec![ArenaTarget::Home(l)], dest: Place::local(obj_dst), target: None, ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Unknown },
                    ..tpl
                }),
            }];
            let call_cx = make_ctx(&call_body, &tcx, None, &sink_sums);
            let mut call_st = entry_state(&call_cx);
            call_cx.block(0, &mut call_st, &mut |_, _| {});
            assert!(!matches!(call_st.f.get(&obj_dst), Some(Own::SlotHome(_))), "Call hidden=[Home(l)] must not store SlotHome in f");
            assert!(!call_st.placed.contains(&obj_dst), "Call hidden=[Home(l)] must not mark placed");
            assert!(call_st.refs.values().all(|tg| !tg.contains(&Own::SlotHome(l))), "SlotHome must never enter refs");
            assert_eq!(cx.ref_target_of(&st, Own::SlotHome(l)), None);
            assert_eq!(cx.cap_target_of(Own::SlotHome(l)), None);
        } else if tcx.holds_object(ty) {
            saw_object += 1;
            assert!(!matches!(id, Ident::Cur(Own::SlotHome(_))), "object capture reads home from handle, not SlotHome");
        }
    }
    assert!(saw_homed >= 3 && saw_object >= 1, "saw_homed={saw_homed} saw_object={saw_object}");

    // Distinct `SlotHome`s are never provably disjoint; buffer `identity` rejects `SlotHome`.
    assert!(!super::storage::provably_disjoint(Own::SlotHome(Local(1)), Own::SlotHome(Local(2))));
    assert_eq!(super::calls::prove_owner(&BTreeSet::from([super::storage::Store::Known(BufKey::Site(1))]), Some(Own::SlotHome(Local(1))), Some(Own::SlotHome(Local(1))), super::calls::OwnerReq::Strict), Err(super::calls::OwnerReqFailure::OwnerUnknown));

    // Explicit `CaptureMode::InPlace` check for `ident` returning `SlotHome`.
    let mut ip_body = cl.clone();
    let ref_ty = ip_body.locals.iter().find(|d| tcx.is_managed_ref(d.ty)).expect("Ref local").ty;
    ip_body.locals = vec![
        LocalDecl { ty: ref_ty, kind: LocalKind::Return, name: None, region: RegionId(0) },
        LocalDecl { ty: ref_ty, kind: LocalKind::Arg, name: None, region: RegionId(0) },
    ];
    ip_body.env_modes = vec![crate::hir::CaptureMode::InPlace];
    let ip_cx = make_ctx(&ip_body, &tcx, None, &sums);
    assert_eq!(ip_cx.ident(&ArenaTarget::Home(Local(1)), RegionId(0), &S::default()), Ident::Cur(Own::SlotHome(Local(1))));
}

#[test]
fn replacing_callable_invalidates_stale_closure_facts_even_with_same_caps() {
    let src = "class H { v: i32 }\n\
fun main(): i32 {\n\
    val h = H(1)\n\
    var cb: () -> i32 = { -> 1 }\n\
    val ro: () -> i32 = { -> h.v }\n\
    val f = { ->\n\
        cb = { -> 2 }\n\
        ro()\n\
    }\n\
    f()\n\
    return cb()\n\
}\n";
    let (tcx, bodies) = program_bodies(src);
    let sums = Summaries::of(&bodies, &tcx);
    let main = body_named(&bodies, "main");
    let cb = local_named(main, "cb");
    let ro = local_named(main, "ro");
    let cx = make_ctx(main, &tcx, None, &sums);
    let same = WriteVal { tg: BTreeSet::from([Own::Lex(RegionId(0))]), old: BTreeSet::new(), pairs: None };

    // `grow` with identical `caps` must still drop `closure_targets` and mark incomplete + may_write.
    let mut st = S::default();
    st.caps.insert(cb, same.tg.clone());
    st.closure_targets.insert(cb, BTreeSet::from([7]));
    let grew = cx.addressed.grow(&mut st, cb, &same);
    assert!(grew, "invalidating stale closure facts must trigger propagation");
    assert!(!st.closure_targets.contains_key(&cb));
    assert!(st.closure_targets_incomplete.contains(&cb));
    assert!(st.closure_may_write.contains(&cb));

    // Weak update in `addr_defined` (open state) must drop `closure_targets`, mark incomplete + may_write, and keep `local_env` (via `envs`).
    let mut wk = S::default();
    wk.addr_open = true;
    wk.caps.insert(cb, same.tg.clone());
    wk.closure_targets.insert(cb, BTreeSet::from([7]));
    wk.envs.insert(cb, std::rc::Rc::new(super::envs::Envs { stays: BTreeSet::from([super::envs::Key::At(Own::Lex(RegionId(0)))]), ..Default::default() }));
    let before = cx.addr_before(&wk, &[cb]);
    wk.envs.remove(&cb);
    cx.addr_defined(&mut wk, before, false, &mut |_, _| {}, None);
    assert!(!wk.closure_targets.contains_key(&cb));
    assert!(wk.closure_targets_incomplete.contains(&cb));
    assert!(wk.closure_may_write.contains(&cb));
    assert!(cx.is_local_env(&wk, cb));

    // Positive control: read-only captured callable keeps its exact targets, completeness, and read-only proof after `open_addr`.
    let mut ctrl = S::default();
    let h_site = cx.site_class.iter().find_map(|(&s, c)| (c.instance == "H").then_some(s)).expect("H alloc site");
    ctrl.pts.insert(local_named(main, "h"), BTreeSet::from([h_site]));
    ctrl.closure_targets.insert(ro, BTreeSet::from([h_site]));
    ctrl.closure_targets.insert(cb, BTreeSet::from([h_site]));
    let cl_bi = main.blocks.iter().position(|b| b.stmts.iter().any(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. })))).expect("closure block");
    cx.block(cl_bi, &mut ctrl, &mut |_, _| {});
    if ctrl.addr_open {
        assert_eq!(ctrl.closure_targets.get(&ro), Some(&BTreeSet::from([h_site])));
        assert!(!ctrl.closure_targets_incomplete.contains(&ro));
        assert!(!ctrl.closure_may_write.contains(&ro));
        assert!(!ctrl.closure_targets.contains_key(&cb));
        assert!(ctrl.closure_targets_incomplete.contains(&cb));
        assert!(ctrl.closure_may_write.contains(&cb));
    } else {
        panic!("expected closure creation to open addr_open");
    }
}

#[test]
fn phase_c_uncovered_writes_sets_all_verified_false_and_can_reuse_cannot_skip_it() {
    let src = "class N { id: i32 }\n\
fun writer(): i32 {\n\
    var w: ArenaRef<N> = None\n\
    val f = { -> w = None }\n\
    f()\n\
    return if val x = w { x.id } else { 0 }\n\
}\n\
fun main(): i32 { return writer() }\n";
    let (tcx, bodies) = program_bodies(src);
    let body_refs: Vec<&Body> = bodies.iter().collect();
    let (unique, closure_bodies, _) = program_index(&body_refs);
    let sccs = callee_first_sccs(&unique);
    let base = Summaries::of(&bodies, &tcx);
    let cl = base.closure_writes.keys().next().expect("closure").clone();
    let cl_body = unique[cl.as_str()];
    let mut effect_only = Summaries {
        env_modes: base.env_modes.clone(),
        read_only_captures: base.read_only_captures.clone(),
        views: base.views.clone(),
        sigs: base.sigs.clone(),
        envs: std::cell::RefCell::new(base.envs.borrow().reset()),
        ..Summaries::default()
    };
    effect_only.adapts.insert(cl.as_str(), BTreeSet::new());
    let empty_fields = BTreeSet::new();
    let empty_sink = BTreeSet::new();

    // Narrowed contract (`Never`) while closure actually writes `None` (`Targets({})`):
    let narrowed = BTreeMap::from([(cl.clone(), Writes::new())]);
    // 1. Recomputed path (`phase_b = None`).
    let (_, ok_recomp) = build_final_summaries(&sccs, &unique, &closure_bodies, &tcx, &effect_only, &empty_fields, &empty_sink, &narrowed, None).expect("certifies");
    assert!(!ok_recomp, "uncovered writes on recomputed path must trigger rollback");

    // 2. Reused path (`phase_b` carries `Targets({})` with empty `found`/`adapts` so `can_reuse` returns true).
    *effect_only.envs.borrow_mut() = base.envs.borrow().reset();
    let cl_run = run_with(cl_body, &tcx, None, &effect_only, false).expect("certifies");
    assert_eq!(cl_run.5.get(&0), Some(&CaptureWrite::Targets(BTreeSet::new())));
    let pb = BTreeMap::from([(cl.clone(), (cl_run, false))]);
    let (_, ok_reused) = build_final_summaries(&sccs, &unique, &closure_bodies, &tcx, &effect_only, &empty_fields, &empty_sink, &narrowed, Some(&pb)).expect("certifies");
    assert!(!ok_reused, "can_reuse must not bypass Phase C closure_writes coverage check");

    // 3. Matching contract succeeds.
    *effect_only.envs.borrow_mut() = base.envs.borrow().reset();
    let (_, ok_match) = build_final_summaries(&sccs, &unique, &closure_bodies, &tcx, &effect_only, &empty_fields, &empty_sink, &base.closure_writes, Some(&pb)).expect("certifies");
    assert!(ok_match, "matching closure_writes contract must stay verified");
}

#[test]
fn check_edge_handles_mixed_ref_and_callable_domains() {
    let src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(7)\n\
    var cb: () -> i32 = { -> 1 }\n\
    var cb2: () -> i32 = { -> 2 }\n\
    val g = { ->\n\
        val x: ArenaRef<N> = n\n\
        cb = move (x) { -> if val y = x { y.id } else { 0 } }\n\
    }\n\
    val g2 = { -> cb2 = { -> 2 } }\n\
    g()\n\
    g2()\n\
    return cb() + cb2()\n\
}\n";
    let (tcx, bodies) = program_bodies(src);
    let main = body_named(&bodies, "main");
    let n = local_named(main, "n");
    let cb = local_named(main, "cb");
    let cb2 = local_named(main, "cb2");
    let scoped: Vec<Local> = (200..209).map(Local).collect();
    let scoped_map: BTreeMap<Local, Option<RegionId>> = scoped.iter().map(|&l| (l, Some(RegionId(0)))).collect();
    let empty_sums = Summaries::default();
    let mut cx = make_ctx(main, &tcx, None, &empty_sums);
    cx.addressed = Addressed::of(main, &tcx, &empty_sums, &scoped_map);

    // 1. Ref -> Callable positive (no `st.refs[cb]` required; `caps` covers `refs[n]`).
    let d = scoped[0];
    let mut ok = S::default();
    ok.refs.insert(n, BTreeSet::from([Own::Dyn(d)]));
    ok.caps.insert(cb, BTreeSet::from([Own::Dyn(d)]));
    assert_eq!(cx.addressed.check_edge(&ok, n, cb), Ok(true));

    // 2. Ref -> Callable with empty `refs[n]` and absent `caps[cb]`.
    let mut empty = S::default();
    empty.refs.insert(n, Tg::new());
    assert_eq!(cx.addressed.check_edge(&empty, n, cb), Ok(true));

    // 3. Ref -> Callable negative: missing required target in `st.caps[cb]`.
    let mut missing = S::default();
    missing.refs.insert(n, BTreeSet::from([Own::Dyn(d)]));
    assert_eq!(cx.addressed.check_edge(&missing, n, cb), Err(()));

    // 4. Ref -> Callable with `AnyScoped`: requires `caps_opaque` (or `caps_param_opaque`) and full 8 scoped witnesses to cover S9.
    let mut any_ok = S::default();
    any_ok.refs.insert(n, BTreeSet::from([Own::AnyScoped, Own::Dyn(scoped[8])]));
    any_ok.caps.insert(cb, scoped[..8].iter().map(|&l| Own::Dyn(l)).chain([Own::AnyScoped]).collect());
    any_ok.caps_opaque.insert(cb);
    assert_eq!(cx.addressed.check_edge(&any_ok, n, cb), Ok(true));

    let mut any_no_opq = any_ok.clone();
    any_no_opq.caps_opaque.clear();
    assert_eq!(cx.addressed.check_edge(&any_no_opq, n, cb), Err(()));

    let mut any_partial = any_ok.clone();
    any_partial.caps.insert(cb, BTreeSet::from([Own::Dyn(scoped[0]), Own::AnyScoped]));
    assert_eq!(cx.addressed.check_edge(&any_partial, n, cb), Err(()));

    // 5. Callable -> Callable: `Lex` is not covered by `caps_opaque` alone; matching `caps` + `caps_opaque` passes.
    let mut cc_bad = S::default();
    cc_bad.caps.insert(cb, BTreeSet::from([Own::Lex(RegionId(0))]));
    cc_bad.caps_opaque.insert(cb2);
    assert_eq!(cx.addressed.check_edge(&cc_bad, cb, cb2), Err(()));

    let mut cc_opq_bad = S::default();
    cc_opq_bad.caps_opaque.insert(cb);
    assert_eq!(cx.addressed.check_edge(&cc_opq_bad, cb, cb2), Err(()));

    let mut cc_ok = cc_bad.clone();
    cc_ok.caps.insert(cb2, BTreeSet::from([Own::Lex(RegionId(0))]));
    cc_ok.caps_opaque.insert(cb);
    assert_eq!(cx.addressed.check_edge(&cc_ok, cb, cb2), Ok(true));

    // 6. Callable -> Ref is unreachable in well-typed Bork MIR and fails closed in `check_edge`.
    let mut cr = S::default();
    cr.caps.insert(cb, BTreeSet::from([Own::Dyn(d)]));
    cr.refs.insert(n, BTreeSet::from([Own::Dyn(d)]));
    assert_eq!(cx.addressed.check_edge(&cr, cb, n), Err(()));

    // 7. Full `certify::certify` check for Ref -> Callable: missing `st.caps[cb]` fails with C4.
    let rc_src = "class N { id: i32 }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(7)\n\
    var cb: () -> i32 = { -> 1 }\n\
    val g = { ->\n\
        val x: ArenaRef<N> = n\n\
        cb = move (x) { -> if val y = x { y.id } else { 0 } }\n\
    }\n\
    g()\n\
    return cb()\n\
}\n";
    let (tcx_rc, bodies_rc) = program_bodies(rc_src);
    let sums_rc = Summaries::of(&bodies_rc, &tcx_rc);
    let main_rc = body_named(&bodies_rc, "main");
    let (src_rc, dst_rc) = *edges_of(main_rc, &tcx_rc, &sums_rc).first().expect("Ref -> Callable edge must be tracked");
    let mut synth_rc = main_rc.clone();
    let cl_stmt = main_rc.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(&s.kind, StmtKind::Assign(_, Rvalue::Closure { function, .. }) if sums_rc.closure_writes.get(function.as_str()).is_some_and(|w| !w.is_empty()))).cloned().expect("g closure stmt");
    synth_rc.blocks = vec![Block { stmts: vec![cl_stmt], term: Some(Terminator { kind: TermKind::Return, ..main_rc.blocks[0].term.as_ref().unwrap().clone() }) }];
    assert!(!edges_of(&synth_rc, &tcx_rc, &sums_rc).is_empty(), "synth_rc must carry Ref -> Callable edge");
    let cx_rc = make_ctx(&synth_rc, &tcx_rc, None, &sums_rc);
    let mut bad_rc = S::default();
    bad_rc.addr_open = true;
    bad_rc.refs.insert(src_rc, BTreeSet::from([Own::Lex(RegionId(0))]));
    let mut sol_rc = certify::solve(bad_rc.clone(), &|i| cx_rc.succs(i), &|_, _, _| {}, &|i, s| cx_rc.edges(i, s), &|p, q| cx_rc.addressed.join(p, q));
    sol_rc.insert_for_test(0, bad_rc.clone());
    assert_eq!(certify::certify(&cx_rc, &bad_rc, &sol_rc, false).err().map(|e| e.rule), Some(Rule::C4));
    let mut good_rc = bad_rc;
    good_rc.caps.insert(dst_rc, BTreeSet::from([Own::Lex(RegionId(0))]));
    let mut sol_ok = sol_rc;
    sol_ok.insert_for_test(0, good_rc.clone());
    assert!(certify::certify(&cx_rc, &good_rc, &sol_ok, false).is_ok());
}

// --- PR 4: HomeProof, S::homed, and S::unsure

#[test]
fn home_proof_produces_in_home_only_with_verified_evidence() {
    let lit = include_str!("../../../docs/mir/data/569/programs/home_literal.bork");
    let (tcx_l, bodies_l) = program_bodies(lit);
    let sums_l = Summaries::of(&bodies_l, &tcx_l);
    assert_eq!(sums_l.closure_writes.get("main$closure0").and_then(|w| w.get(&0)), Some(&CaptureWrite::InHome));

    // Bare copy of a value allocated in `Home(h)` keeps `InHome` (and fails if the copied value was not homed).
    let mut copy_bodies = bodies_l.clone();
    let cl_copy = copy_bodies.iter_mut().find(|b| b.name == "main$closure0").unwrap();
    let h_param = Local(cl_copy.locals.iter().position(|d| d.kind == LocalKind::Arg).expect("captured h param") as u32);
    let mut tmp_decl = cl_copy.locals[h_param.0 as usize].clone();
    tmp_decl.kind = LocalKind::Temp;
    tmp_decl.name = None;
    let tmp = Local(cl_copy.locals.len() as u32);
    cl_copy.locals.push(tmp_decl);
    let tpl = cl_copy.blocks[0].stmts[0].clone();
    let last_block = cl_copy.blocks.len() - 1;
    cl_copy.blocks[last_block].stmts.push(Statement { kind: StmtKind::Assign(Place::local(tmp), Rvalue::Use(Operand::Copy(Place::local(h_param)))), ..tpl.clone() });
    cl_copy.blocks[last_block].stmts.push(Statement { kind: StmtKind::Assign(Place::local(h_param), Rvalue::Use(Operand::Copy(Place::local(tmp)))), ..tpl.clone() });
    cl_copy.blocks[last_block].stmts.push(Statement { kind: StmtKind::Assign(Place::local(tmp), Rvalue::Use(Operand::Copy(Place::local(h_param)))), ..tpl.clone() });
    cl_copy.blocks[last_block].stmts.push(Statement { kind: StmtKind::Assign(Place::local(h_param), Rvalue::Use(Operand::Copy(Place::local(tmp)))), ..tpl });
    let sums_c = Summaries::of(&copy_bodies, &tcx_l);
    assert_eq!(sums_c.closure_writes.get("main$closure0").and_then(|w| w.get(&0)), Some(&CaptureWrite::InHome));

    // Call with sink `Home(h)` produces `InHome` iff `ret_in_sink` is proven.
    let fac = include_str!("../../../docs/mir/data/569/programs/home_factory.bork");
    let (tcx_f, bodies_f) = program_bodies(fac);
    let sums_f = Summaries::of(&bodies_f, &tcx_f);
    assert!(sums_f.ret_in_sink.contains("mk"));
    assert_eq!(sums_f.closure_writes.get("main$closure0").and_then(|w| w.get(&0)), Some(&CaptureWrite::InHome));

    let mut no_sink = sums_f.clone();
    no_sink.ret_in_sink.remove("mk");
    let cl_f = body_named(&bodies_f, "main$closure0");
    let (_, _, _, _, _, writes_no_sink) = run_with(cl_f, &tcx_f, None, &no_sink, false).expect("certifies");
    assert_eq!(writes_no_sink.get(&0), Some(&CaptureWrite::Unknown), "missing ret_in_sink must not prove InHome");
    // C5 rejects the forged `InHome` contract when `ret_in_sink` is missing.
    let live_f = crate::mir::safepoint::live_points(cl_f, &tcx_f);
    let (_, _, c5_err) = check_body_and_c5(cl_f, &tcx_f, &live_f, &no_sink, true).expect("certifies");
    assert!(c5_err.is_some_and(|e| e.rule == Rule::C5 && e.what.contains("closure_writes")));

    // Allocation in another arena (`Current`) yields `Unknown`.
    let mut other_bodies = bodies_l.clone();
    let cl_other = other_bodies.iter_mut().find(|b| b.name == "main$closure0").unwrap();
    for s in cl_other.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
        if let StmtKind::Alloc { arena: a @ ArenaTarget::Home(_), .. } = &mut s.kind {
            *a = ArenaTarget::Current;
        }
    }
    let sums_other = Summaries::of(&other_bodies, &tcx_l);
    assert_eq!(sums_other.closure_writes.get("main$closure0").and_then(|w| w.get(&0)), Some(&CaptureWrite::Unknown));
}

#[test]
fn home_proof_consumption_keeps_home_drops_identity_and_pins() {
    let lit = include_str!("../../../docs/mir/data/569/programs/home_literal.bork");
    let (tcx, bodies) = program_bodies(lit);
    let sums = Summaries::of(&bodies, &tcx);
    let main = body_named(&bodies, "main");
    let h = local_named(main, "h");
    let (cl_fn, cl_ops, cl_modes) = main
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .find_map(|s| match &s.kind {
            StmtKind::Assign(_, Rvalue::Closure { function, captures, modes, .. }) => Some((function.as_str(), captures.as_slice(), modes.as_slice())),
            _ => None,
        })
        .expect("closure literal");
    let q_arena = main
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .find_map(|s| match s.kind {
            StmtKind::ArenaCreateDynamic { dst, .. } => Some(dst),
            _ => None,
        })
        .expect("dynamic arena in main");
    let cx = make_ctx(main, &tcx, None, &sums);
    let obs = Local(main.locals.len() as u32 + 10);
    let alias = local_named(main, "o");
    let site_h = 11u32;
    let site_child = 12u32;
    let mut base = S::default();
    base.f.insert(h, Own::Dyn(q_arena));
    base.placed.insert(h);
    base.oid.insert(h, site_h);
    base.fv.insert(h, Own::Dyn(q_arena));
    base.fv_old.insert(h);
    base.pts.insert(h, BTreeSet::from([site_h]));
    base.fobjs.insert((site_h, 0), BTreeSet::from([site_child]));
    base.pv.insert(h, Pv::one(Alt { pairs: Some(BTreeMap::from([(q_arena, by_sink())])), obs: BTreeSet::from([Pin::Obs(obs)]), poison: false }));
    base.homed.insert(alias, h);
    // Alias of the old object keeps its own `f`, `placed`, and `pv` (incl. pin).
    base.f.insert(alias, Own::Dyn(q_arena));
    base.placed.insert(alias);
    base.oid.insert(alias, site_h);
    base.pts.insert(alias, BTreeSet::from([site_h]));
    base.pv.insert(alias, base.pv[&h].clone());

    // 1. `InHome`: keeps `f`, `placed`, and `pv` pairs; drops `oid`, `fv`, `fv_old`, and pin; marks `site_h` and reachable `site_child` unsure.
    let mut kept = base.clone();
    cx.addr_closure(&mut kept, cl_fn, cl_ops, cl_modes);
    assert_eq!(kept.f.get(&h), Some(&Own::Dyn(q_arena)));
    assert!(kept.placed.contains(&h));
    assert_eq!(kept.pv[&h], Pv::one(Alt { pairs: Some(BTreeMap::from([(q_arena, by_sink())])), obs: BTreeSet::new(), poison: false }));
    assert!(!kept.oid.contains_key(&h));
    assert!(!kept.fv.contains_key(&h));
    assert!(!kept.fv_old.contains(&h));
    assert!(kept.unsure.contains(&site_h) && kept.unsure.contains(&site_child));
    // Alias preserves home/provenance/pin while field queries lose precision through `unsure`.
    assert_eq!(kept.f.get(&alias), Some(&Own::Dyn(q_arena)));
    assert!(kept.placed.contains(&alias));
    assert_eq!(kept.pv[&alias], base.pv[&alias]);
    assert_eq!(Ctx::site_of(&kept, alias), None);
    let link_field = Place { local: alias, proj: vec![Proj::Field(1)] };
    assert_eq!(cx.tracked_targets(&kept, &link_field), unknown());
    assert!(cx.holder_ref_targets(&kept, alias).is_err());
    assert!(cx.sites_caps_full(&kept, BTreeSet::from([site_h])).1);
    assert_eq!(cx.field_obj_sites(&kept, alias, 0), None);
    // `audit_field_write` marks stores through an unsure holder as `Unproven`.
    let holder_src = "class N { id: i32 }\nclass Holder { q: N }\nfun main(): i32 { val n = N(1)\n val h = Holder(n)\n return h.q.id }\n";
    let (h_tcx, h_bodies) = program_bodies(holder_src);
    let h_sums = Summaries::of(&h_bodies, &h_tcx);
    let h_main = body_named(&h_bodies, "main");
    let h_var = local_named(h_main, "h");
    let n_var = local_named(h_main, "n");
    let mut audit_cx = make_ctx(h_main, &h_tcx, None, &h_sums);
    audit_cx.collect_audit = true;
    audit_cx.cur.borrow_mut().audit = Some(BlockAudit::default());
    let mut audit_st = S::default();
    audit_st.f.insert(h_var, Own::Lex(RegionId(0)));
    audit_st.f.insert(n_var, Own::Lex(RegionId(0)));
    audit_st.pts.insert(h_var, BTreeSet::from([77]));
    audit_st.unsure.insert(77);
    let h_q = Place { local: h_var, proj: vec![Proj::Field(0)] };
    audit_cx.audit_field_write(&audit_st, &h_q, Some(&Place::local(n_var)));
    assert!(matches!(audit_cx.cur.borrow().audit.as_ref().unwrap().writes.last(), Some((_, WriteProof::Unproven))));
    assert!(Ctx::site_of(&kept, h).is_none());

    // 2. Absent contract (or `Unknown`) drops `f`, `placed`, `homed`, and turns `pv` unproven (preserving `Pv::Many`).
    let mut absent_sums = sums.clone();
    absent_sums.closure_writes.remove(cl_fn);
    let cx_abs = make_ctx(main, &tcx, None, &absent_sums);
    let mut lost = base.clone();
    cx_abs.addr_closure(&mut lost, cl_fn, cl_ops, cl_modes);
    assert_eq!(lost.f.get(&h), None);
    assert!(!lost.placed.contains(&h));
    assert!(!lost.homed.contains_key(&alias));
    assert_eq!(lost.pv.get(&h), Some(&Pv::one(unproven())));

    let mut many_st = base.clone();
    many_st.pv.insert(h, Pv::Many { claims: true });
    cx_abs.addr_closure(&mut many_st, cl_fn, cl_ops, cl_modes);
    assert_eq!(many_st.pv.get(&h), Some(&Pv::Many { claims: true }));

    // 3. Subsequent creator write after lost home never resurrects `f`/`placed`/`pv`, and second call stays lost.
    let before = cx_abs.addr_before(&lost, &[h]);
    let mut after_write = lost.clone();
    after_write.f.insert(h, Own::Dyn(q_arena));
    after_write.placed.insert(h);
    after_write.pv.insert(h, Pv::of_pairs(Some(BTreeMap::from([(q_arena, by_sink())]))));
    after_write.pts.insert(h, BTreeSet::from([99]));
    cx_abs.addr_defined(&mut after_write, before, false, &mut |_, _| {}, None);
    assert_eq!(after_write.f.get(&h), None);
    assert!(!after_write.placed.contains(&h));
    assert_eq!(after_write.pv.get(&h), Some(&Pv::one(unproven())));
    assert!(after_write.unsure.contains(&99) && after_write.unsure.contains(&site_h));
    cx_abs.addr_closure(&mut after_write, cl_fn, cl_ops, cl_modes);
    assert_eq!(after_write.f.get(&h), None);
    assert!(!after_write.placed.contains(&h));
    assert_eq!(after_write.pv.get(&h), Some(&Pv::one(unproven())));

    // 4. `home_of` rejects `Root::Old(_)`, so an earlier instance never counts as home proof.
    let mut old_st = base.clone();
    old_st.pv.insert(h, Pv::of_pairs(Some(BTreeMap::from([(q_arena, Root::Old(Some(BTreeSet::from([Own::Sink]))))]))));
    assert_eq!(Ctx::home_of(&old_st, h), None);
    assert_eq!(Ctx::home_of(&base, h), Some(Own::Dyn(q_arena)));

    // 5. CFG join intersects `homed`, unions `unsure` (closing over `fobjs`), and loses home when one branch lacks proof.
    let mut j_a = S::default();
    j_a.homed.insert(alias, h);
    j_a.homed.insert(h, h);
    j_a.unsure.insert(site_h);
    j_a.f.insert(h, Own::Dyn(q_arena));
    j_a.placed.insert(h);
    let mut j_b = S::default();
    j_b.homed.insert(alias, h);
    j_b.fobjs.insert((site_h, 0), BTreeSet::from([site_child]));
    let joined = join(&j_a, &j_b);
    assert_eq!(joined.homed, BTreeMap::from([(alias, h)]));
    assert!(joined.unsure.contains(&site_h) && joined.unsure.contains(&site_child));
    assert_eq!(joined.f.get(&h), None);
    assert!(!joined.placed.contains(&h));

    // 6. `ArenaCreateDynamic` drops `homed` referencing `h` in the recreated arena; `close` drops `homed` dying with `r`.
    let mut rec = S::default();
    rec.f.insert(h, Own::Dyn(q_arena));
    rec.homed.insert(alias, h);
    let recreate = StmtKind::ArenaCreateDynamic { dst: q_arena, parent: ArenaTarget::Current, scoped: false };
    cx.stmt(&mut rec, &Statement { span: Default::default(), node: None, debug: None, region: RegionId(0), kind: recreate }, 999, 0, &mut |_, _| {});
    assert!(!rec.homed.contains_key(&alias), "recreating h's arena must clear homed pointing to h");

    let mut lex_st = S::default();
    lex_st.f.insert(h, Own::Lex(RegionId(0)));
    lex_st.homed.insert(alias, h);
    cx.close(&mut lex_st, RegionId(0), false, &mut |_, _| {}, 0);
    assert!(!lex_st.homed.contains_key(&alias), "ending h's region must clear homed pointing to h");
}

#[test]
fn nested_object_closure_preserves_writes_c5_and_rollback() {
    // Outer closure captures `h` by address and creates an inner closure that replaces `h`.
    let src = "class N { id: i32 }\n\
class Q { id: i32\n link: ArenaRef<N> }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(3)\n\
    var h = Q(1, None)\n\
    val outer = { ->\n\
        val inner = { -> h = Q(5, n) }\n\
        inner()\n\
    }\n\
    outer()\n\
    val s = h.id\n\
    return s\n\
}\n";
    let (tcx, bodies) = program_bodies(src);
    let (sums, ev) = Summaries::of_checked(&bodies, &tcx).expect("valid");
    let outer = sums
        .closure_writes
        .keys()
        .find(|k| body_named(&bodies, k).blocks.iter().flat_map(|b| &b.stmts).any(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }))))
        .expect("outer closure")
        .clone();
    let inner = sums.closure_writes.keys().find(|k| **k != outer).expect("inner closure").clone();
    // 1. Nested write stays in outer `closure_writes` as `Unknown` (never silently omitted as `Never`).
    assert_eq!(sums.closure_writes[&outer].get(&0), Some(&CaptureWrite::Unknown), "{:?}", sums.closure_writes[&outer]);

    // 2. Absent inner contract still yields `Unknown` in outer (never `Never`).
    let outer_body = body_named(&bodies, &outer);
    let mut absent_inner = sums.clone();
    absent_inner.closure_writes.remove(&inner);
    let (_, _, _, _, _, w_abs) = run_with(outer_body, &tcx, None, &absent_inner, false).expect("certifies");
    assert_eq!(w_abs.get(&0), Some(&CaptureWrite::Unknown), "absent inner contract must stay Unknown: {w_abs:?}");

    // 3. Proven `Never` inner write (`Some(None)`) keeps outer `Never` (absent key).
    let mut never_inner = sums.clone();
    never_inner.closure_writes.insert(inner.clone(), Writes::new());
    let (_, _, _, _, _, w_never) = run_with(outer_body, &tcx, None, &never_inner, false).expect("certifies");
    assert_eq!(w_never.get(&0), None, "proven Never inner write must stay Never: {w_never:?}");

    // 4. C5 rejects forged `Never` and `InHome` contracts for the outer closure.
    for (label, forged) in [("Never", Writes::new()), ("InHome", BTreeMap::from([(0, CaptureWrite::InHome)]))] {
        let mut bad = sums.clone();
        bad.closure_writes.insert(outer.clone(), forged);
        let err = verify_with_contracts(bodies.clone(), &tcx, &bad, ev.as_ref()).err().unwrap_or_else(|| panic!("{label} must fail C5"));
        assert!(err.errors[0].message.contains("(C5)") && err.errors[0].message.contains("closure_writes"), "{label}: {err:?}");
    }

    // 5. Phase C rollback rejects a narrowed outer contract (never leaving dependent positive proof).
    let unique: BTreeMap<&str, &Body> = bodies.iter().map(|b| (b.name.as_str(), b)).collect();
    let closure_bodies: BTreeSet<&str> = sums.closure_writes.keys().map(String::as_str).collect();
    let sccs = vec![vec![inner.clone()], vec![outer.clone()], vec!["main".to_string()]];
    let mut effect_only = sums.clone();
    effect_only.closure_writes.clear();
    let (empty_fields, empty_sink) = (BTreeSet::new(), BTreeSet::new());
    let mut narrowed = sums.closure_writes.clone();
    narrowed.insert(outer.clone(), BTreeMap::from([(0, CaptureWrite::InHome)]));
    let (_, ok_recomp) = build_final_summaries(&sccs, &unique, &closure_bodies, &tcx, &effect_only, &empty_fields, &empty_sink, &narrowed, None).expect("certifies");
    assert!(!ok_recomp, "narrowed outer contract must trigger Phase C rollback");

    // 6. Direct `InHome` write followed by a nested unknown write still yields `Unknown` in outer.
    let mixed_src = "class N { id: i32 }\n\
class Q { id: i32\n link: ArenaRef<N> }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(3)\n\
    var h = Q(1, None)\n\
    val outer = { ->\n\
        h = Q(2, n)\n\
        val inner = { -> h = Q(5, n) }\n\
        inner()\n\
    }\n\
    outer()\n\
    return h.id\n\
}\n";
    let (m_tcx, m_bodies) = program_bodies(mixed_src);
    let m_sums = Summaries::of(&m_bodies, &m_tcx);
    let m_outer = m_sums
        .closure_writes
        .keys()
        .find(|k| body_named(&m_bodies, k).blocks.iter().flat_map(|b| &b.stmts).any(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }))))
        .expect("mixed outer closure");
    assert_eq!(m_sums.closure_writes[m_outer].get(&0), Some(&CaptureWrite::Unknown), "{:?}", m_sums.closure_writes[m_outer]);
}

#[test]
fn is_current_object_home_checks_old_and_param_home() {
    // Two sequential `InHome` writes in one closure: after the first write `st.f[h]` is gone (`Ident::Unknown`),
    // while `st.homed[h] == h` keeps `Home(h)` valid for the second write.
    let seq_src = "class N { id: i32 }\n\
class Q { id: i32\n link: ArenaRef<N> }\n\
fun main(): i32 {\n\
    val n: ArenaRef<N> = N(3)\n\
    var h = Q(1, None)\n\
    val g = { ->\n\
        h = Q(2, n)\n\
        h = Q(5, n)\n\
    }\n\
    g()\n\
    return h.id\n\
}\n";
    let (tcx, bodies) = program_bodies(seq_src);
    let sums = Summaries::of(&bodies, &tcx);
    let cl_name = sums.closure_writes.keys().find(|k| k.ends_with("$closure0")).expect("closure");
    assert_eq!(sums.closure_writes[cl_name].get(&0), Some(&CaptureWrite::InHome), "sequential InHome writes must preserve InHome");

    let cl = body_named(&bodies, cl_name);
    let h = Local(cl.locals.iter().position(|d| d.kind == LocalKind::Arg).expect("captured h param") as u32);
    let local_q = Local(cl.locals.iter().position(|d| d.kind == LocalKind::Temp && tcx.holds_object(d.ty) && !tcx.is_homed(d.ty)).expect("temp Q local") as u32);
    let cx = make_ctx(cl, &tcx, None, &sums);
    let d = Local(cl.locals.len() as u32 + 5);

    // 1. `ByAddress` param with `Ident::Cur` and `homed[h] == h` -> true.
    let mut cur = S::default();
    cur.f.insert(h, Own::Param(h));
    cur.homed.insert(h, h);
    assert!(cx.is_current_object_home(&cur, h, RegionId(0)));

    // 2. `ByAddress` param with `Ident::Unknown` (no `st.f`) and `homed[h] == h` -> true.
    let mut unk_kept = S::default();
    unk_kept.homed.insert(h, h);
    assert_eq!(cx.ident(&ArenaTarget::Home(h), RegionId(0), &unk_kept), Ident::Unknown);
    assert!(cx.is_current_object_home(&unk_kept, h, RegionId(0)));

    // 3. `Ident::Old` on a non-param local -> false.
    let mut local_old = S::default();
    local_old.f.insert(local_q, Own::Dyn(d));
    local_old.pv.insert(local_q, Pv::of_pairs(Some(BTreeMap::from([(d, Root::Old(None))]))));
    assert_eq!(cx.ident(&ArenaTarget::Home(local_q), RegionId(0), &local_old), Ident::Old(d));
    assert!(!cx.is_current_object_home(&local_old, local_q, RegionId(0)));

    // 4. `Ident::Old` on a `ByAddress` param -> false even if `homed[h] == h` was still set.
    let mut param_old = S::default();
    param_old.f.insert(h, Own::Dyn(d));
    param_old.pv.insert(h, Pv::of_pairs(Some(BTreeMap::from([(d, Root::Old(None))]))));
    param_old.homed.insert(h, h);
    assert_eq!(cx.ident(&ArenaTarget::Home(h), RegionId(0), &param_old), Ident::Old(d));
    assert!(!cx.is_current_object_home(&param_old, h, RegionId(0)));
    param_old.addr_open = true;
    let before_old = cx.addr_before(&param_old, &[h]);
    cx.addr_defined(&mut param_old, before_old, false, &mut |_, _| {}, None);
    assert!(!param_old.homed.contains_key(&h), "Ident::Old must not preserve symbolic homed via has_home");

    // 5. Reassigned `ByAddress` param that lost `homed[h]` -> false even with `Ident::Unknown` or `Ident::Cur`.
    let mut lost_unk = S::default();
    assert!(!cx.is_current_object_home(&lost_unk, h, RegionId(0)));
    lost_unk.f.insert(h, Own::Param(h));
    assert!(!cx.is_current_object_home(&lost_unk, h, RegionId(0)));

    // 6. CFG join of proof and no-proof drops `homed[h]`, so `is_current_object_home` returns false.
    let joined = join(&cur, &S::default());
    assert!(!cx.is_current_object_home(&joined, h, RegionId(0)));

    // 7. After losing home via an unknown write (`Alloc` in `Current`), a later `Home(h)` write stays `Unknown` (never resurrects `InHome`).
    let mut lose_bodies = bodies.clone();
    let lose_cl = lose_bodies.iter_mut().find(|b| b.name == *cl_name).unwrap();
    if let Some(arena) = lose_cl.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()).find_map(|s| match &mut s.kind {
        StmtKind::Alloc { arena: a @ ArenaTarget::Home(_), .. } => Some(a),
        _ => None,
    }) {
        *arena = ArenaTarget::Current;
    }
    let l_sums = Summaries::of(&lose_bodies, &tcx);
    assert_eq!(l_sums.closure_writes[cl_name].get(&0), Some(&CaptureWrite::Unknown));
}

#[test]
fn addressed_local_env_emits_typed_env_lifetime_with_user_name() {
    let src = "\
fun main(): i32 {\n\
    var cb: () -> i32 = { -> 1 }\n\
    val f = { ->\n\
        cb = { -> 2 }\n\
        0\n\
    }\n\
    return f() + cb()\n\
}\n";
    let (tcx, bodies) = program_bodies(src);
    let sums = Summaries::of(&bodies, &tcx);
    let cl = bodies.iter().find(|b| b.name.starts_with("main$closure") && b.env_modes.contains(&crate::hir::CaptureMode::ByAddress)).expect("writer closure");
    let cb = local_named(cl, "cb");
    let cx = make_ctx(cl, &tcx, None, &sums);
    let mut st = S::default();
    st.envs.insert(cb, std::rc::Rc::new(super::envs::Envs { stays: BTreeSet::from([super::envs::Key::At(Own::Lex(RegionId(0)))]), ..Default::default() }));
    let before = cx.addr_before(&st, &[cb]);
    let mut internal = Vec::new();
    cx.addr_defined(&mut st, before, false, &mut |_, m| internal.push(m), Some(0));
    assert!(internal.is_empty(), "addressed local env must not be reported as Internal: {internal:?}");
    let errs = std::mem::take(&mut cx.cur.borrow_mut().env_errs);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].0, Some(0));
    assert!(errs[0].1.contains("Conf: a closure environment from a local region is stored in"), "{errs:?}");
    assert!(errs[0].2.contains("`cb`") && !errs[0].2.contains(&format!("_{}", cb.0)), "{errs:?}");
}

#[test]
fn env_lifetime_stays_visible_in_legacy_into_parts_phase_b_reuse_and_rollback() {
    let src = "\
class H { f: () -> i32 }\n\
fun ok_sink(): H { return H({ -> 0 }) }\n\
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
    val c = mk(ok_sink())\n\
    return c()\n\
}\n";
    let (tcx, bodies) = program_bodies(src);
    certify::rollbacks_reset();
    let sums = Summaries::of(&bodies, &tcx);
    let mk = body_named(&bodies, "mk");

    // 1. Legacy `into_parts()` and `run_with()` retain EnvLifetime findings (now judged directly at the store).
    let (found_parts, _) = run_certified(mk, &tcx, None, &sums, false, false, false).expect("certifies").into_parts();
    assert!(
        found_parts.iter().any(|(_, _, m)| m.contains("E2D short: field store")),
        "into_parts must not drop EnvLifetime: {found_parts:?}"
    );
    let (found_run, ..) = run_with(mk, &tcx, None, &sums, false).expect("certifies");
    assert!(
        found_run.iter().any(|(_, _, m)| m.contains("E2D short: field store")),
        "run_with must not drop EnvLifetime: {found_run:?}"
    );

    // 2. Phase B/C must not publish contracts from an unverified body, and Phase C rollback must clear Phase B premises.
    let rb_src = "\
class N { id: i32 }\n\
class H { x: i32 }\n\
fun ok_sink(): H { return H(0) }\n\
fun bad(): i32 {\n\
    val a: ArenaRef<N> = N(1)\n\
    return if val x = a { x.id } else { 0 }\n\
}\n\
fun main(): i32 {\n\
    val s = ok_sink()\n\
    return bad() + s.x\n\
}\n";
    let (tcx_r, mut bodies_r) = program_bodies(rb_src);
    let bad_b = bodies_r.iter_mut().find(|b| b.name == "bad").unwrap();
    let n_arena = bad_b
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
            if *dst == n_arena {
                *scoped = true;
            }
        }
        if let StmtKind::RegisterStrongRoot { arena: a, owner, .. } = &mut s.kind {
            if *a == n_arena {
                *owner = ArenaTarget::Root;
            }
        }
    }
    certify::rollbacks_reset();
    let sums_r = Summaries::of(&bodies_r, &tcx_r);
    assert!(certify::rollbacks() > 0, "failure in Phase C must preserve rollback");
    assert!(sums_r.ret_in_sink.is_empty(), "rollback must clear Phase B ret_in_sink premise: {:?}", sums_r.ret_in_sink);
    assert!(!sums_r.field_preserving.contains("bad"));
    assert!(!sums_r.cap_results.contains_key("bad"));
    assert!(!sums_r.effects.contains_key("bad"));
    assert!(!sums_r.field_effects.contains_key("bad"));

    // 3. `LocallyChecked::into_parts()` also retains EnvLifetime from `addressed.rs` caller-variable store.
    let addr_src = "\
fun main(): i32 {\n\
    var cb: () -> i32 = { -> 1 }\n\
    val f = { ->\n\
        val k = 7\n\
        cb = move (k) { -> k }\n\
        0\n\
    }\n\
    return f() + cb()\n\
}\n";
    let (tcx_a, mut bodies_a) = program_bodies(addr_src);
    let cl_mut = bodies_a.iter_mut().find(|b| b.name.starts_with("main$closure") && b.env_modes.contains(&crate::hir::CaptureMode::ByAddress)).expect("writer closure");
    let arena = cl_mut
        .blocks
        .iter_mut()
        .flat_map(|b| &mut b.stmts)
        .find_map(|s| match &mut s.kind {
            StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) if !captures.is_empty() => Some(arena),
            _ => None,
        })
        .expect("closure literal with capture");
    *arena = ArenaTarget::Current;
    let sums_a = Summaries::of(&bodies_a, &tcx_a);
    let cl_a = bodies_a.iter().find(|b| b.name.starts_with("main$closure") && b.env_modes.contains(&crate::hir::CaptureMode::ByAddress)).unwrap();
    let (found_a, _) = run_certified(cl_a, &tcx_a, None, &sums_a, false, false, false).expect("certifies").into_parts();
    assert!(
        found_a.iter().any(|(_, _, m)| m.contains("E2D short: left in captured _1")),
        "into_parts must retain addressed EnvLifetime: {found_a:?}"
    );
}
