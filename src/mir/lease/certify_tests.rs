//! Targeted tests and fault-injection mutations for E2a certification (C1, C2, C5, C6; RFC 0009 §4).

use std::collections::{BTreeMap, BTreeSet};

use super::buf_tests::{body_named as find_body, program_bodies as build};
use super::calls::{BufEffects, BufResult};
use super::certify::{self, fault_guard, order_guard, rollbacks, rollbacks_reset, Phase, QueueOrder, Rule, SolverFault};
use super::*;
use crate::mir::safepoint::{verify_program, verify_safepoints_with, verify_with_contracts};

fn expect_c5(bodies: &[Body], tcx: &TyCtx, sums: &Summaries, ev: Option<&ContainedEvidence>, label: &str, needle: &str) {
    let err = verify_with_contracts(bodies.to_vec(), tcx, sums, ev).err().unwrap_or_else(|| panic!("{label} must fail C5"));
    assert!(err.errors[0].message.contains("(C5)") && err.errors[0].message.contains(needle), "{label}: {err:?}");
}

const LOOP_PROG: &str = "class N { id: i32 }\n\
fun id(x: ArenaRef<N>): ArenaRef<N> { return x }\n\
fun main(): i32 {\n\
    var a: ArenaRef<N> = N(1)\n\
    var b: ArenaRef<N> = N(2)\n\
    var i = 0\n\
    while (i < 3) {\n\
        val tmp = a\n\
        a = id(b)\n\
        b = tmp\n\
        i = i + 1\n\
    }\n\
    return if val x = a { x.id } else { 0 }\n\
}\n";

#[test]
fn empty_body_is_rejected_without_panicking() {
    let (tcx, bodies) = build("fun f(): i32 { return 1 }\nfun main(): i32 { return f() }\n");
    let mut empty = find_body(&bodies, "f").clone();
    empty.blocks.clear();
    let err = verify_program(vec![empty], &tcx).err().expect("empty body must be rejected");
    assert_eq!(err.function, "f");
    assert_eq!(err.errors[0].block, None);
    assert_eq!(err.errors[0].message, "body has no blocks");
}

#[test]
fn an_entry_state_below_the_parameters_is_refused() {
    let (tcx, bodies) = build("class N { id: i32 }\nfun f(x: N): i32 { return x.id }\nfun main(): i32 { return f(N(1)) }\n");
    let _guard = fault_guard(SolverFault { weaken_entry: true, ..Default::default() });
    let err = verify_program(bodies, &tcx).err().expect("C1 must reject weakened entry state");
    assert_eq!(err.function, "f");
    assert!(!err.is_env_lifetime_only(), "C1 must stay Internal: {err:?}");
    assert!(err.errors[0].message.contains("(C1)"), "{err:?}");
}

#[test]
fn broken_solver_mutations_are_rejected_by_c2() {
    let (tcx, bodies) = build(LOOP_PROG);
    for (name, fault) in [
        ("drop_requeue", SolverFault { drop_requeue: true, ..Default::default() }),
        ("skip_join", SolverFault { skip_join: true, ..Default::default() }),
        ("skip_first_edge_to_new", SolverFault { skip_first_edge_to_new: true, ..Default::default() }),
    ] {
        let _guard = fault_guard(fault);
        let err = verify_program(bodies.clone(), &tcx).err().unwrap_or_else(|| panic!("{name} must be rejected"));
        assert!(err.errors[0].message.contains("(C2)"), "{name}: {err:?}");
    }
}

#[test]
fn a_lost_edge_is_not_an_infeasible_one() {
    let (tcx, bodies) = build("class N { id: i32 }\nfun main(): i32 {\n    val r: Ref<N> = N(1)\n    return if val x = r { x.id } else { 0 }\n}\n");
    for (name, fault) in [
        ("drop_edge_entry", SolverFault { drop_edge_entry: true, ..Default::default() }),
        ("skip_feasible_switch_edge", SolverFault { skip_feasible_switch_edge: true, ..Default::default() }),
    ] {
        let _guard = fault_guard(fault);
        let err = verify_program(bodies.clone(), &tcx).err().unwrap_or_else(|| panic!("{name} must be rejected"));
        assert!(err.errors[0].message.contains("(C2)"), "{name}: {err:?}");
    }
}

#[test]
fn missing_obs_and_second_switch_on_same_flag() {
    let (tcx, bodies) = build("class N { id: i32 }\nfun main(): i32 {\n    val r: Ref<N> = N(1)\n    return if val x = r { x.id } else { 0 }\n}\n");
    let (obs, flag) = (Local(10), Local(11));
    let mut synth = find_body(&bodies, "main").clone();
    let tpl = synth.blocks[0].term.as_ref().unwrap().clone();
    let term = |kind| Some(Terminator { kind, ..tpl.clone() });
    let ret = || Block { stmts: vec![], term: term(TermKind::Return) };
    // Flag without observation entry: `edges` returns None, `ruled_out` must reject it (C2).
    synth.blocks = vec![
        Block { stmts: vec![], term: term(TermKind::Switch { value: Operand::Copy(Place::local(flag)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) }) },
        ret(),
        ret(),
    ];
    let sums = Summaries::default();
    let cx_s = make_ctx(&synth, &tcx, None, &sums);
    let mut s0 = S::default();
    s0.flag.insert(flag, obs);
    let sol_s = certify::solve(s0.clone(), &|i| cx_s.succs(i), &|i, s, r| { cx_s.block(i, s, r); }, &|i, s| cx_s.edges(i, s), &join);
    let err = certify::certify(&cx_s, &s0, &sol_s, false).err().expect("flag without obs must fail C2");
    assert_eq!(err.rule, Rule::C2);
    assert!(err.what.contains("skipped"), "{err:?}");

    // Second `Switch` on the same flag after the first already narrowed `obs` to `{Pinned}`: genuinely ruled out -> accepted.
    synth.blocks = vec![
        Block { stmts: vec![], term: term(TermKind::Switch { value: Operand::Copy(Place::local(flag)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }) },
        Block { stmts: vec![], term: term(TermKind::Switch { value: Operand::Copy(Place::local(flag)), cases: vec![(1, BlockId(3))], otherwise: BlockId(2) }) },
        ret(),
        ret(),
    ];
    let cx_s2 = make_ctx(&synth, &tcx, None, &sums);
    let mut s_obs = S::default();
    s_obs.flag.insert(flag, obs);
    s_obs.obs.insert(obs, Obs { st: BTreeSet::from([ObsSt::Pinned, ObsSt::NoPin]), born: BTreeSet::new(), target: BTreeSet::new() });
    let sol_s2 = certify::solve(s_obs.clone(), &|i| cx_s2.succs(i), &|i, s, r| { cx_s2.block(i, s, r); }, &|i, s| cx_s2.edges(i, s), &join);
    assert!(certify::certify(&cx_s2, &s_obs, &sol_s2, false).is_ok(), "second switch on narrowed flag must pass");
    assert!(sol_s2.get(3).is_none(), "ruled-out block stays unreachable");
}

#[test]
fn solution_edits_missing_reachable_extra_unreachable_and_looser_valid() {
    let (tcx, bodies) = build("class N { id: i32 }\nfun main(): i32 {\n    val x = N(1)\n    return x.id\n}\n");
    let mut main = find_body(&bodies, "main").clone();
    let tpl = main.blocks[0].term.as_ref().unwrap().clone();
    main.blocks.push(Block { stmts: vec![], term: Some(Terminator { kind: TermKind::Return, ..tpl }) });
    let dead_bi = main.blocks.len() - 1;
    let sums = Summaries::default();
    let cx = make_ctx(&main, &tcx, None, &sums);
    let entry = entry_state(&cx);
    let mut sol = certify::solve(entry.clone(), &|i| cx.succs(i), &|i, s, r| { cx.block(i, s, r); }, &|i, s| cx.edges(i, s), &join);
    // Extra state for unreachable block (even violating shape!) is ignored and emits no diagnostics.
    let mut dead_st = S::default();
    dead_st.pending.insert((Local(0), Own::Root));
    sol.insert_for_test(dead_bi, dead_st);
    let ok = certify::certify(&cx, &entry, &sol, false).expect("unreachable block state must be ignored");
    assert!(ok.into_parts().0.is_empty());
    // Alternative valid solution with an extra may-fact (`maybe`) is accepted.
    let mut looser = sol.get(0).unwrap().clone();
    looser.maybe.insert(Own::Dyn(Local(99)));
    sol.insert_for_test(0, looser);
    assert!(certify::certify(&cx, &entry, &sol, false).is_ok());
    // Removing a reachable block state fails C2.
    sol.remove_for_test(0);
    let err = certify::certify(&cx, &entry, &sol, false).err().expect("missing bb0 must fail");
    assert_eq!(err.rule, Rule::C1);
}

#[test]
fn leq_direction_rooted_shape_and_domain_obligations() {
    let l = Local(1);
    let r0 = Own::Lex(RegionId(0));
    // Reversed `leq` accepts conflicting `registered` regions; correct `leq` refuses them.
    let mut e = S::default();
    e.registered.insert(l, RegionId(0));
    let mut x = S::default();
    x.registered.insert(l, RegionId(1));
    assert!(!certify::leq(&e, &x, &join));
    {
        let _rev = fault_guard(SolverFault { reverse_leq: true, ..Default::default() });
        assert!(certify::leq(&e, &x, &join), "reversed leq wrongly accepts conflicting registered regions");
    }
    // `rooted` without `maybe` violates shape.
    let mut bad_shape = S::default();
    bad_shape.rooted.insert(l, r0);
    assert!(certify::shape(&bad_shape).is_err());
    // Must-facts only in `x`, may-facts only in `e`, and missing `refs`/`carrier`/`pts`/`pv` in `e` (unknown) while present in `x` all fail `leq`.
    let mut must_x = S::default();
    must_x.f.insert(l, r0);
    assert!(!certify::leq(&S::default(), &must_x, &join), "must only in x");
    let mut may_e = S::default();
    may_e.maybe.insert(r0);
    assert!(!certify::leq(&may_e, &S::default(), &join), "may only in e");
    for (name, x_st) in [
        ("refs", S { refs: BTreeMap::from([(l, BTreeSet::from([r0]))]), ..S::default() }),
        ("carrier", S { carrier: BTreeMap::from([(l, BTreeSet::from([super::ends::End::Arena(r0)]))]), ..S::default() }),
        ("pts", S { pts: BTreeMap::from([(l, BTreeSet::from([0]))]), ..S::default() }),
        ("pv", S { pv: BTreeMap::from([(l, Pv::of_pairs(Some(BTreeMap::new())))]), ..S::default() }),
    ] {
        assert!(!certify::leq(&S::default(), &x_st, &join), "{name} missing in e");
    }
}

#[test]
fn rooted_without_maybe_fails_c2_in_both_edge_orders() {
    let (tcx, bodies) = build("class N { id: i32 }\nfun make(): ArenaRef<N> { return N(1) }\nfun main(): i32 { val z = make()\n return if val x = z { x.id } else { 0 } }\n");
    let mut make = find_body(&bodies, "make").clone();
    let before: usize = make.blocks.iter().map(|b| b.stmts.len()).sum();
    make.blocks.iter_mut().for_each(|b| b.stmts.retain(|s| !matches!(s.kind, StmtKind::ArenaCreateDynamic { .. })));
    assert!(make.blocks.iter().map(|b| b.stmts.len()).sum::<usize>() < before);
    for flip in [false, true] {
        let mut b = make.clone();
        if flip {
            for blk in &mut b.blocks {
                if let Some(t) = &mut blk.term {
                    if let TermKind::Switch { cases, otherwise, .. } = &mut t.kind {
                        if let Some((_, c)) = cases.first_mut() {
                            std::mem::swap(c, otherwise);
                        }
                    }
                }
            }
        }
        let err = verify_program(vec![b], &tcx).err().expect("missing ArenaCreateDynamic must fail C2");
        assert!(err.errors[0].message.contains("(C2)") && err.errors[0].message.contains("rooted"), "{err:?}");
    }
}

#[test]
fn c5_rejects_strengthened_properties_and_stale_contracts() {
    // 1. `ref_results`, `ret_in_sink`, `field_preserving`, `field_effects`, `adapts`, `captures_refs_only`, `sigs`, `views`.
    let src = "class N { id: i32 }\n\
class H { n: N }\n\
fun mk(n: N): H { return H(move n) }\n\
fun relay(x: ArenaRef<N>): ArenaRef<N> { return x }\n\
fun mutator(h: &rw H, n: N) { h.n = move n }\n\
fun main(): i32 {\n\
    val x: ArenaRef<N> = N(1)\n\
    val r = relay(x)\n\
    var h = mk(N(2))\n\
    mutator(&rw h, N(3))\n\
    return if val v = r { v.id } else { 0 }\n\
}\n";
    let (tcx, bodies) = build(src);
    let (sums, ev) = Summaries::of_checked(&bodies, &tcx).expect("valid");
    assert!(verify_with_contracts(bodies.clone(), &tcx, &sums, ev.as_ref()).is_ok());

    let check = |label: &str, bad: &Summaries, needle: &str| expect_c5(&bodies, &tcx, bad, ev.as_ref(), label, needle);

    let mut s = sums.clone();
    s.ref_results.insert("relay".into(), BTreeSet::new());
    check("ref_results narrowed", &s, "ref_results contract for");

    let mut s = sums.clone();
    s.ret_in_sink.insert("relay".into());
    check("ret_in_sink forged", &s, "ret_in_sink contract for");

    let mut s = sums.clone();
    s.field_preserving.insert("mutator".into());
    check("field_preserving forged", &s, "field_preserving contract for");

    let mut s = sums.clone();
    s.field_effects.insert("mutator".into(), FieldEffects::empty());
    check("field_effects narrowed", &s, "field_effects contract for");

    let mut s = sums.clone();
    s.captures_refs_only.insert("nonexistent".into());
    check("uncertified key", &s, "names uncertified body");

    let mut s = sums.clone();
    s.sigs.remove("relay");
    check("sigs mismatch", &s, "sigs contract");

    let mut s = sums.clone();
    s.views.insert("N".into(), "Other".into());
    let err = certify::check_program_c5(&bodies, &tcx, &s, ev.as_ref()).expect("views mismatch must fail C5");
    assert!(err.1.rule == Rule::C5 && err.1.what.contains("views contract"), "{err:?}");

    // 2. `contained_fields` forged for `y.f = x.f`, missing Phase B premise, and stale callee body.
    let cf_src = "class A { id: i32 }\n\
class B { a: A }\n\
fun copy_field(x: B, y: &rw B) { y.a = x.a }\n\
fun mk(): B { return B(A(1)) }\n\
fun main(): i32 {\n\
    val x = mk()\n\
    var y = mk()\n\
    copy_field(x, &rw y)\n\
    return y.a.id\n\
}\n";
    let (cf_tcx, cf_bodies) = build(cf_src);
    let (cf_sums, cf_ev) = Summaries::of_checked(&cf_bodies, &cf_tcx).expect("valid");
    let mut forged = cf_sums.clone();
    forged.contained_fields.insert(FieldId { class: "B".into(), index: 0 });
    expect_c5(&cf_bodies, &cf_tcx, &forged, cf_ev.as_ref(), "forged contained_fields", "contained_fields");
    // Stale contract after changing direct callee `mk` (its allocation moves out of `result_sink` into `r0`, still structurally valid).
    let mut stale_bodies = bodies.clone();
    let mk_b = stale_bodies.iter_mut().find(|b| b.name == "mk").unwrap();
    for s in mk_b.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        if let StmtKind::Alloc { arena, .. } = &mut s.kind {
            *arena = ArenaTarget::Region(RegionId(0));
        }
    }
    assert!(sums.ret_in_sink.contains("mk"), "mk must be in ret_in_sink: {:?}", sums.ret_in_sink);
    expect_c5(&stale_bodies, &tcx, &sums, ev.as_ref(), "stale callee contract", "ret_in_sink contract for `mk`");
    // Non-empty `contained_fields` fixture: check Phase B premise and missing evidence rejections.
    let cp_src = "class Inner { id: i32 }\n\
class Outer { inner: Inner }\n\
fun build_outer(): Outer { return Outer(Inner(1)) }\n\
fun main(): i32 {\n\
    val o = build_outer()\n\
    return o.inner.id\n\
}\n";
    let (cp_tcx, cp_bodies) = build(cp_src);
    let (cp_sums, cp_ev) = Summaries::of_checked(&cp_bodies, &cp_tcx).expect("valid");
    assert!(!cp_sums.contained_fields.is_empty(), "fixture must prove contained_fields: {:?}", cp_sums.contained_fields);
    let mut weakened = cp_sums.clone();
    weakened.ret_in_sink.remove("build_outer");
    expect_c5(&cp_bodies, &cp_tcx, &weakened, cp_ev.as_ref(), "missing Phase B premise", "Phase B ret_in_sink premise");
    expect_c5(&cp_bodies, &cp_tcx, &cp_sums, None, "missing Phase B evidence", "no Phase B audit evidence");

    // 3. `cap_results`, `captures_refs_only` (real body), `env_modes`, `read_only_captures`, `closures_keep`, and stale closure body `field_effects`.
    let cl_src = "class N { id: i32 }\n\
fun make_cb(x: ArenaRef<N>): () -> i32 {\n\
    val r: Ref<N> = x\n\
    return move (r) { -> r?.id ?: 0 }\n\
}\n\
fun main(): i32 {\n\
    val x: ArenaRef<N> = N(5)\n\
    val f = make_cb(x)\n\
    return f()\n\
}\n";
    let (cl_tcx, cl_bodies) = build(cl_src);
    let (cl_sums, cl_ev) = Summaries::of_checked(&cl_bodies, &cl_tcx).expect("valid");
    let cl_name = cl_sums.env_modes.keys().next().expect("closure body").clone();
    assert!(cl_sums.cap_results.contains_key("make_cb"), "fixture must have cap_results: {:?}", cl_sums.cap_results);
    assert!(cl_sums.adapts.get("make_cb").is_some_and(|a| !a.is_empty()), "fixture must adapt: {:?}", cl_sums.adapts);

    let mut s = cl_sums.clone();
    s.adapts.insert("make_cb", BTreeSet::new());
    expect_c5(&cl_bodies, &cl_tcx, &s, cl_ev.as_ref(), "adapts narrowed", "adapts contract for `make_cb`");

    let mut s = cl_sums.clone();
    s.cap_results.insert("make_cb".into(), BTreeSet::new());
    expect_c5(&cl_bodies, &cl_tcx, &s, cl_ev.as_ref(), "cap_results narrowed", "cap_results contract for `make_cb`");

    // Real body where `captures_refs_only` is false: capturing a mutable `ArenaRef` by address.
    let ar_src = "class N { id: i32 }\n\
fun make_ar(x: ArenaRef<N>): i32 {\n\
    var r: ArenaRef<N> = x\n\
    val f = { -> r = None }\n\
    f()\n\
    return if val n = r { n.id } else { 0 }\n\
}\n\
fun main(): i32 {\n\
    val x: ArenaRef<N> = N(5)\n\
    return make_ar(x)\n\
}\n";
    let (ar_tcx, ar_bodies) = build(ar_src);
    let (ar_sums, ar_ev) = Summaries::of_checked(&ar_bodies, &ar_tcx).expect("valid");
    assert!(verify_with_contracts(ar_bodies.clone(), &ar_tcx, &ar_sums, ar_ev.as_ref()).is_ok(), "genuine ar_sums must pass C5");
    assert!(!ar_sums.captures_refs_only.contains("make_ar"), "make_ar must not be captures_refs_only: {:?}", ar_sums.captures_refs_only);
    let mut forged_cro = ar_sums;
    forged_cro.captures_refs_only.insert("make_ar".into());
    expect_c5(&ar_bodies, &ar_tcx, &forged_cro, ar_ev.as_ref(), "captures_refs_only forged on real body", "captures_refs_only contract for `make_ar`");

    let mut s = cl_sums.clone();
    s.env_modes.get_mut(&cl_name).unwrap().clear();
    let err = certify::check_program_c5(&cl_bodies, &cl_tcx, &s, cl_ev.as_ref()).expect("env_modes mismatch must fail C5");
    assert!(err.1.rule == Rule::C5 && err.1.what.contains("env_modes"), "{err:?}");

    let mut s = cl_sums.clone();
    s.read_only_captures.get_mut(&cl_name).unwrap().clear();
    expect_c5(&cl_bodies, &cl_tcx, &s, cl_ev.as_ref(), "read_only_captures mismatch", "read_only_captures contract");

    let mut s = cl_sums.clone();
    s.closures_keep = true;
    s.adapts.remove(&cl_name);
    expect_c5(&cl_bodies, &cl_tcx, &s, cl_ev.as_ref(), "closures_keep with unknown closure adapts", "closures_keep");

    // Stale contract after changing the closure body (now writes a field while `field_effects` claims empty).
    let mut s = cl_sums.clone();
    let mut modified = cl_bodies.clone();
    let cb = modified.iter_mut().find(|b| b.name == cl_name).unwrap();
    let tpl = cb.blocks[4].stmts[0].clone();
    cb.blocks[4].stmts.insert(1, Statement { kind: StmtKind::Assign(Place { local: Local(6), proj: vec![Proj::Deref, Proj::Field(0)] }, Rvalue::Use(Operand::Const(Const::Int(1)))), ..tpl });
    s.field_effects.insert(cl_name.clone(), FieldEffects::empty());
    expect_c5(&modified, &cl_tcx, &s, cl_ev.as_ref(), "stale closure body contract", "field_effects contract");

    // 4. `buf` and `effects` strengthened beyond proof.
    let buf_src = "class H {\n    n: i32\n    unsafe fun grow_it(b: Buf<i32>): Buf<i32> {\n        return bufGrow(&b, 4)\n    }\n    unsafe fun mk(cap: i32): Buf<i32> { return bufAlloc::<i32>(arenaOf(this), cap) }\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val b = h.mk(2)\n        val _ = h.grow_it(b)\n        return 0\n    }\n}\n";
    let (b_tcx, b_bodies) = build(buf_src);
    let (b_sums, b_ev) = Summaries::of_checked(&b_bodies, &b_tcx).expect("valid");
    assert!(b_sums.buf.contains_key("H.mk"), "fixture must have buf: {:?}", b_sums.buf);
    let mut s = b_sums.clone();
    s.buf.insert("H.mk".into(), BufResult::Forwarded(0));
    let mk_only = vec![find_body(&b_bodies, "H.mk").clone()];
    expect_c5(&mk_only, &b_tcx, &s, b_ev.as_ref(), "buf contract forged", "buf contract for `H.mk`");
    assert!(b_sums.effects.contains_key("H.grow_it"), "fixture must have effects: {:?}", b_sums.effects);
    let mut s = b_sums.clone();
    s.effects.insert("H.grow_it".into(), BufEffects { requires: BTreeMap::new(), relocates: BTreeSet::new(), fields: super::calls::FieldGrowth::NoGrowth, adapts: BTreeSet::new() });
    expect_c5(&b_bodies, &b_tcx, &s, b_ev.as_ref(), "effects weakened", "effects contract for `H.grow_it`");
}

#[test]
fn diagnostics_come_only_from_replay_not_from_solver_visits() {
    let saw_solver = std::cell::Cell::new(false);
    let mut replay_msgs = Vec::new();
    let sol = certify::solve(
        0u32,
        &|_| vec![],
        &|_, st, rep| {
            *st = 1;
            saw_solver.set(true);
            rep(None, "solver-only-diag".into());
        },
        &|_, _| vec![],
        &|a, b| (*a).max(*b),
    );
    assert!(saw_solver.get());
    assert_eq!(sol.get(0), Some(&0));
    // `solve` discards `rep` calls; verify `certify` collects diagnostics from the settled state.
    let (tcx, bodies) = build("class N { id: i32 }\nfun bad(): i32 {\n    val x: ArenaRef<N> = N(1)\n    return if val y = x { y.id } else { 0 }\n}\nfun main(): i32 { return bad() }\n");
    let mut b = find_body(&bodies, "bad").clone();
    for s in b.blocks.iter_mut().flat_map(|blk| &mut blk.stmts) {
        if let StmtKind::ArenaCreateDynamic { scoped, .. } = &mut s.kind {
            *scoped = true;
        }
        if let StmtKind::RegisterStrongRoot { owner, .. } = &mut s.kind {
            *owner = ArenaTarget::Root;
        }
    }
    let sums = Summaries::default();
    let cx = make_ctx(&b, &tcx, None, &sums);
    let entry = entry_state(&cx);
    let sol2 = certify::solve(entry.clone(), &|i| cx.succs(i), &|i, st, rep| {
        cx.block(i, st, &mut |_, _| {
            rep(None, "solver-only-diag".into());
        });
    }, &|i, st| cx.edges(i, st), &join);
    let checked = certify::certify(&cx, &entry, &sol2, false).expect("certified");
    replay_msgs.extend(checked.into_parts().0.into_iter().map(|(_, _, m)| m));
    assert!(replay_msgs.iter().all(|m| !m.contains("solver-only-diag")), "{replay_msgs:?}");
    assert!(replay_msgs.iter().any(|m| m.starts_with("Conf:")), "diagnostic omitted in solver must still appear from replay: {replay_msgs:?}");
}

#[test]
fn sp_filter_does_not_swallow_certificate_errors() {
    let (tcx, bodies) = build(LOOP_PROG);
    let main = find_body(&bodies, "main");
    let sums = Summaries::of(&bodies, &tcx);
    let _guard = fault_guard(SolverFault { drop_requeue: true, ..Default::default() });
    let errs = verify_safepoints_with(main, &tcx, &sums);
    assert!(errs.iter().any(|e| e.message.contains("internal certificate error (C2)")), "{errs:?}");
}

#[test]
fn broken_solver_in_phase_b_or_c_and_in_recursive_scc_fails_closed() {
    let rec_src = "class N { id: i32 }\n\
fun id(x: ArenaRef<N>): ArenaRef<N> { return x }\n\
fun ping(a: ArenaRef<N>, n: i32): i32 {\n\
    if (n <= 0) { return if val x = a { x.id } else { 0 } }\n\
    return pong(id(a), n - 1)\n\
}\n\
fun pong(a: ArenaRef<N>, n: i32): i32 {\n\
    val r: Ref<N> = a\n\
    return ping(r, n - 1)\n\
}\n\
fun main(): i32 { return ping(N(1), 2) }\n";
    let (tcx, bodies) = build(rec_src);
    assert!(verify_program(bodies.clone(), &tcx).is_ok());
    // `id` exports `ref_results`, so Phase C does NOT reuse Phase B for `ping`/`pong` and `solve` actually runs in Phase C.
    for phase in [Phase::PhaseB, Phase::PhaseC] {
        let _guard = fault_guard(SolverFault { skip_join: true, only_phase: Some(phase), ..Default::default() });
        let err = verify_program(bodies.clone(), &tcx).err().unwrap_or_else(|| panic!("{phase:?} must fail"));
        assert!(err.errors[0].message.contains("(C2)"), "{phase:?}: {err:?}");
    }
    // Rollback rebuild without premises (`phase_b = None`): attempt 1 in `PhaseC` must finish cleanly and trigger rollback;
    // the fault fires only inside `PhaseCRollback`.
    let rb_src = "class Inner { id: i32 }\n\
class Outer { inner: Inner }\n\
fun build_outer(): Outer { return Outer(Inner(1)) }\n\
fun bad(): i32 {\n\
    var a: ArenaRef<Inner> = Inner(1)\n\
    var b: ArenaRef<Inner> = Inner(2)\n\
    var i = 0\n\
    while (i < 2) { val t = a\n a = b\n b = t\n i = i + 1 }\n\
    return if val x = a { x.id } else { 0 }\n\
}\n\
fun main(): i32 { val o = build_outer()\n return o.inner.id + bad() }\n";
    let (rb_tcx, mut rb_bodies) = build(rb_src);
    // Inject a normal `Conf` error into `bad` so Phase C runs its rollback rebuild with `phase_b = None`.
    let bad = rb_bodies.iter_mut().find(|b| b.name == "bad").unwrap();
    for s in bad.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        if let StmtKind::ArenaCreateDynamic { scoped, .. } = &mut s.kind {
            *scoped = true;
        }
    }
    rollbacks_reset();
    let _guard = fault_guard(SolverFault { skip_join: true, only_phase: Some(Phase::PhaseCRollback), only_body: Some("bad"), ..Default::default() });
    let err = verify_program(rb_bodies.clone(), &rb_tcx).err().expect("PhaseC rollback rebuild must fail C2");
    assert_eq!(rollbacks(), 1, "rollback rebuild must actually execute once");
    assert_eq!(err.function, "bad");
    assert!(err.errors[0].message.contains("(C2)"), "{err:?}");
    #[cfg(feature = "codegen")]
    {
        let mut checked = crate::frontend::check(rb_src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let rb_in: Vec<_> = rb_bodies.into_iter().map(Ok).collect();
        rollbacks_reset();
        crate::codegen::llvm::lower_calls_reset();
        let ctx = inkwell::context::Context::create();
        let res = crate::codegen::llvm::emit_module_from(&ctx, &mono, &rb_tcx, None, rb_in);
        assert!(res.is_err(), "rollback certificate failure must reject lowering");
        assert_eq!(rollbacks(), 1, "rollback rebuild must run before rejecting lowering");
        assert_eq!(crate::codegen::llvm::lower_calls(), 0, "lowering must not start after rollback failure");
    }
}

#[test]
fn queue_orders_agree_on_diagnostics_and_certify() {
    let g_fixture = "class Node { id: i32\n parent: ArenaRef<Node> }\n\
class Wrap { node: ArenaRef<Node> }\n\
fun main(): i32 {\n\
    var saved: ArenaRef<Wrap> = None\n\
    {\n\
        val parent = Node(1, None)\n\
        val wrap = Wrap(Node(2, parent))\n\
        saved = wrap\n\
    }\n\
    if val w = saved {\n\
        if val n = w.node {\n\
            if val p = n.parent { return p.id }\n\
        }\n\
    }\n\
    return 0\n\
}\n";
    for src in [LOOP_PROG, g_fixture] {
        let (tcx, bodies) = build(src);
        let mut baseline = None;
        for order in [QueueOrder::Fifo, QueueOrder::Lifo, QueueOrder::Random(1), QueueOrder::Random(2), QueueOrder::Random(3), QueueOrder::Random(4), QueueOrder::Random(5)] {
            let _o = order_guard(order);
            let res = verify_program(bodies.clone(), &tcx).map(|_| ()).map_err(|r| (r.function, r.errors));
            assert!(res.is_ok(), "{order:?}: {res:?}");
            match &baseline {
                None => baseline = Some(res),
                Some(b) => assert_eq!(&res, b, "{order:?}"),
            }
        }
    }
}

#[test]
#[cfg(feature = "codegen")]
fn invalid_certificate_blocks_lowering_and_emit_mir() {
    let src = "class N { id: i32 }\n\
fun id(x: ArenaRef<N>): ArenaRef<N> { return x }\n\
fun first(): i32 { return 1 }\n\
fun last(): i32 {\n\
    var a: ArenaRef<N> = N(1)\n\
    var b: ArenaRef<N> = N(2)\n\
    var i = 0\n\
    while (i < 2) {\n\
        val t = a\n\
        a = id(b)\n\
        b = t\n\
        i = i + 1\n\
    }\n\
    return if val x = a { x.id } else { 0 }\n\
}\n\
fun main(): i32 { return first() + last() }\n";
    let mut checked = crate::frontend::check(src);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let bodies: Vec<_> = crate::mir::build::build_program(&mono, &checked.tcx).unwrap().into_iter().map(Ok).collect();

    // Positive control: lowering actually runs when certificates are valid.
    crate::codegen::llvm::lower_calls_reset();
    let ctx = inkwell::context::Context::create();
    let ok = crate::codegen::llvm::emit_module_from(&ctx, &mono, &checked.tcx, None, bodies.clone());
    assert!(ok.is_ok(), "positive control failed: {ok:?}");
    assert!(crate::codegen::llvm::lower_calls() > 0, "positive control must enter lowering");

    // Negative control: certificate broken only for `last` (in Final, PhaseB, PhaseC) enters lowering 0 times.
    for fault in [
        SolverFault { skip_join: true, only_body: Some("last"), only_phase: Some(Phase::Final), ..Default::default() },
        SolverFault { skip_join: true, only_body: Some("last"), only_phase: Some(Phase::PhaseB), ..Default::default() },
        SolverFault { skip_join: true, only_body: Some("last"), only_phase: Some(Phase::PhaseC), ..Default::default() },
    ] {
        crate::codegen::llvm::lower_calls_reset();
        let _g = fault_guard(fault);
        let ctx = inkwell::context::Context::create();
        let res = crate::codegen::llvm::emit_module_from(&ctx, &mono, &checked.tcx, None, bodies.clone());
        assert!(res.is_err(), "{fault:?}: emit_module_from must fail");
        assert_eq!(crate::codegen::llvm::lower_calls(), 0, "{fault:?}: lowering must not start");
    }

    // `emit_mir` also fails closed when a certificate is broken.
    let checked2 = crate::frontend::check(src);
    let _g = fault_guard(SolverFault { skip_join: true, only_body: Some("last"), ..Default::default() });
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::mir::emit::emit_mir(&checked2)));
    assert!(panicked.is_err(), "emit_mir must reject invalid certificate");
}

#[test]
#[ignore = "full corpus across 7 queue orders; run explicitly during validation"]
fn corpus_certifies_in_seven_queue_orders() {
    fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
            if e.is_dir() {
                walk(&e, out);
            } else if e.extension().is_some_and(|x| x == "bork") {
                out.push(e);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for d in ["programs/build", "programs/check"] {
        walk(&root.join(d), &mut files);
    }
    files.sort();
    let orders = [QueueOrder::Fifo, QueueOrder::Lifo, QueueOrder::Random(1), QueueOrder::Random(2), QueueOrder::Random(3), QueueOrder::Random(4), QueueOrder::Random(5)];
    let (mut checked_programs, mut checked_bodies) = (0usize, 0usize);
    for path in &files {
        let mut c = crate::frontend::check_allowing_unsafe(&std::fs::read_to_string(path).unwrap());
        if !c.is_ok() {
            continue;
        }
        let (Some(h), Some(r)) = (c.hir.take(), c.report.take()) else { continue };
        let Ok(m) = crate::mono::monomorphize(&h, &mut c.tcx, &r) else { continue };
        let Ok(bodies) = crate::mir::build::build_program(&m, &c.tcx) else { continue };
        checked_programs += 1;
        checked_bodies += bodies.len();
        let mut base = None;
        for order in orders {
            let _o = order_guard(order);
            let res = verify_program(bodies.clone(), &c.tcx).map(|_| ()).map_err(|r| (r.function, r.errors));
            if let Err((_, errs)) = &res {
                assert!(!errs.iter().any(|e| e.message.starts_with("internal certificate error")), "{path:?} {order:?}: {res:?}");
            }
            match &base {
                None => base = Some(res),
                Some(b) => assert_eq!(&res, b, "{path:?} {order:?}"),
            }
        }
    }
    eprintln!("corpus: {checked_programs} programs, {checked_bodies} bodies, 7 orders, 0 cert errors, 0 diffs");
    assert!(checked_programs > 400, "too few corpus programs: {checked_programs}");
}
