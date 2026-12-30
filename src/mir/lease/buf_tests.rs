//! Statement-level regressions of the buffer-storage facts (#434): the transitions of `storage.rs` as the lease pass applies
//! them, one state at a time. The lattice and the transition laws themselves are tested in `storage.rs`.

use super::storage::{provably_disjoint, Store};
use super::*;

fn s() -> S {
    S::default()
}

fn program_bodies(src: &str) -> (crate::ty::TyCtx, Vec<Body>) {
    let mut checked = crate::frontend::check_allowing_unsafe(src);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
    (checked.tcx, bodies)
}

const WRAPPED: &str = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\n\
unsafe fun wrap(h: H): Buf<i32> {\n    return h.fresh(2)\n}\nfun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val b = wrap(h)\n        return 0\n    }\n}\n";

const HOLDER: &str = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\nclass S {\n    buf: Buf<i32>\n    n: i32\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val s = S(h.fresh(2), 0)\n        return s.n\n    }\n}\n";

fn with_returned_buf(f: impl FnOnce(&Ctx<'_>)) {
    let (tcx, bodies) = program_bodies(WRAPPED);
    let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    f(&cx);
}

fn buf_locals(body: &Body, tcx: &crate::ty::TyCtx) -> Vec<Local> {
    body.locals.iter().enumerate().filter(|(_, l)| tcx.buf_elem(l.ty).is_some()).map(|(i, _)| Local(i as u32)).collect()
}

/// `body` with `n` more buffer temporaries; returns them.
fn with_bufs(body: &Body, tcx: &crate::ty::TyCtx, n: u32) -> (Body, Vec<Local>) {
    let ty = body.locals[buf_locals(body, tcx)[0].0 as usize].ty;
    let mut b = body.clone();
    let first = b.locals.len() as u32;
    for _ in 0..n {
        b.locals.push(LocalDecl { ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
    }
    (b, (first..first + n).map(Local).collect())
}

fn stmt_of(kind: StmtKind) -> Statement {
    Statement { span: Default::default(), node: None, kind, debug: None, region: RegionId(0) }
}

fn mv(dst: Local, src: Local) -> Statement {
    stmt_of(StmtKind::Move { dst: Place::local(dst), src: Place::local(src) })
}

fn grow(dst: Local, src: Local) -> Statement {
    stmt_of(StmtKind::Intrinsic { dst: Some(Place::local(dst)), op: IntrinsicOp::BufGrow, args: vec![Operand::Copy(Place::local(src)), Operand::Const(Const::Int(4))], arena: Some(ArenaTarget::ObjectArena(Local(1))) })
}

fn alloc_stmt(dst: Local) -> Statement {
    stmt_of(StmtKind::Intrinsic { dst: Some(Place::local(dst)), op: IntrinsicOp::BufAlloc, args: vec![Operand::Copy(Place::local(Local(1))), Operand::Const(Const::Int(1))], arena: None })
}

fn alt(root: Root) -> Pv {
    Pv::from([Alt { pairs: Some(BTreeMap::from([(Local(9), root)])), obs: BTreeSet::new(), poison: false }])
}

/// A single-step field key of alias class `class` under `base` (lattice-level tests; real places use `cx.field_key`).
fn fkey(base: u32, class: u32) -> BufKey {
    BufKey::Field { base: Local(base), class, path: class, nested: false }
}

fn known(n: u32) -> Store {
    Store::Known(BufKey::Site(n))
}

fn fact(alts: &[Store]) -> Fact {
    Fact { alts: alts.iter().copied().collect(), consumed: false }
}

fn set(st: &mut S, l: Local, alts: &[Store]) {
    st.bufs.set(l, fact(alts));
}

/// A state in which `Local(1)` is an object of the current instance of arena `Dyn(9)`, which owns every buffer in `bufs`.
fn grow_state(bufs: &[Local]) -> S {
    let mut st = s();
    st.f.insert(Local(1), Own::Dyn(Local(9)));
    st.pv.insert(Local(1), alt(Root::By(BTreeSet::new())));
    for b in bufs {
        st.f.insert(*b, Own::Dyn(Local(9)));
    }
    st
}

fn buf_store_findings(cx: &Ctx<'_>, st: &S, holder: Local, owner: Own) -> Vec<String> {
    let mut found = Vec::new();
    let dst = Place { local: holder, proj: vec![Proj::Field(0)] };
    cx.field_store(st, RegionId(0), &dst, Some(owner), &mut |_, m| found.push(m), 0);
    found
}

fn run(cx: &Ctx<'_>, st: &mut S, stmt: &Statement, site: u32) -> Vec<String> {
    let mut found = Vec::new();
    cx.stmt(st, stmt, site, 0, &mut |_, m| found.push(m));
    found
}

fn dead(st: &S, l: Local) -> bool {
    st.bufs.name_dead(l)
}


// --- returned buffers and summaries ---

#[test]
fn a_returned_buffer_is_owned_only_when_exactly_one_new_unpublished_unconsumed_allocation_owned_by_a_parameter() {
    with_returned_buf(|cx| {
        let (r, k, key) = (cx.body.ret, Local(1), BufKey::Site(3));
        let mut st = s();
        st.bufs.set(r, Fact::of(Store::Known(key)));
        st.f.insert(r, Own::Param(k));
        // A key nobody recorded as an allocation is not evidence of one.
        assert_eq!(cx.returned_buf(&st), None);
        st.bufs.mark_born(key);
        assert_eq!(cx.returned_buf(&st), Some(BufResult::FreshIn(0)), "{k:?} is argument 0 (the receiver)");
        let variant = |edit: &dyn Fn(&mut S)| {
            let mut v = st.clone();
            edit(&mut v);
            cx.returned_buf(&v)
        };
        assert_eq!(variant(&|v| v.bufs.mark_published(key)), None, "published");
        assert_eq!(variant(&|v| v.bufs.mark_dead(key)), None, "consumed storage");
        assert_eq!(variant(&|v| v.bufs.set(r, Fact { consumed: true, ..fact(&[Store::Known(key)]) })), None, "consumed name");
        // Every extra alternative, whatever it is, may be something else than the new allocation.
        for extra in [Store::Unrecorded, Store::Earlier(3), Store::Empty(1), known(4), Store::Known(fkey(1, 0))] {
            assert_eq!(variant(&|v| v.bufs.set(r, fact(&[Store::Known(key), extra]))), None, "{extra:?}");
        }
        // A field's storage is never a new allocation.
        assert_eq!(variant(&|v| v.bufs.set(r, Fact::of(Store::Known(fkey(1, 0))))), None);
        // The owner must be a parameter's arena, proven, and consistent with the pointer facts.
        assert_eq!(variant(&|v| { v.f.insert(r, Own::Dyn(Local(2))); }), None);
        assert_eq!(variant(&|v| { v.f.remove(&r); }), None);
        assert_eq!(variant(&|v| { v.pv.insert(r, Pv::from([Alt { pairs: None, obs: BTreeSet::new(), poison: false }])); }), None);
    });
}

const MULTI_WRAP: &str = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\n\
unsafe fun wrap(h: H): Buf<i32> {\n    return h.fresh(2)\n}\n\
unsafe fun wrap1(k: i32, h: H): Buf<i32> {\n    return h.fresh(k)\n}\n\
unsafe fun chain(h: H, extra: i32): Buf<i32> {\n    return wrap1(extra, h)\n}\n\
unsafe fun maybe(h: H, n: i32): Buf<i32> {\n    if (n > 0) { return h.fresh(2) }\n    return bufEmpty::<i32>()\n}\n\
unsafe fun pick(a: H, b: H, flag: bool): Buf<i32> {\n    if (flag) { return a.fresh(1) }\n    return b.fresh(2)\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val k = H(0)\n        val a = wrap(h)\n        val b = chain(h, 3)\n        val c = maybe(h, 1)\n        val d = pick(h, k, true)\n        return 0\n    }\n}\n";

fn named(s: &Summaries) -> BTreeMap<&str, BufResult> {
    s.buf.iter().map(|(k, v)| (k.as_str(), *v)).collect()
}

#[test]
fn summaries_bottom_out_through_multiple_wrappers_and_permuted_arguments() {
    // Bodies: H.fresh (arg0 = receiver), wrap(h) -> h.fresh(2) (arg0), wrap1(k, h) -> h.fresh(k) (arg1),
    // chain(h, extra) -> wrap1(extra, h) (arg0, forwarded through inner index 1), maybe/pick as in the gate fixtures.
    let (tcx, bodies) = program_bodies(MULTI_WRAP);
    let names: Vec<&str> = bodies.iter().map(|b| b.name.as_str()).collect();
    for want in ["H.fresh", "wrap", "wrap1", "chain", "maybe", "pick", "main"] {
        assert!(names.contains(&want), "fixture body {want} unreachable after monomorphization: {names:?}");
    }
    let sums = Summaries::of(&bodies, &tcx);
    use BufResult::FreshIn;
    let named = named(&sums);
    assert_eq!(named.get("H.fresh"), Some(&FreshIn(0)));
    assert_eq!(named.get("wrap"), Some(&FreshIn(0)));
    assert_eq!(named.get("wrap1"), Some(&FreshIn(1)), "h is argument index 1 in wrap1(k, h)");
    assert_eq!(named.get("chain"), Some(&FreshIn(0)), "forwarded through inner index 1 to chain's arg 0 (h)");
    assert!(!named.contains_key("maybe"), "mixed proven/unknown returns get no summary");
    assert!(!named.contains_key("pick"), "two proven returns with different parameter owners get no summary");
    let mut reversed = bodies.clone();
    reversed.reverse();
    let rev = Summaries::of(&reversed, &tcx);
    assert_eq!(rev.buf, sums.buf, "body order must not change summaries");
}

#[test]
fn a_three_level_wrapper_chain_summarises_callees_first() {
    let (tcx, bodies) = program_bodies(MULTI_WRAP);
    // chain -> wrap1 -> H.fresh: processing callers before callees would leave `chain` without a summary.
    assert_eq!(named(&Summaries::of(&bodies, &tcx)).get("chain"), Some(&BufResult::FreshIn(0)));
}

#[test]
fn the_mixed_return_fixture_reaches_the_all_return_ownership_check_not_buf_leaves() {
    let (tcx, bodies) = program_bodies(MULTI_WRAP);
    for name in ["maybe", "pick"] {
        let body = bodies.iter().find(|b| b.name == name).unwrap();
        let sums = Summaries::default();
        assert!(!make_ctx(body, &tcx, None, &sums).buf_leaves(body), "{name} must not be rejected by buf_leaves");
        assert!(super::run(body, &tcx, None, &sums).0.is_empty(), "{name} must not be rejected by the verifier");
        assert!(buf_summary(body, &tcx, &sums).is_none(), "{name}");
    }
}

const EFFECT_SUMMARY_PROGRAM: &str = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\nclass S {\n    buf: Buf<i32>\n    n: i32\n}\nclass Box { n: i32 }\n\
unsafe fun wrap(h: H): Buf<i32> {\n    return h.fresh(2)\n}\n\
fun touch(p: H) {\n    val b = Box(0)\n    b.n = 1\n}\n\
fun relay(p: H) {\n    touch(p)\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val s = S(wrap(h), 0)\n        relay(h)\n        return 0\n    }\n}\n";

#[test]
fn the_effect_summary_marks_only_field_preserving_callees() {
    let (tcx, bodies) = program_bodies(EFFECT_SUMMARY_PROGRAM);
    let names: Vec<&str> = bodies.iter().map(|b| b.name.as_str()).collect();
    for want in ["H.fresh", "wrap", "touch", "relay", "main"] {
        assert!(names.contains(&want), "fixture body {want} not reachable from main: {names:?}");
    }
    let sums = Summaries::of(&bodies, &tcx);
    assert!(sums.preserves_field_owners("H.fresh"), "fresh allocation in the receiver arena only");
    assert!(sums.preserves_field_owners("wrap"), "forwards a preserving callee");
    assert!(!sums.preserves_field_owners("touch"), "writes a class field of a fresh Box");
    assert!(!sums.preserves_field_owners("relay"), "calls an effectful callee");
    assert!(!sums.preserves_field_owners("main"), "calls an effectful callee (relay)");
    assert!(!sums.preserves_field_owners("unknown"), "a callee without a body is not preserving");
}

#[test]
fn body_classifier_rejects_projected_moves_and_projected_call_destinations() {
    let (_, bodies) = program_bodies("class H { n: i32 }\nfun touch(p: H) { }\nfun main(): i32 {\n    val h = H(0)\n    touch(h)\n    return 0\n}\n");
    let touch = bodies.iter().find(|b| b.name == "touch").unwrap();
    let p = touch.locals.iter().position(|l| l.kind == LocalKind::Arg).map(|i| Local(i as u32)).unwrap();
    let field = Place { local: p, proj: vec![Proj::Field(0)] };
    let sums = Summaries { field_preserving: BTreeSet::from(["empty".to_string()]), ..Summaries::default() };
    assert!(body_preserves_field_owners(touch, &sums), "the empty body is preserving");
    // `touch` with `stmt` prepended and its `Return` turned into a call of `empty` (then return).
    let edit = |stmt: Option<StmtKind>, args: Vec<Operand>, dest: Place| {
        let mut b = touch.clone();
        let ret = b.blocks.iter().position(|k| matches!(k.term.as_ref().map(|t| &t.kind), Some(TermKind::Return))).unwrap();
        let next = BlockId(b.blocks.len() as u32);
        let mut tail = b.blocks[ret].clone();
        tail.stmts.clear();
        b.blocks.push(tail);
        let call = TermKind::Call { callee: "empty".into(), args, hidden: vec![], dest, target: Some(next), ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Unknown };
        b.blocks[ret].term.as_mut().unwrap().kind = call;
        if let Some(k) = stmt {
            b.blocks[0].stmts.insert(0, stmt_of(k));
        }
        body_preserves_field_owners(&b, &sums)
    };
    let ret = Place::local(touch.ret);
    assert!(edit(None, vec![Operand::Copy(Place::local(p)), Operand::Copy(field.clone())], ret.clone()), "control: bare dest, reading args");
    let print = StmtKind::Intrinsic { dst: None, op: IntrinsicOp::PrintlnInt, args: vec![Operand::Move(field.clone())], arena: None };
    assert!(!edit(Some(print), vec![], ret.clone()), "an intrinsic moving out of a field");
    let clone = StmtKind::Ref(RefOp::Clone { dst: ret.clone(), src: Operand::Move(field.clone()) });
    assert!(!edit(Some(clone), vec![], ret.clone()), "a RefOp moving out of a field");
    assert!(!edit(None, vec![Operand::Move(field.clone())], ret.clone()), "a call argument moved out of a field");
    assert!(!edit(None, vec![], field.clone()), "a call result written into a field, even from a preserving callee");
    // The caller's transfer has no belt: the shared predicate alone must reject a field moved into a preserving callee.
    let call = |args: Vec<Operand>, dest: Place| TermKind::Call { callee: "empty".into(), args, hidden: vec![], dest, target: None, ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Unknown };
    assert!(term_preserves_fields(&call(vec![Operand::Copy(field.clone())], ret.clone()), &sums), "control: the caller keeps field owners");
    assert!(!term_preserves_fields(&call(vec![Operand::Move(field.clone())], ret), &sums), "the caller keeps no field owner across a call that moves out of a field");
    assert!(!term_preserves_fields(&call(vec![], field), &sums), "the caller keeps no field owner across a call whose result is written into a field");
}

#[test]
fn a_name_that_two_bodies_share_gets_no_summary() {
    let (tcx, mut bodies) = program_bodies(WRAPPED);
    let fresh = bodies.iter().find(|b| b.name == "H.fresh").unwrap().clone();
    bodies.push(fresh);
    assert!(Summaries::of(&bodies, &tcx).buf.is_empty());
}

#[test]
fn a_holder_known_only_by_its_result_sink_is_not_the_owner_of_what_is_stored_in_it() {
    with_returned_buf(|cx| {
        let (holder, owner) = (Local(1), Own::Sink);
        let mut st = s();
        st.f.insert(holder, owner);
        // Provenance consistent with the fact: the holder's arena is the owner.
        assert!(buf_store_findings(cx, &st, holder, owner).is_empty());
        // A forwarded handle (its provenance is unproven) has the sink as `f` but lives elsewhere: no proof, same as
        // the source side of the comparison.
        st.pv.insert(holder, Pv::from([Alt { pairs: None, obs: BTreeSet::new(), poison: false }]));
        assert_eq!(buf_store_findings(cx, &st, holder, owner).len(), 1);
    });
}

#[test]
fn the_owner_of_a_holder_in_an_earlier_arena_instance_is_no_proof_for_a_store_into_it() {
    with_returned_buf(|cx| {
        let (holder, owner) = (Local(1), Own::Dyn(Local(9)));
        let mut st = s();
        st.f.insert(holder, owner);
        st.pv.insert(holder, alt(Root::By(BTreeSet::new())));
        assert!(buf_store_findings(cx, &st, holder, owner).is_empty());
        st.pv.insert(holder, alt(Root::Old(None)));
        assert_eq!(Ctx::owner_fact(&st, holder), Some(owner), "`owner_fact` alone cannot tell");
        assert_eq!(buf_store_findings(cx, &st, holder, owner).len(), 1);
    });
}

#[test]
fn a_call_result_takes_the_owner_of_the_current_instance_of_the_argument_arena_only() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (arg, dest) = (Local(1), buf_locals(body, &tcx)[0]);
    let sums = Summaries { buf: BTreeMap::from([("H.fresh".to_string(), BufResult::FreshIn(0))]), ..Summaries::default() };
    let cx = make_ctx(body, &tcx, None, &sums);
    let call = TermKind::Call { callee: "H.fresh".into(), args: vec![Operand::Copy(Place::local(arg))], hidden: vec![], dest: Place::local(dest), target: None, ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
    let mut st = s();
    st.f.insert(arg, Own::Dyn(Local(9)));
    let current = Alt { pairs: Some(BTreeMap::from([(Local(9), Root::By(BTreeSet::new()))])), obs: BTreeSet::new(), poison: false };
    st.pv.insert(arg, Pv::from([current]));
    assert_eq!(cx.call_buf_owner(&st, RegionId(0), &call), Some(Own::Dyn(Local(9))));
    // The handle was read before its arena was re-created: `owner_fact` still names `Dyn(9)`, the current instance is not it.
    let old = Alt { pairs: Some(BTreeMap::from([(Local(9), Root::Old(None))])), obs: BTreeSet::new(), poison: false };
    st.pv.insert(arg, Pv::from([old]));
    assert_eq!(Ctx::owner_fact(&st, arg), Some(Own::Dyn(Local(9))));
    assert_eq!(cx.call_buf_owner(&st, RegionId(0), &call), None);
}


// --- copies, allocations, repeated sites ---

#[test]
fn a_copy_of_a_buffer_that_lost_its_identity_at_a_join_keeps_every_alternative_and_invents_no_allocation() {
    let (tcx, bodies) = program_bodies(WRAPPED);
    let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 2);
    let (src, dst) = (ex[0], ex[1]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    // Published into a field on one path, still the allocation on the other.
    let (alloc, field) = (BufKey::Site(1), fkey(1, 0));
    let mut st = s();
    st.bufs.mark_born(alloc);
    st.bufs.mark_published(alloc);
    st.bufs.set(src, fact(&[Store::Known(alloc), Store::Known(field)]));
    st.f.insert(src, Own::Param(Local(1)));
    run(&cx, &mut st, &mv(dst, src), 7);
    assert_eq!(st.bufs.fact(dst).alts, st.bufs.fact(src).alts);
    assert!(!st.bufs.fact(dst).alts.contains(&known(7)), "no key is invented for a copy");
    assert!(!st.bufs.publishable(dst) && st.bufs.single_fresh(dst).is_none());
}

#[test]
fn a_copy_of_a_buffer_with_no_recorded_storage_names_no_recorded_storage() {
    let (tcx, bodies) = program_bodies(WRAPPED);
    let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 2);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let mut st = s();
    run(&cx, &mut st, &mv(ex[1], ex[0]), 7);
    assert_eq!(st.bufs.fact(ex[1]), Fact::unrecorded());
    assert!(!st.bufs.publishable(ex[1]));
}

#[test]
fn a_new_allocation_under_a_reused_key_leaves_the_other_names_their_own_earlier_storage() {
    let (tcx, bodies) = program_bodies(WRAPPED);
    let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 2);
    let (old, new) = (ex[0], ex[1]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let mut st = s();
    st.f.insert(Local(1), Own::Param(Local(1)));
    st.bufs.mark_born(BufKey::Site(0));
    st.bufs.mark_published(BufKey::Site(0));
    set(&mut st, old, &[known(0)]);
    run(&cx, &mut st, &alloc_stmt(new), 0);
    assert_eq!(st.bufs.fact(old), fact(&[Store::Earlier(0)]), "the earlier name keeps its valid storage, as an older instance");
    assert_eq!(st.bufs.fact(new), fact(&[known(0)]));
    assert!(!st.bufs.is_published(&BufKey::Site(0)), "the new storage starts unpublished");
    assert!(!dead(&st, old) && !dead(&st, new));
}

#[test]
fn an_owned_call_result_gives_the_names_of_the_previous_execution_of_the_site_an_earlier_instance() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 3);
    let (dest, arg) = (buf_locals(body, &tcx)[0], Local(1));
    let (keep, kept_m, consumed) = (ex[0], ex[1], ex[2]);
    let sums = Summaries { buf: BTreeMap::from([("H.fresh".to_string(), BufResult::FreshIn(0))]), ..Summaries::default() };
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let bi = body.blocks.iter().position(|b| matches!(&b.term.as_ref().map(|t| &t.kind), Some(TermKind::Call { callee, .. }) if callee == "H.fresh")).unwrap();
    let site = TERM_SITE + bi as u32;
    let key = BufKey::Site(site);
    let mut st = grow_state(&[]);
    st.f.insert(arg, Own::Dyn(Local(9)));
    st.bufs.mark_born(key);
    st.bufs.mark_published(key);
    set(&mut st, keep, &[Store::Known(key)]);
    set(&mut st, kept_m, &[Store::Known(key), Store::Unrecorded]);
    st.bufs.set(consumed, Fact { consumed: true, ..fact(&[Store::Known(key)]) });
    cx.block(bi, &mut st, &mut |_, _| {});
    assert_eq!(st.bufs.fact(dest), fact(&[Store::Known(key)]));
    assert_eq!(st.bufs.fact(keep), fact(&[Store::Earlier(site)]), "still valid and separate, and no longer the new storage");
    assert_eq!(st.bufs.fact(kept_m), fact(&[Store::Earlier(site), Store::Unrecorded]), "the unrecorded alternative is kept");
    assert!(st.bufs.fact(consumed).consumed, "a name that held consumed storage stays consumed");
    assert!(!dead(&st, dest) && !st.bufs.is_published(&key), "the new result starts live and unpublished");
}

// --- publication ---

/// Two `S` objects of `HOLDER`'s `main` (`s` and the constructor temporary): real holders for class-qualified field keys.
fn two_holders(tcx: &crate::ty::TyCtx, body: &Body) -> (Local, Local) {
    let s: Vec<Local> = body.locals.iter().enumerate().filter(|(_, l)| crate::mono::class_instance_name(tcx, tcx.deref_ty(l.ty)).as_deref() == Some("S")).map(|(i, _)| Local(i as u32)).collect();
    (s[s.len() - 1], s[0])
}

fn holder_and_buf(tcx: &crate::ty::TyCtx, body: &Body) -> (Local, Local) {
    let holder = body.locals.iter().position(|l| crate::mono::class_instance_name(tcx, tcx.deref_ty(l.ty)).as_deref() == Some("S")).map(|i| Local(i as u32)).unwrap();
    (holder, buf_locals(body, tcx)[0])
}

/// Stores the buffer local `buf` into field 0 of its holder in a state where `buf` names `alts`.
fn store_with(alts: &[Store], setup: impl Fn(&mut S, Local)) -> (S, Local, Vec<String>) {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (holder, buf) = holder_and_buf(&tcx, body);
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let store = stmt_of(StmtKind::Assign(Place { local: holder, proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Move(Place::local(buf)))));
    let mut st = s();
    let owner = cx.eff(RegionId(0));
    st.f.extend([(holder, owner), (buf, owner)]);
    st.bufs.set(buf, fact(alts));
    for a in alts {
        if let Store::Known(k @ BufKey::Site(_)) = a {
            st.bufs.mark_born(*k);
        }
    }
    setup(&mut st, buf);
    let found = run(&cx, &mut st, &store, 0);
    (st, buf, found)
}

const NOT_NEW: &str = "not proven to be a new allocation";

#[test]
fn only_a_recorded_unpublished_allocation_is_published_into_a_field() {
    let (st, buf, found) = store_with(&[known(5)], |_, _| {});
    assert_eq!(found, Vec::<String>::new());
    assert!(st.bufs.is_published(&BufKey::Site(5)));
    assert!(matches!(st.bufs.fact(buf).alts.iter().collect::<Vec<_>>().as_slice(), [Store::Known(BufKey::Field { nested: false, .. })]), "renamed to the field's storage: {:?}", st.bufs);
    let (_, _, found) = store_with(&[known(5)], |st, _| st.bufs.unborn(&BufKey::Site(5)));
    assert!(found.iter().any(|m| m.contains(NOT_NEW)), "an unrecorded key is not an allocation: {found:?}");
}

#[test]
fn a_join_of_fresh_allocations_is_published_only_when_every_alternative_is_a_fresh_allocation() {
    let (st, buf, found) = store_with(&[known(1), known(2)], |_, _| {});
    assert_eq!(found, Vec::<String>::new());
    assert!(st.bufs.is_published(&BufKey::Site(1)) && st.bufs.is_published(&BufKey::Site(2)), "every alternative is now the field's storage");
    assert_eq!(st.bufs.fact(buf).alts.len(), 1);
    type Edit = Box<dyn Fn(&mut S, Local)>;
    let bad: Vec<(&str, Vec<Store>, Edit)> = vec![
        ("published", vec![known(1), known(2)], Box::new(|st, _| st.bufs.mark_published(BufKey::Site(2)))),
        ("consumed storage", vec![known(1), known(2)], Box::new(|st, _| st.bufs.mark_dead(BufKey::Site(2)))),
        ("consumed name", vec![known(1), known(2)], Box::new(|st, b| st.bufs.set(b, Fact { consumed: true, ..fact(&[known(1), known(2)]) }))),
        ("not born", vec![known(1), known(2)], Box::new(|st, _| st.bufs.unborn(&BufKey::Site(2)))),
        ("a field", vec![known(1), Store::Known(fkey(1, 0))], Box::new(|_, _| {})),
        ("an unrecorded alternative", vec![known(1), known(2), Store::Unrecorded], Box::new(|_, _| {})),
        ("an older instance", vec![known(1), Store::Earlier(1)], Box::new(|_, _| {})),
        ("an empty buffer", vec![known(1), Store::Empty(3)], Box::new(|_, _| {})),
    ];
    for (name, alts, edit) in bad {
        let (st, _, found) = store_with(&alts, |st, b| edit(st, b));
        assert!(found.iter().any(|m| m.contains(NOT_NEW)), "{name}: {found:?}");
        assert!(!st.bufs.is_published(&BufKey::Site(1)), "{name}: nothing is published when the store is rejected");
    }
}

#[test]
fn a_single_recorded_identity_is_not_published_when_an_unrecorded_alternative_is_possible() {
    let (_, _, found) = store_with(&[known(5), Store::Unrecorded], |_, _| {});
    assert!(found.iter().any(|m| m.contains(NOT_NEW)), "{found:?}");
}

// --- relocation ---

#[test]
fn a_relocation_consumes_every_storage_the_source_may_name_and_every_alias_of_them() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 5);
    let src = buf_locals(body, &tcx)[0];
    let (a1, a2, other, joined, unrelated) = (ex[0], ex[1], ex[2], ex[3], ex[4]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let mut st = grow_state(&[src, a1, a2, other, joined, unrelated]);
    set(&mut st, src, &[known(1), known(2)]);
    set(&mut st, a1, &[known(1)]);
    set(&mut st, a2, &[known(2)]);
    set(&mut st, other, &[known(3)]);
    set(&mut st, joined, &[known(1), known(4)]);
    set(&mut st, unrelated, &[Store::Earlier(1)]);
    run(&cx, &mut st, &grow(Local(0), src), 9);
    for l in [src, a1, a2, joined] {
        assert!(dead(&st, l), "{l:?} may name consumed storage");
    }
    assert!(!dead(&st, other) && !dead(&st, unrelated), "other storage stays live: an older instance is not the newest one");
    assert!(st.bufs.is_dead_key(&BufKey::Site(1)) && st.bufs.is_dead_key(&BufKey::Site(2)) && !st.bufs.is_dead_key(&BufKey::Site(3)));
    assert!(!dead(&st, Local(0)), "the result of the statement is a new storage");
}

#[test]
fn a_relocation_that_overwrites_its_source_consumes_the_old_storage_and_not_the_new_result() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 2);
    let (src, alias) = (buf_locals(body, &tcx)[0], ex[0]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    // The grow itself (site 3) allocated the storage `src` names: the result gets that very key again.
    let mut st = grow_state(&[src, alias]);
    st.bufs.mark_born(BufKey::Site(3));
    set(&mut st, src, &[known(3)]);
    set(&mut st, alias, &[known(3)]);
    run(&cx, &mut st, &grow(src, src), 3);
    assert_eq!(st.bufs.fact(src), fact(&[known(3)]), "the result names the new storage");
    assert!(!dead(&st, src) && !st.bufs.is_dead_key(&BufKey::Site(3)), "and it is live");
    assert!(dead(&st, alias), "the alias of the consumed storage is consumed with it");
    assert_eq!(st.bufs.fact(alias).alts, BTreeSet::from([Store::Earlier(3)]), "and is an older instance, not the new storage");
}

#[test]
fn a_relocation_of_an_unrecorded_buffer_consumes_the_unrecorded_buffers_of_arenas_not_proven_different() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 4);
    let src = buf_locals(body, &tcx)[0];
    let (same, other_dyn, no_owner, empty) = (ex[0], ex[1], ex[2], ex[3]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let mut st = grow_state(&[src]);
    st.f.insert(same, Own::Dyn(Local(9)));
    st.f.insert(other_dyn, Own::Dyn(Local(8)));
    set(&mut st, empty, &[Store::Empty(5)]);
    run(&cx, &mut st, &grow(Local(0), src), 3);
    assert!(dead(&st, same), "same arena, no recorded storage: may alias");
    assert!(dead(&st, no_owner), "no proven owner: may alias");
    assert!(!dead(&st, other_dyn), "two different `Dyn` arenas are provably different: {:?}", st.bufs);
    assert!(!dead(&st, empty), "an empty buffer has no storage");
}

#[test]
fn two_different_parameters_may_be_one_arena_so_their_unrecorded_buffers_may_alias() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 1);
    let src = buf_locals(body, &tcx)[0];
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    for (other_owner, consumed) in [(Own::Param(Local(2)), true), (Own::Param(Local(1)), true), (Own::Sink, true), (Own::Root, true), (Own::Dyn(Local(8)), false), (Own::Lex(RegionId(0)), false)] {
        let mut st = s();
        st.f.insert(Local(1), Own::Param(Local(1)));
        st.f.insert(src, Own::Param(Local(1)));
        st.f.insert(ex[0], other_owner);
        run(&cx, &mut st, &grow(Local(0), src), 3);
        assert_eq!(dead(&st, ex[0]), consumed, "{other_owner:?}");
    }
}

#[test]
fn a_source_that_may_also_name_an_unrecorded_storage_consumes_what_an_unrecorded_storage_may_be_even_when_it_is_overwritten() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 2);
    let src = buf_locals(body, &tcx)[0];
    let (anon, recorded) = (ex[0], ex[1]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let mut st = grow_state(&[src, anon, recorded]);
    set(&mut st, src, &[known(1), Store::Unrecorded]);
    set(&mut st, recorded, &[known(2)]);
    // `src = bufGrow(&src, ..)`: the result goes to the local that is read.
    run(&cx, &mut st, &grow(src, src), 3);
    assert!(dead(&st, anon), "{:?}", st.bufs);
    // The unrecorded alternative of `src` may be any storage of its arena, a recorded one included: nothing says otherwise.
    assert!(dead(&st, recorded), "a recorded storage of an arena not proven different may be the unrecorded one");
    assert!(!dead(&st, src), "the new result is live");
    // It cannot be one of an arena that is provably a different arena.
    let mut st = grow_state(&[src, anon, recorded]);
    st.f.insert(recorded, Own::Dyn(Local(8)));
    set(&mut st, src, &[known(1), Store::Unrecorded]);
    set(&mut st, recorded, &[known(2)]);
    run(&cx, &mut st, &grow(src, src), 3);
    assert!(!dead(&st, recorded), "{:?}", st.bufs);
}

#[test]
fn a_projected_source_is_tracked_by_its_field_key() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 2);
    let (alias, other) = (ex[0], ex[1]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let (x, y) = two_holders(&tcx, body);
    let key = cx.field_key(&Place { local: x, proj: vec![Proj::Field(0)] }).unwrap();
    let mut st = grow_state(&[alias, other, x]);
    set(&mut st, alias, &[Store::Known(cx.field_key(&Place { local: y, proj: vec![Proj::Field(0)] }).unwrap())]);
    set(&mut st, other, &[known(4)]);
    let g = stmt_of(StmtKind::Intrinsic { dst: Some(Place::local(Local(0))), op: IntrinsicOp::BufGrow, args: vec![Operand::Copy(Place { local: x, proj: vec![Proj::Field(0)] }), Operand::Const(Const::Int(4))], arena: Some(ArenaTarget::ObjectArena(Local(1))) });
    run(&cx, &mut st, &g, 3);
    assert!(st.bufs.is_dead_key(&key) && dead(&st, alias), "a field is the same storage under every base: {:?}", st.bufs);
    assert!(!dead(&st, other));
}

#[test]
fn a_relocation_with_older_instances_among_the_alternatives_leaves_the_other_sites_alive() {
    // Two loop-carried buffers, each an older instance of its own site beside its initial allocation (`a` and `b` of the loop
    // `a = next_a; b = next_b` after the sites ran again): growing `a` must not consume `b`.
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 3);
    let (a, b, a2) = (buf_locals(body, &tcx)[0], ex[0], ex[1]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let mut st = grow_state(&[a, b, a2]);
    set(&mut st, a, &[known(10), Store::Earlier(20)]);
    set(&mut st, b, &[known(11), Store::Earlier(21)]);
    set(&mut st, a2, &[Store::Earlier(20)]);
    run(&cx, &mut st, &grow(Local(0), a), 3);
    assert!(dead(&st, a) && dead(&st, a2), "the other name of the older instance of the same site is consumed");
    assert!(!dead(&st, b), "{:?}", st.bufs);
}

// --- arena instances and the other facts ---

#[test]
fn re_creating_an_arena_drops_the_owner_of_the_buffers_of_the_earlier_instance() {
    let (tcx, bodies) = program_bodies(WRAPPED);
    let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
    let mut bufs = body.locals.iter().enumerate().filter(|(_, l)| tcx.buf_elem(l.ty).is_some()).map(|(i, _)| Local(i as u32));
    let (buf, other) = (bufs.next().unwrap(), bufs.next().unwrap());
    let arena = Local(body.locals.len() as u32);
    let create = Statement { span: Default::default(), node: None, kind: StmtKind::ArenaCreateDynamic { dst: arena, parent: ArenaTarget::Current, scoped: false }, debug: None, region: RegionId(0) };
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let mut st = s();
    st.f.insert(buf, Own::Dyn(arena));
    st.f.insert(other, Own::Dyn(Local(1)));
    cx.stmt(&mut st, &create, 0, 0, &mut |_, _| {});
    assert!(!st.f.contains_key(&buf), "the buffer was allocated in the earlier instance");
    assert_eq!(st.f.get(&other), Some(&Own::Dyn(Local(1))), "buffers of other arenas keep theirs");
}

#[test]
fn a_cached_arena_of_value_does_not_survive_the_re_creation_of_its_arena() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let (handle, object, arena) = (Local(2), Local(3), Local(9));
    let mut st = s();
    // `handle` is an `arenaOf` value (no pointer facts), `object` a handle whose instance `pv` tracks.
    st.f.insert(handle, Own::Dyn(arena));
    st.f.insert(object, Own::Dyn(arena));
    st.pv.insert(object, alt(Root::By(BTreeSet::new())));
    cx.stmt(&mut st, &stmt_of(StmtKind::ArenaCreateDynamic { dst: arena, parent: ArenaTarget::Current, scoped: false }), 0, 0, &mut |_, _| {});
    assert!(!st.f.contains_key(&handle), "a cached arenaOf value names the earlier instance");
    assert_eq!(st.f.get(&object), Some(&Own::Dyn(arena)), "an object keeps it: `ident` reads the instance from `pv`");
}

#[test]
fn field_owner_evidence_does_not_outlive_the_arena_instance_or_region_it_names() {
    let (tcx, bodies) = program_bodies(WRAPPED);
    let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let (x, y, arena) = (Local(1), Local(2), Local(body.locals.len() as u32));
    let mut base = s();
    base.fv.insert(x, Own::Dyn(arena));
    base.fv.insert(y, Own::Dyn(Local(9)));
    base.fo.insert((3, 0), Own::Dyn(arena));
    base.fo.insert((4, 0), Own::Dyn(Local(9)));
    // The arena is created again: what was read out of a field and owned by the earlier instance proves nothing.
    let mut st = base.clone();
    cx.stmt(&mut st, &stmt_of(StmtKind::ArenaCreateDynamic { dst: arena, parent: ArenaTarget::Current, scoped: false }), 0, 0, &mut |_, _| {});
    assert!(!st.fv.contains_key(&x) && !st.fo.values().any(|o| *o == Own::Dyn(arena)), "{:?} {:?}", st.fv, st.fo);
    assert_eq!(st.fv.get(&y), Some(&Own::Dyn(Local(9))), "other arenas keep their facts");
    // A region exit and a reset drop every field-owner fact (`fo`) and the values owned by the dying region (`fv`).
    for kind in [StmtKind::RegionExit(RegionId(0)), StmtKind::RegionReset { region: RegionId(0), dst: Local(1) }] {
        let mut st = base.clone();
        st.fv.insert(Local(3), Own::Lex(RegionId(0)));
        cx.stmt(&mut st, &stmt_of(kind), 0, 0, &mut |_, _| {});
        assert!(st.fo.is_empty(), "{:?}", st.fo);
        assert!(!st.fv.contains_key(&Local(3)), "{:?}", st.fv);
    }
}

#[test]
fn redefining_a_local_drops_its_object_identity_and_field_owner() {
    let (tcx, bodies) = program_bodies(WRAPPED);
    let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let l = Local(1);
    let mut st = s();
    st.oid.insert(l, 3);
    st.fv.insert(l, Own::Dyn(Local(9)));
    cx.kill(&mut st, l);
    // An observation slot or object local that is taken again names another object.
    assert!(!st.oid.contains_key(&l) && !st.fv.contains_key(&l));
}

#[test]
fn a_call_result_object_has_no_site_identity_so_no_field_owner_carries_over_a_loop() {
    let src = "class P {\n    n: i32\n}\nfun mk(): P {\n    return P(1)\n}\nfun main(): i32 {\n    val p = mk()\n    return p.n\n}\n";
    let (tcx, bodies) = program_bodies(src);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let bi = body.blocks.iter().position(|b| matches!(&b.term.as_ref().map(|t| &t.kind), Some(TermKind::Call { callee, .. }) if callee == "mk")).unwrap();
    let TermKind::Call { dest, .. } = &body.blocks[bi].term.as_ref().unwrap().kind else { unreachable!() };
    let mut st = s();
    cx.block(bi, &mut st, &mut |_, _| {});
    assert_eq!(Ctx::site_of(&st, dest.local), None, "`oid`/`pts` never name a call result: {:?} {:?}", st.oid, st.pts);
    assert!(st.fo.is_empty() && st.fv.is_empty());
}


#[test]
fn a_buffer_from_before_the_arena_was_created_again_is_not_owned_by_the_new_instance_and_one_made_after_is() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (holder, buf) = holder_and_buf(&tcx, body);
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let create = stmt_of(StmtKind::ArenaCreateDynamic { dst: Local(9), parent: ArenaTarget::Current, scoped: false });
    let store = stmt_of(StmtKind::Assign(Place { local: holder, proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Move(Place::local(buf)))));
    let after = |buffer_after: bool| {
        let mut st = s();
        st.f.insert(buf, Own::Dyn(Local(9)));
        st.bufs.mark_born(BufKey::Site(5));
        st.bufs.set(buf, Fact::of(known(5)));
        run(&cx, &mut st, &create, 0);
        // The holder is an object of the *new* instance; the buffer is the one it was or is re-allocated.
        st.f.insert(holder, Own::Dyn(Local(9)));
        st.pv.insert(holder, alt(Root::By(BTreeSet::new())));
        if buffer_after {
            st.f.insert(buf, Own::Dyn(Local(9)));
        }
        run(&cx, &mut st, &store, 0)
    };
    assert!(after(false).iter().any(|m| m.contains("without a proof")), "the buffer lives in the old instance: it may not be stored into an object of the new one");
    assert_eq!(after(true), Vec::<String>::new(), "a buffer allocated in the new instance may");
}

// --- the owner relation ---

#[test]
fn different_abstract_owners_are_disjoint_only_when_a_proof_says_so() {
    let owners = [
        Own::Empty,
        Own::Lex(RegionId(0)),
        Own::Lex(RegionId(1)),
        Own::Dyn(Local(1)),
        Own::Dyn(Local(2)),
        Own::Root,
        Own::Sink,
        Own::CallerParent,
        Own::Param(Local(1)),
        Own::Param(Local(2)),
        Own::RefArg(0),
        Own::Fresh,
        Own::AnyScoped,
        Own::NotScoped,
    ];
    for a in owners {
        for b in owners {
            assert_eq!(provably_disjoint(a, b), provably_disjoint(b, a), "symmetric: {a:?} {b:?}");
            // No arena is provably different from itself, except the pseudo-owner of a buffer with no storage.
            if a == b && a != Own::Empty {
                assert!(!provably_disjoint(a, b), "{a:?}");
            }
        }
    }
    let p = |a, b| provably_disjoint(a, b);
    // Two parameters, and a parameter against the other arenas a caller may pass, may be one arena.
    assert!(!p(Own::Param(Local(1)), Own::Param(Local(2))));
    for other in [Own::Sink, Own::CallerParent, Own::Root, Own::RefArg(0), Own::Fresh, Own::AnyScoped, Own::NotScoped] {
        assert!(!p(Own::Param(Local(1)), other), "{other:?}");
    }
    assert!(!p(Own::Sink, Own::CallerParent) && !p(Own::Root, Own::Sink));
    // An arena created here is a different arena from every other one created here, and from every arena of the caller.
    assert!(p(Own::Dyn(Local(1)), Own::Dyn(Local(2))) && p(Own::Lex(RegionId(0)), Own::Lex(RegionId(1))) && p(Own::Dyn(Local(1)), Own::Lex(RegionId(0))));
    for entry in [Own::Root, Own::Sink, Own::CallerParent, Own::Param(Local(1)), Own::RefArg(0), Own::Fresh] {
        assert!(p(Own::Dyn(Local(1)), entry) && p(Own::Lex(RegionId(0)), entry), "{entry:?}");
    }
    // `AnyScoped` may be any scoped arena of this body.
    assert!(!p(Own::Dyn(Local(1)), Own::AnyScoped) && !p(Own::Lex(RegionId(0)), Own::AnyScoped));
    // `NotScoped` names no arena either: it may be a region's.
    assert!(!p(Own::Dyn(Local(1)), Own::NotScoped) && !p(Own::Lex(RegionId(0)), Own::NotScoped));
}

#[test]
fn a_buffer_is_stored_only_into_a_class_field_so_an_untracked_place_never_holds_one() {
    // The invariant `storage_model.rs` relies on: a buffer that is not empty is written only into a class field (a place with
    // a proven holder). Any other destination (an enum payload, an array element, a deeper projection) has no holder owner, so
    // `field_store` refuses it, and a consumed storage can only be reached again through a name or a field key.
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (holder, buf) = holder_and_buf(&tcx, body);
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let owner = cx.eff(RegionId(0));
    let places = [
        ("a field", vec![Proj::Field(0)], true),
        ("an enum payload", vec![Proj::Variant(0), Proj::Field(0)], false),
        ("a nullable payload", vec![Proj::Some], false),
        ("an array element", vec![Proj::Index(Box::new(Operand::Const(Const::Int(0))))], false),
        ("a field of a field", vec![Proj::Field(0), Proj::Field(0)], false),
    ];
    for (name, proj, accepted) in places {
        let mut st = s();
        st.f.insert(holder, owner);
        st.f.insert(buf, owner);
        st.bufs.mark_born(BufKey::Site(5));
        st.bufs.set(buf, Fact::of(known(5)));
        let store = stmt_of(StmtKind::Assign(Place { local: holder, proj }, Rvalue::Use(Operand::Move(Place::local(buf)))));
        let found = run(&cx, &mut st, &store, 0);
        assert_eq!(found.is_empty(), accepted, "{name}: {found:?}");
    }
}

#[test]
fn relocating_a_source_that_may_be_unrecorded_consumes_every_field_until_a_store_revives_it() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 2);
    let (src, loaded) = (buf_locals(body, &tcx)[0], ex[0]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let field = Place { local: two_holders(&tcx, body).0, proj: vec![Proj::Field(0)] };
    let read_field = stmt_of(StmtKind::Assign(Place::local(loaded), Rvalue::Use(Operand::Copy(field))));
    // A source with a recorded storage only: a later field load is live.
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[known(1)]);
    run(&cx, &mut st, &grow(Local(0), src), 3);
    run(&cx, &mut st, &read_field, 4);
    assert!(!dead(&st, loaded), "a recorded source consumes its own storage only: {:?}", st.bufs);
    // A source that may also be unrecorded may be any field's storage: the field read is consumed.
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[known(1), Store::Unrecorded]);
    run(&cx, &mut st, &grow(Local(0), src), 3);
    let found = run(&cx, &mut st, &read_field, 4);
    assert!(dead(&st, loaded), "{:?} {found:?}", st.bufs);
    // The next use of that name is then rejected.
    let use_it = stmt_of(StmtKind::Intrinsic { dst: Some(Place::local(Local(0))), op: IntrinsicOp::BufCap, args: vec![Operand::Copy(Place::local(loaded))], arena: None });
    assert!(run(&cx, &mut st, &use_it, 5).iter().any(|m| m.contains("relocated")));
}

#[test]
fn a_parameter_buffer_predates_the_allocations_of_the_body_so_growing_one_does_not_consume_it() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 3);
    let src = buf_locals(body, &tcx)[0];
    let (param, other_param, unrecorded) = (ex[0], ex[1], ex[2]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[known(1)]);
    set(&mut st, param, &[Store::Entry(0)]);
    set(&mut st, other_param, &[Store::Entry(1)]);
    run(&cx, &mut st, &grow(Local(0), src), 3);
    assert!(!dead(&st, param) && !dead(&st, other_param), "a parameter is not a storage allocated here: {:?}", st.bufs);
    // A name with no provenance may still be the allocation (a call result that returned its argument).
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[known(1)]);
    run(&cx, &mut st, &grow(Local(0), src), 3);
    assert!(dead(&st, unrecorded), "{:?}", st.bufs);
    // Growing a parameter's buffer (or an unrecorded one) may consume a field and another parameter's storage.
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[Store::Entry(0)]);
    set(&mut st, other_param, &[Store::Entry(1)]);
    set(&mut st, param, &[known(2)]);
    run(&cx, &mut st, &grow(Local(0), src), 3);
    assert!(dead(&st, other_param) && st.bufs.key_dead(&fkey(7, 0)), "{:?}", st.bufs);
    assert!(!dead(&st, param), "a new allocation is not a parameter's storage");
}

#[test]
fn a_relocation_whose_source_is_not_a_buffer_local_does_not_panic_and_consumes_the_source() {
    // MIR the verifier rejects elsewhere may name a non-buffer local as the source of a grow: the candidates are buffer locals,
    // so the source's own name must be consumed on its own.
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let int_local = Local(body.locals.iter().position(|l| !tcx.is_managed_ref(l.ty) && tcx.buf_elem(l.ty).is_none()).unwrap() as u32);
    let (b2, ex) = with_bufs(body, &tcx, 1);
    let cx2 = make_ctx(&b2, &tcx, None, &sums);
    let _ = cx;
    let mut st = grow_state(&[]);
    let found = run(&cx2, &mut st, &grow(ex[0], int_local), 3);
    assert!(!found.is_empty(), "the owner mismatch is reported: {found:?}");
    assert!(dead(&st, int_local), "the source name is consumed: {:?}", st.bufs);
}

#[test]
fn a_store_into_a_field_makes_exactly_that_field_live_again_after_an_unrecorded_relocation() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 3);
    let (src, loaded0, loaded1) = (buf_locals(body, &tcx)[0], ex[0], ex[1]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let (x, y) = two_holders(&tcx, body);
    let field = |i| Place { local: x, proj: vec![Proj::Field(i)] };
    let read = |dst: Local, i| stmt_of(StmtKind::Assign(Place::local(dst), Rvalue::Use(Operand::Copy(field(i)))));
    let key = |i| cx.field_key(&field(i)).unwrap();
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[known(1), Store::Unrecorded]);
    run(&cx, &mut st, &grow(Local(0), src), 3);
    assert!(st.bufs.key_dead(&key(0)) && st.bufs.key_dead(&key(1)));
    // A fresh buffer stored into field 0: field 0 is live again, field 1 is not.
    st.bufs.revive(&key(0));
    run(&cx, &mut st, &read(loaded0, 0), 4);
    run(&cx, &mut st, &read(loaded1, 1), 5);
    assert!(!dead(&st, loaded0), "a store into the field replaced the consumed storage: {:?}", st.bufs);
    assert!(dead(&st, loaded1), "another field is still possibly consumed: {:?}", st.bufs);
    // The same index of another object is another field: a store into `x.f` does not revive `y.f`.
    let other_object = Place { local: y, proj: vec![Proj::Field(0)] };
    let read_other = stmt_of(StmtKind::Assign(Place::local(ex[2]), Rvalue::Use(Operand::Copy(other_object))));
    run(&cx, &mut st, &read_other, 6);
    assert!(dead(&st, ex[2]), "{:?}", st.bufs);
    // A store before the relocation protects nothing.
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[known(1), Store::Unrecorded]);
    st.bufs.revive(&key(0));
    run(&cx, &mut st, &grow(Local(0), src), 3);
    run(&cx, &mut st, &read(loaded0, 0), 4);
    assert!(dead(&st, loaded0), "{:?}", st.bufs);
}

#[test]
fn a_returned_buffer_whose_slot_holds_a_relocated_alias_is_rejected() {
    with_returned_buf(|cx| {
        let r = cx.body.ret;
        let check = |st: &S| {
            let mut found = Vec::new();
            cx.check_returned_buf(st, &mut |_, m| found.push(m));
            found
        };
        let mut st = s();
        assert!(check(&st).is_empty());
        // The slot was assigned an alias of a buffer that a later grow consumed.
        st.bufs.set(r, Fact::of(known(4)));
        st.bufs.mark_dead(BufKey::Site(4));
        assert!(check(&st).iter().any(|m| m.contains("returned buffer may have been relocated")));
        let mut st = s();
        st.bufs.set(r, Fact { consumed: true, ..fact(&[Store::Unrecorded]) });
        assert_eq!(check(&st).len(), 1);
    });
}

#[test]
fn a_revived_field_is_dead_again_when_its_base_names_another_object() {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 2);
    let (src, loaded) = (buf_locals(body, &tcx)[0], ex[0]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let (x, y) = two_holders(&tcx, body);
    let field = |l: Local| Place { local: l, proj: vec![Proj::Field(0)] };
    let read_x = stmt_of(StmtKind::Assign(Place::local(loaded), Rvalue::Use(Operand::Copy(field(x)))));
    // Two objects: `x` and `y`. An unrecorded relocation may have consumed any field.
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[known(1), Store::Unrecorded]);
    run(&cx, &mut st, &grow(Local(0), src), 3);
    // A fresh buffer stored into `x.buf` revives it: `x.buf` reads live.
    st.bufs.revive(&cx.field_key(&field(x)).unwrap());
    run(&cx, &mut st, &read_x, 4);
    assert!(!dead(&st, loaded), "{:?}", st.bufs);
    // `x = y`: `x` now names the object whose field was not stored to, so the proof is gone.
    run(&cx, &mut st, &stmt_of(StmtKind::Assign(Place::local(x), Rvalue::Use(Operand::Copy(Place::local(y))))), 5);
    run(&cx, &mut st, &read_x, 6);
    assert!(dead(&st, loaded), "the revival belonged to the previous object: {:?}", st.bufs);
}

#[test]
fn the_return_terminator_reports_a_returned_buffer_that_a_later_grow_relocated() {
    let (tcx, bodies) = program_bodies(WRAPPED);
    let mut body = bodies.iter().find(|b| b.name == "H.fresh").unwrap().clone();
    let bi = body.blocks.iter().position(|b| matches!(b.term.as_ref().map(|t| &t.kind), Some(TermKind::Return))).unwrap();
    body.blocks[bi].stmts.clear();
    let sums = Summaries::default();
    let cx = make_ctx(&body, &tcx, None, &sums);
    let findings = |st: &mut S| {
        let mut found = Vec::new();
        cx.block(bi, st, &mut |_, m| found.push(m));
        found
    };
    let mut st = s();
    assert!(findings(&mut st).iter().all(|m| !m.contains("returned buffer")));
    // The result slot holds an alias made before a grow consumed its storage.
    st.bufs.set(body.ret, Fact::of(known(4)));
    st.bufs.mark_dead(BufKey::Site(4));
    assert!(findings(&mut st).iter().any(|m| m.starts_with("T1:") && m.contains("returned buffer may have been relocated")));
}

#[test]
fn a_buffer_reached_through_deref_alone_keeps_the_storage_facts_of_its_local() {
    // LLVM lowers `Proj::Deref` to the same address and type, so `*b` is the buffer `b` names, not an untracked place.
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 4);
    let (src, copy, moved, ret, other) = (buf_locals(body, &tcx)[0], ex[0], ex[1], ex[2], ex[3]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let deref = |l: Local| Place { local: l, proj: vec![Proj::Deref] };
    let int_local = Local(b2.locals.iter().position(|l| tcx.buf_elem(l.ty).is_none()).unwrap() as u32);
    // The classification: bare and deref-only buffer places name their local; a non-buffer or a field does not.
    assert_eq!(cx.buf_local(&Place::local(src)), Some(src));
    assert_eq!(cx.buf_local(&deref(src)), Some(src));
    assert_eq!(cx.buf_local(&Place { local: src, proj: vec![Proj::Deref, Proj::Deref] }), Some(src));
    assert_eq!(cx.buf_local(&Place { local: src, proj: vec![Proj::Field(0)] }), None);
    assert_eq!(cx.buf_local(&Place { local: Local(1), proj: vec![Proj::Deref, Proj::Field(0)] }), None);
    assert_eq!(cx.buf_local(&deref(int_local)), None, "a deref of a non-buffer is not a buffer place");
    // Negative: a live buffer read through Deref is live, and the copy takes its fact.
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[known(1)]);
    let load = |dst: Local| stmt_of(StmtKind::Assign(Place::local(dst), Rvalue::Use(Operand::Copy(deref(src)))));
    assert!(!cx.is_dead(&st, &deref(src)));
    run(&cx, &mut st, &load(copy), 3);
    assert!(!dead(&st, copy));
    assert!(st.bufs.fact(copy).alts.contains(&known(1)), "the copy follows the value: {:?}", st.bufs);
    // The relocation (a local allocation that is in no field) consumes the name; every deref-only use sees it.
    run(&cx, &mut st, &grow(ret, src), 4);
    assert!(dead(&st, src) && cx.is_dead(&st, &deref(src)), "{:?}", st.bufs);
    let mut found = Vec::new();
    cx.live_buf(&st, &deref(src), &mut |_, m| found.push(m), 5);
    assert!(found.iter().any(|m| m.starts_with("T1:")), "{found:?}");
    run(&cx, &mut st, &load(moved), 6);
    assert!(dead(&st, moved), "a copy through Deref of a consumed buffer is consumed: {:?}", st.bufs);
    // Relocating through Deref consumes the same storage as relocating the local.
    let mut st = grow_state(&[src]);
    set(&mut st, src, &[known(1)]);
    let mut by_deref = grow(ret, src);
    if let StmtKind::Intrinsic { args, .. } = &mut by_deref.kind {
        args[0] = Operand::Copy(deref(src));
    }
    // An earlier copy names the same storage: it is consumed only if the relocation recorded the storage `*src` names.
    run(&cx, &mut st, &mv(moved, src), 2);
    set(&mut st, other, &[known(2)]);
    st.f.insert(src, Own::Param(Local(5)));
    assert_eq!(cx.read(&st, RegionId(0), &deref(src)), Some(Own::Param(Local(5))), "the owner of `*src` is the owner of `src`");
    assert_eq!(cx.read(&st, RegionId(0), &deref(int_local)), None);
    run(&cx, &mut st, &by_deref, 3);
    assert!(dead(&st, src) && dead(&st, moved), "a grow through `*src` consumes the storage of `src`: {:?}", st.bufs);
    assert!(!dead(&st, other), "and exactly that storage, not an unrecorded one: {:?}", st.bufs);
}


// --- #440 case 2: object identity of a site that allocates once per loop iteration ---

/// `escaped` names a `Parent` of the site before the loop; `parent` the one of the loop's site in this iteration.
const LOOP: &str = "class Node { value: i32 }\nclass Child { next: ArenaRef<Node> }\nclass Parent { child: Child }\n\
fun main(): i32 {\n    var node = Node(42)\n    var escaped: ArenaRef<Parent> = Parent(Child())\n    var i = 0\n    while (i < 2) {\n        \
val parent: ArenaRef<Parent> = Parent(Child())\n        if val (a = parent, b = parent) {\n            a.child.next = node\n        }\n        \
escaped = parent\n        i = i + 1\n    }\n    if val (x = escaped) {\n        x.child.next = node\n    }\n    return node.value\n}\n";

/// The bare local statement `s` defines.
fn def_of(s: &Statement) -> Local {
    let mut out = None;
    s.kind.walk(&mut |u| {
        if let Use::Def(p) = u {
            if p.is_bare() && out.is_none() {
                out = Some(p.local);
            }
        }
    });
    out.unwrap_or_else(|| panic!("no bare definition in {:?}", s.kind))
}

/// The real loop of `LOOP`: the block and index of the `Parent` allocation inside it, and the locals of its statements:
/// the object, the `Ref` made from it, `parent`, the clone observed, the observed object, and the pre-loop `Parent` object.
struct Loop {
    bi: usize,
    si: usize,
    site: u32,
    obj: Local,
    created: Local,
    parent: Local,
    cloned: Local,
    observed: Local,
    old: Local,
}

fn the_loop(body: &Body) -> Loop {
    let parents: Vec<(usize, usize)> = body
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(bi, b)| b.stmts.iter().enumerate().filter(|(_, s)| matches!(&s.kind, StmtKind::Alloc { kind: AllocKind::Object { class }, .. } if class == "Parent")).map(move |(si, _)| (bi, si)))
        .collect();
    let [(b0, s0), (bi, si)] = parents[..] else { panic!("two Parent sites: {parents:?}") };
    let stmts = &body.blocks[bi].stmts;
    assert!(matches!(&stmts[si + 2].kind, StmtKind::Ref(RefOp::Create { .. })), "{:?}", stmts[si + 2].kind);
    assert!(matches!(&stmts[si + 5].kind, StmtKind::Ref(RefOp::Clone { .. })), "{:?}", stmts[si + 5].kind);
    let StmtKind::Observe { object: observed, .. } = &stmts[si + 6].kind else { panic!("{:?}", stmts[si + 6].kind) };
    Loop {
        bi,
        si,
        site: site_bases(body)[bi] + si as u32,
        obj: def_of(&stmts[si]),
        created: def_of(&stmts[si + 2]),
        parent: def_of(&stmts[si + 3]),
        cloned: def_of(&stmts[si + 5]),
        observed: *observed,
        old: def_of(&body.blocks[b0].stmts[s0]),
    }
}

/// Runs statements `range` of block `bi` with their real sites; returns the findings.
fn exec(cx: &Ctx<'_>, st: &mut S, bi: usize, range: std::ops::Range<usize>) -> Vec<String> {
    let mut found = Vec::new();
    for si in range {
        cx.stmt(st, &cx.body.blocks[bi].stmts[si], cx.site_base[bi] + si as u32, si, &mut |_, m| found.push(m));
    }
    found
}

/// The state after the entry block, the loop test, and the loop block up to (excluding) `end`.
fn first_iteration_to(cx: &Ctx<'_>, lp: &Loop, end: usize) -> S {
    let mut st = s();
    for b in 0..lp.bi {
        cx.block(b, &mut st, &mut |_, _| {});
    }
    exec(cx, &mut st, lp.bi, 0..end);
    st
}

/// The first iteration up to and including the observation of `parent`.
fn first_iteration(cx: &Ctx<'_>, lp: &Loop) -> S {
    first_iteration_to(cx, lp, lp.si + 8)
}

#[test]
fn an_allocation_names_the_newest_instance_and_a_second_allocation_clears_older_local_copies() {
    let (tcx, bodies) = program_bodies(LOOP);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let lp = the_loop(body);
    let other = lp.site + 1000;
    let mut st = s();
    // `parent` and its observed copy claim the earlier instance; the pre-loop object is of another site.
    st.oid.extend([(lp.parent, lp.site), (lp.observed, lp.site), (lp.old, other)]);
    st.fo.extend([((lp.site, 0), Own::Dyn(Local(9))), ((other, 0), Own::Dyn(Local(9)))]);
    exec(&cx, &mut st, lp.bi, lp.si..lp.si + 1);
    assert_eq!(st.oid.get(&lp.obj), Some(&lp.site), "the allocation names the new instance");
    assert_eq!((st.oid.get(&lp.parent), st.oid.get(&lp.observed)), (None, None), "no older copy keeps the site: {:?}", st.oid);
    assert_eq!(st.oid.get(&lp.old), Some(&other), "another site keeps its identity");
    assert_eq!(st.fo.keys().copied().collect::<Vec<_>>(), [(other, 0)], "the site's field facts described the earlier instance");
}

#[test]
fn a_reallocation_clears_identity_derived_through_create_clone_rehome_and_observe() {
    let (tcx, bodies) = program_bodies(LOOP);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let lp = the_loop(body);
    let mut st = first_iteration(&cx, &lp);
    // A `Rehome` of `parent` into a spare `Ref` temp, and a bare copy of the object into the pre-loop object temp.
    let rehomed = Local(lp.cloned.0 + 5);
    assert_eq!(body.locals[rehomed.0 as usize].ty, body.locals[lp.parent.0 as usize].ty, "a Ref<Parent> temp");
    run(&cx, &mut st, &stmt_of(StmtKind::Ref(RefOp::Rehome { dst: Place::local(rehomed), owner: ArenaTarget::Current, value: Operand::Copy(Place::local(lp.parent)), adaptive: false, keep: false })), 0);
    run(&cx, &mut st, &stmt_of(StmtKind::Assign(Place::local(lp.old), Rvalue::Use(Operand::Copy(Place::local(lp.obj))))), 0);
    let derived = [lp.obj, lp.created, lp.parent, lp.cloned, lp.observed, rehomed, lp.old];
    for l in derived {
        assert_eq!(st.oid.get(&l), Some(&lp.site), "_{} names this iteration's object: {:?}", l.0, st.oid);
    }
    // The next iteration's allocation: every one of them names an older instance now.
    exec(&cx, &mut st, lp.bi, lp.si..lp.si + 1);
    for l in derived.into_iter().filter(|l| *l != lp.obj) {
        assert_eq!(st.oid.get(&l), None, "_{} still claims the site: {:?}", l.0, st.oid);
    }
    // A `Create` from the old object and an `Observe` of the old `Ref` derive nothing.
    run(&cx, &mut st, &stmt_of(StmtKind::Ref(RefOp::Create { dst: Place::local(lp.created), source: ArenaTarget::Current, target: ArenaTarget::ObjectArena(lp.old), object: Operand::Copy(Place::local(lp.old)), adaptive: false })), 0);
    assert_eq!((Ctx::site_of(&st, lp.old), st.oid.get(&lp.created)), (None, None));
    exec(&cx, &mut st, lp.bi, lp.si + 5..lp.si + 7);
    assert_eq!(st.oid.get(&lp.observed), None, "{:?}", st.oid);
}

#[test]
fn invalidated_identity_is_not_reconstructed_from_pts_or_reference_ops() {
    let (tcx, bodies) = program_bodies(LOOP);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let lp = the_loop(body);
    let mut st = first_iteration(&cx, &lp);
    run(&cx, &mut st, &stmt_of(StmtKind::Assign(Place::local(lp.old), Rvalue::Use(Operand::Copy(Place::local(lp.obj))))), 0);
    exec(&cx, &mut st, lp.bi, lp.si..lp.si + 1);
    // The old alias still points at the site, and the site has run twice: `pts` alone must not identify it.
    assert_eq!(st.pts.get(&lp.old), Some(&BTreeSet::from([lp.site])), "{:?}", st.pts);
    assert!(st.repeated.contains(&lp.site));
    assert_eq!((st.oid.get(&lp.old), Ctx::site_of(&st, lp.old)), (None, None));
    // `Create` from it, then `Clone` and `Observe` of a handle whose identity was cleared, derive no identity.
    run(&cx, &mut st, &stmt_of(StmtKind::Ref(RefOp::Create { dst: Place::local(lp.created), source: ArenaTarget::Current, target: ArenaTarget::ObjectArena(lp.old), object: Operand::Copy(Place::local(lp.old)), adaptive: false })), 0);
    assert_eq!(st.oid.get(&lp.created), None);
    assert_eq!(st.oid.get(&lp.parent), None);
    exec(&cx, &mut st, lp.bi, lp.si + 5..lp.si + 7);
    assert_eq!((st.oid.get(&lp.cloned), st.oid.get(&lp.observed)), (None, None), "{:?}", st.oid);
}

#[test]
fn identity_is_agreed_at_joins_never_unioned() {
    let (l, s1, s2) = (Local(3), 7, 8);
    let with = |site: Option<u32>| {
        let mut st = s();
        st.oid.extend(site.map(|x| (l, x)));
        st
    };
    for (a, b, want) in [(Some(s1), None, None), (Some(s1), Some(s2), None), (Some(s1), Some(s1), Some(s1))] {
        for merged in [join(&with(a), &with(b)), join(&with(b), &with(a))] {
            assert_eq!(merged.oid.get(&l).copied(), want, "{a:?} with {b:?}");
        }
    }
    // Real MIR: before and after the loop's allocation (a path that allocated again and one that did not).
    let (tcx, bodies) = program_bodies(LOOP);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let lp = the_loop(body);
    let before = first_iteration(&cx, &lp);
    let mut again = before.clone();
    exec(&cx, &mut again, lp.bi, lp.si..lp.si + 1);
    for merged in [join(&before, &again), join(&again, &before)] {
        assert_eq!((merged.oid.get(&lp.parent), Ctx::site_of(&merged, lp.parent)), (None, None), "{:?}", merged.oid);
    }
}

#[test]
fn identity_does_not_leak_into_arena_facts_or_provenance() {
    let (tcx, bodies) = program_bodies(LOOP);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let lp = the_loop(body);
    // The same statements from the same state, once with every local claiming a site no `Alloc` here clears and once with
    // no identity at all: the arena, provenance and root facts come out identical, so none of them is computed from `oid`.
    let base = first_iteration(&cx, &lp);
    let mut claimed = base.clone();
    claimed.oid = (0..body.locals.len() as u32).map(|i| (Local(i), lp.site + 1000)).collect();
    let mut bare = base.clone();
    bare.oid.clear();
    for st in [&mut claimed, &mut bare] {
        exec(&cx, st, lp.bi, lp.si..lp.si + 8);
        exec(&cx, st, lp.bi, lp.si..lp.si + 1);
    }
    assert_ne!(claimed.oid, bare.oid, "the claimed identities survived the run");
    assert!(claimed.f == bare.f && claimed.pv == bare.pv && claimed.refs == bare.refs, "f/pv/refs read oid");
    assert!(claimed.ref_old == bare.ref_old && claimed.rooted == bare.rooted, "ref_old/rooted read oid");
}

#[test]
fn a_conditional_reallocation_drops_the_identity_at_the_join() {
    let (tcx, bodies) = program_bodies(LOOP);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let lp = the_loop(body);
    let kept = first_iteration_to(&cx, &lp, lp.si + 5);
    // The other path allocates the site again and writes the new object's `child` exactly as the first one was written:
    // the field fact agrees at the join, only the identity of `parent` (the older instance on this path) does not.
    let mut realloc = kept.clone();
    exec(&cx, &mut realloc, lp.bi, lp.si..lp.si + 2);
    assert_eq!(realloc.fo.get(&(lp.site, 0)), kept.fo.get(&(lp.site, 0)), "the field facts agree");
    let joined = join(&kept, &realloc);
    assert!(joined.fo.contains_key(&(lp.site, 0)) && !joined.oid.contains_key(&lp.parent), "{:?} {:?}", joined.fo, joined.oid);
    // The observed store through `parent` (the `if val` branch taken, minus its observation registration): proven on the
    // path that did not allocate again, rejected after the join.
    let use_parent = |mut st: S| {
        let mut f = exec(&cx, &mut st, lp.bi, lp.si + 5..lp.si + 8);
        let (obs_bi, store_bi) = (lp.bi + 5, lp.bi + 7);
        f.extend(exec(&cx, &mut st, obs_bi, 0..cx.body.blocks[obs_bi].stmts.len()));
        f.extend(exec(&cx, &mut st, store_bi, 1..4));
        f
    };
    assert!(!use_parent(kept.clone()).iter().any(|m| m.contains("Conf")), "{:?}", use_parent(kept.clone()));
    // Identity is what refuses it: the joined state with `parent`'s identity forged back is proven.
    let mut forged = joined.clone();
    forged.oid.insert(lp.parent, lp.site);
    assert!(!use_parent(forged.clone()).iter().any(|m| m.contains("Conf")), "{:?}", use_parent(forged));
    assert!(use_parent(joined).iter().any(|m| m.contains("Conf: Create")));
}

/// `LOOP` without `escaped = parent`: `escaped` keeps naming the pre-loop object.
fn loop_unassigned() -> String {
    LOOP.replace("        escaped = parent\n", "")
}

/// The same reassignment one loop deeper: the inner loop allocates and reassigns, the use follows the inner loop inside the
/// outer iteration.
fn nested_loop(assign: bool) -> String {
    let inner = if assign { "                escaped = parent\n" } else { "" };
    format!("class Node {{ value: i32 }}\nclass Child {{ next: ArenaRef<Node> }}\nclass Parent {{ child: Child }}\n\
fun main(): i32 {{\n    var node = Node(42)\n    var escaped: ArenaRef<Parent> = Parent(Child())\n    var i = 0\n    while (i < 2) {{\n        \
var j = 0\n        while (j < 2) {{\n            val parent: ArenaRef<Parent> = Parent(Child())\n{inner}            j = j + 1\n        }}\n        \
if val (x = escaped) {{\n            x.child.next = node\n        }}\n        i = i + 1\n    }}\n    return node.value\n}}\n")
}

/// The fixpoint in-state of every reached block (`fixpoint` steps each block last from its final in-state).
fn block_states(cx: &Ctx<'_>) -> HashMap<usize, S> {
    let rec = std::cell::RefCell::new(HashMap::new());
    fixpoint(
        S::default(),
        &|bi, st, rep| {
            rec.borrow_mut().insert(bi, st.clone());
            cx.block(bi, st, rep);
        },
        &|bi, st| cx.edges(bi, st),
        &join,
    );
    rec.into_inner()
}

fn local_named(body: &Body, name: &str) -> Local {
    Local(body.locals.iter().position(|l| l.name.as_deref() == Some(name)).unwrap() as u32)
}

/// Where the `if val (x = escaped) { x.child.next = node }` after the (inner) loop runs: the block and index of the clone of
/// `escaped` (clone, observe, drop follow), and the block and index of the field read of the observed object (read,
/// `Create`, `Store` follow).
fn escaped_use(body: &Body) -> ((usize, usize), (usize, usize)) {
    let escaped = local_named(body, "escaped");
    let find = |p: &dyn Fn(&Statement) -> bool| body.blocks.iter().enumerate().find_map(|(bi, b)| b.stmts.iter().position(|s| p(s)).map(|si| (bi, si))).unwrap();
    let (ob, oi) = find(&|s| matches!(&s.kind, StmtKind::Ref(RefOp::Clone { src: Operand::Copy(p), .. }) if p.local == escaped && p.is_bare()));
    let StmtKind::Observe { object, .. } = body.blocks[ob].stmts[oi + 1].kind else { panic!("{:?}", body.blocks[ob].stmts[oi + 1].kind) };
    let reads_field = |s: &Statement| {
        let mut hit = false;
        s.kind.walk(&mut |u| hit |= matches!(u, Use::Op(Operand::Copy(p)) if p.local == object && !p.is_bare()));
        hit
    };
    ((ob, oi), find(&reads_field))
}

/// The `Parent` sites of `body` in block order, with the field owner each one's `child` gets (run from the block's fixpoint
/// in-state through the field store).
fn parent_facts(cx: &Ctx<'_>, states: &HashMap<usize, S>) -> Vec<(u32, Own)> {
    let mut out = Vec::new();
    for (bi, b) in cx.body.blocks.iter().enumerate() {
        for (si, s) in b.stmts.iter().enumerate() {
            if matches!(&s.kind, StmtKind::Alloc { kind: AllocKind::Object { class }, .. } if class == "Parent") {
                let mut st = states[&bi].clone();
                exec(cx, &mut st, bi, 0..si + 2);
                let site = cx.site_base[bi] + si as u32;
                out.push((site, st.fo[&(site, 0)]));
            }
        }
    }
    out
}

/// The `Conf` findings of the store through `escaped` from `st` (the state where its clone runs). The field facts the loop's
/// region exits dropped are put back first, so the only thing that can still refuse the store is the object identity.
fn use_escaped(cx: &Ctx<'_>, mut st: S, facts: &[(u32, Own)]) -> Vec<String> {
    let ((ob, oi), (sb, si)) = escaped_use(cx.body);
    st.fo.extend(facts.iter().map(|(site, o)| ((*site, 0), *o)));
    let mut f = exec(cx, &mut st, ob, oi..oi + 3);
    f.extend(exec(cx, &mut st, sb, si..si + 3));
    f.retain(|m| m.contains("Conf"));
    f
}

/// Identity of `escaped` where it is used after the loop (state at its clone), and the `Conf` findings of that use.
fn after_loop(src: &str) -> (Option<u32>, Option<u32>, Vec<String>) {
    let (tcx, bodies) = program_bodies(src);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let states = block_states(&cx);
    let facts = parent_facts(&cx, &states);
    let ((ob, oi), _) = escaped_use(body);
    let mut st = states[&ob].clone();
    exec(&cx, &mut st, ob, 0..oi);
    let escaped = local_named(body, "escaped");
    (st.oid.get(&escaped).copied(), Ctx::site_of(&st, escaped), use_escaped(&cx, st, &facts))
}

#[test]
fn an_object_used_after_the_loop_has_no_iteration_identity() {
    // MIR/STATE (no source form: every loop region exit drops all of `fo`, so any use after a loop is refused whatever the
    // identity is). Control: without the reassignment `escaped` keeps the pre-loop site and its use is proven. With it, the
    // use is also refused by provenance (`escaped` may point into either arena), so the identity-only refusal is shown by
    // `adversarial_old_alias_across_repeated_allocations` and `a_conditional_reallocation_drops_the_identity_at_the_join`.
    let (oid, site, f) = after_loop(&loop_unassigned());
    assert!(oid.is_some() && site == oid && f.is_empty(), "{oid:?} {site:?} {f:?}");
    // Reassigned on the back-edge: at the exit it may name the pre-loop object or any iteration's.
    let (oid, site, f) = after_loop(LOOP);
    assert_eq!((oid, site), (None, None));
    assert!(f.iter().any(|m| m.contains("Conf: Create")), "{f:?}");
}

#[test]
fn an_identity_from_an_inner_loop_does_not_escape_the_outer_iteration() {
    let (oid, site, f) = after_loop(&nested_loop(false));
    assert!(oid.is_some() && site == oid && f.is_empty(), "{oid:?} {site:?} {f:?}");
    let (oid, site, f) = after_loop(&nested_loop(true));
    assert_eq!((oid, site), (None, None));
    assert!(f.iter().any(|m| m.contains("Conf: Create")), "{f:?}");
    // Neither does the identity of the inner loop's own object reach the code after the inner loop.
    let src = nested_loop(true);
    let (tcx, bodies) = program_bodies(&src);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let states = block_states(&cx);
    let ((ob, _), _) = escaped_use(body);
    let parent = local_named(body, "parent");
    assert_eq!((states[&ob].oid.get(&parent), Ctx::site_of(&states[&ob], parent)), (None, None), "{:?}", states[&ob].oid);
}

#[test]
fn adversarial_old_alias_across_repeated_allocations() {
    // MIR/STATE: `saved` (a `Ref<Parent>` temp) is a real `Clone` of this iteration's `parent`. The site then allocates
    // again and the new object's `child` is written with the same owner (a true field fact, for the *new* object). The
    // observed store through `saved` must not use it. Only the identity differs between the three runs below: `saved`'s
    // provenance is the same in each.
    let (tcx, bodies) = program_bodies(LOOP);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let lp = the_loop(body);
    let ((ob, oi), _) = escaped_use(body);
    let saved = def_of(&body.blocks[ob].stmts[oi]);
    let mut before = first_iteration_to(&cx, &lp, lp.si + 5);
    run(&cx, &mut before, &stmt_of(StmtKind::Ref(RefOp::Clone { dst: Place::local(saved), src: Operand::Copy(Place::local(lp.parent)) })), 0);
    assert_eq!(before.oid.get(&saved), Some(&lp.site));
    let mut after = before.clone();
    exec(&cx, &mut after, lp.bi, lp.si..lp.si + 2);
    assert_eq!(after.fo.get(&(lp.site, 0)), before.fo.get(&(lp.site, 0)), "the new object's field fact equals the old one's");
    assert_eq!(after.pts.get(&lp.obj), Some(&BTreeSet::from([lp.site])));
    // Even with `saved` pointing at the site through `pts`, the repeated site identifies nothing.
    after.pts.insert(saved, BTreeSet::from([lp.site]));
    assert_eq!((after.oid.get(&saved), Ctx::site_of(&after, saved)), (None, None));
    // The store through `saved` (clone, observe, the field read, `Create`, `Store`).
    let use_saved = |mut st: S| {
        let mut f = run(&cx, &mut st, &stmt_of(StmtKind::Ref(RefOp::Clone { dst: Place::local(lp.cloned), src: Operand::Copy(Place::local(saved)) })), 0);
        f.extend(exec(&cx, &mut st, lp.bi, lp.si + 6..lp.si + 8));
        f.extend(exec(&cx, &mut st, lp.bi + 7, 1..4));
        f.retain(|m| m.contains("Conf"));
        f
    };
    assert_eq!(use_saved(before), Vec::<String>::new(), "no reallocation: proven");
    let mut forged = after.clone();
    forged.oid.insert(saved, lp.site);
    assert_eq!(use_saved(forged), Vec::<String>::new(), "identity is the only thing that differs");
    let f = use_saved(after);
    assert!(f.iter().any(|m| m.contains("Conf: Create")), "{f:?}");
}

// --- #440 case 4: class-qualified field keys (alias class vs exact single-step place) ---

const CLASSED: &str = "class Child {\n    buf: Buf<i32>\n}\nclass H {\n    n: i32\n    scratch: Buf<i32>\n    child: Child\n    other: Child\n    v: Vec<i32>\n\
    unsafe fun touch(): i32 {\n        return this.n\n    }\n    unsafe fun run(): i32 {\n        val c = this.child\n        val y = this\n        val t = this.touch()\n        return y.n + c.buf.cap() + t\n    }\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0, bufEmpty::<i32>(), Child(bufEmpty::<i32>()), Child(bufEmpty::<i32>()), Vec::<i32>())\n        return h.run()\n    }\n}\n";

/// `H.run` of `CLASSED` with `n` buffer temporaries; `this`, the `Child` local `c` and the `H` alias `y`.
struct Classed {
    tcx: crate::ty::TyCtx,
    body: Body,
    bufs: Vec<Local>,
    c: Local,
    y: Local,
}

fn classed(n: u32) -> Classed {
    let (tcx, bodies) = program_bodies(CLASSED);
    let run_body = bodies.into_iter().find(|b| b.name == "H.run").unwrap();
    let named = |name: &str| Local(run_body.locals.iter().position(|l| l.name.as_deref() == Some(name)).unwrap() as u32);
    let (c, y) = (named("c"), named("y"));
    let (body, bufs) = with_bufs_of(&run_body, &tcx, n);
    Classed { tcx, body, bufs, c, y }
}

/// `with_bufs` for a body that has no buffer local of its own: the type comes from a `Buf<i32>` field.
fn with_bufs_of(body: &Body, tcx: &crate::ty::TyCtx, n: u32) -> (Body, Vec<Local>) {
    let ty = place_ty(body, tcx, &field_of(Local(1), 1)).unwrap();
    let mut b = body.clone();
    let first = b.locals.len() as u32;
    for _ in 0..n {
        b.locals.push(LocalDecl { ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
    }
    (b, (first..first + n).map(Local).collect())
}

fn field_of(l: Local, i: u32) -> Place {
    Place { local: l, proj: vec![Proj::Field(i)] }
}

const THIS: Local = Local(1);
const SCRATCH: u32 = 1;
const CHILD: u32 = 2;

/// `dst = src` (projected destination: a field write).
fn assign(dst: Place, src: Place) -> Statement {
    stmt_of(StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src))))
}

/// Stores the fresh allocation `site` (named by `buf`) into `dst`: the statement revives `dst`'s exact single-step place.
fn store_fresh(cx: &Ctx<'_>, st: &mut S, buf: Local, site: u32, dst: Place) {
    st.bufs.mark_born(BufKey::Site(site));
    st.bufs.set(buf, Fact::of(known(site)));
    run(cx, st, &stmt_of(StmtKind::Assign(dst, Rvalue::Use(Operand::Move(Place::local(buf))))), 40 + site);
}

/// An `any_field_dead` state after which `this.scratch` was stored into: its exact place is revived.
fn revived_scratch(cx: &Ctx<'_>, k: &Classed) -> S {
    let mut st = grow_state(&k.bufs);
    st.bufs.mark_fields_dead();
    store_fresh(cx, &mut st, k.bufs[0], 5, field_of(THIS, SCRATCH));
    let key = cx.revive_key(&field_of(THIS, SCRATCH)).unwrap();
    assert!(st.bufs.is_revived(&key) && !cx.is_dead(&st, &field_of(THIS, SCRATCH)), "a single-step store revives its exact place: {:?}", st.bufs);
    st
}

#[test]
fn a_store_revives_only_its_exact_single_step_place() {
    let k = classed(2);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let st = revived_scratch(&cx, &k);
    let nested = Place { local: THIS, proj: vec![Proj::Field(CHILD), Proj::Field(0)] };
    assert_eq!(cx.revive_key(&nested), None, "a nested place has no revivable key");
    assert!(cx.is_dead(&st, &nested), "a nested path stays dead");
    assert!(cx.is_dead(&st, &field_of(k.y, SCRATCH)), "the same field of another base stays dead");
    assert!(cx.is_dead(&st, &field_of(k.c, 0)), "another class's field stays dead");
    assert!(cx.is_dead(&st, &field_of(THIS, CHILD)), "another field of the same object stays dead");
}

#[test]
fn two_consecutive_stores_into_disjoint_fields_keep_both_revivals() {
    let k = classed(3);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let mut st = grow_state(&k.bufs);
    st.bufs.mark_fields_dead();
    store_fresh(&cx, &mut st, k.bufs[0], 5, field_of(THIS, SCRATCH));
    store_fresh(&cx, &mut st, k.bufs[1], 6, field_of(k.c, 0));
    for p in [field_of(THIS, SCRATCH), field_of(k.c, 0)] {
        let key = cx.revive_key(&p).unwrap();
        assert!(st.bufs.is_revived(&key) && !cx.is_dead(&st, &p), "the second store must not drop the first revival: {:?}", st.bufs);
    }
    // A third store into the first field again, and an unrelated scalar and Vec write, keep both.
    run(&cx, &mut st, &assign(field_of(THIS, 4), field_of(THIS, 4)), 8);
    assert!(!cx.is_dead(&st, &field_of(THIS, SCRATCH)) && !cx.is_dead(&st, &field_of(k.c, 0)), "{:?}", st.bufs);
}

#[test]
fn a_write_drops_only_the_revivals_of_the_alias_classes_it_may_replace() {
    let k = classed(3);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let (scratch, child_buf) = (field_of(THIS, SCRATCH), field_of(k.c, 0));
    let both = || {
        let mut st = grow_state(&k.bufs);
        st.bufs.mark_fields_dead();
        store_fresh(&cx, &mut st, k.bufs[0], 5, scratch.clone());
        store_fresh(&cx, &mut st, k.bufs[1], 6, child_buf.clone());
        st
    };
    let live = |st: &S, p: &Place| !cx.is_dead(st, p);
    // A scalar write and a write of another field keep both.
    let mut st = both();
    run(&cx, &mut st, &stmt_of(StmtKind::Assign(field_of(THIS, 0), Rvalue::Use(Operand::Const(Const::Int(1))))), 9);
    assert!(live(&st, &scratch) && live(&st, &child_buf), "{:?}", st.bufs);
    // `this.child = c` stores a `Child`: it may replace `Child.buf` (the holder is replaced), not `H.scratch`.
    let mut st = both();
    run(&cx, &mut st, &assign(field_of(THIS, CHILD), Place::local(k.c)), 9);
    assert!(live(&st, &scratch) && !live(&st, &child_buf), "a holder replacement drops the replaced class only: {:?}", st.bufs);
    // `y.scratch = fresh` through an alias of `this` is a write of the same alias class as `this.scratch`.
    let mut st = both();
    store_fresh(&cx, &mut st, k.bufs[2], 7, field_of(k.y, SCRATCH));
    assert!(live(&st, &child_buf) && st.bufs.is_revived(&cx.revive_key(&field_of(k.y, SCRATCH)).unwrap()) && !st.bufs.is_revived(&cx.revive_key(&scratch).unwrap()), "{:?}", st.bufs);
    // A destination without a field key may replace anything: every revival goes.
    let mut st = both();
    let elem = Place { local: THIS, proj: vec![Proj::Field(CHILD), Proj::Index(Box::new(Operand::Const(Const::Int(0))))] };
    run(&cx, &mut st, &assign(elem, Place::local(k.c)), 9);
    assert!(!live(&st, &scratch) && !live(&st, &child_buf), "an unknown destination drops every revival: {:?}", st.bufs);
}

#[test]
fn alias_mediated_holder_write_invalidates_revived_field() {
    let k = classed(2);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let mut st = revived_scratch(&cx, &k);
    run(&cx, &mut st, &assign(Place::local(k.y), Place::local(THIS)), 6);
    // `y.scratch = this.scratch` writes the field `this` names through its alias, with a value that is not a recorded fresh buffer.
    run(&cx, &mut st, &assign(field_of(k.y, SCRATCH), field_of(THIS, SCRATCH)), 7);
    let key = cx.revive_key(&field_of(THIS, SCRATCH)).unwrap();
    assert!(!st.bufs.is_revived(&key), "a write of the same alias class through an alias of the holder drops the revival: {:?}", st.bufs);
}

#[test]
fn copy_into_and_promote_drop_every_revival_and_a_consumed_base_drops_its_own() {
    let k = classed(2);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let key = cx.revive_key(&field_of(THIS, SCRATCH)).unwrap();
    // `CopyInto` with a bare destination names no field, yet may replace any buffer storage: every revival goes.
    for kind in [
        StmtKind::CopyInto { dst: Place::local(k.c), src: Place::local(k.c), arena: ArenaTarget::Current },
        StmtKind::Promote { dst: Place::local(k.c), src: Place::local(k.c), arena: ArenaTarget::Current },
    ] {
        let mut st = revived_scratch(&cx, &k);
        run(&cx, &mut st, &stmt_of(kind), 6);
        assert!(!st.bufs.is_revived(&key), "CopyInto/Promote drop every revival: {:?}", st.bufs);
    }
    // Consuming the holder (`y = move this`) takes the revivals of `this` along: the object now lives under another name.
    let mut st = revived_scratch(&cx, &k);
    run(&cx, &mut st, &stmt_of(StmtKind::Move { dst: Place::local(k.y), src: Place::local(THIS) }), 6);
    assert!(!st.bufs.is_revived(&key), "a consumed holder keeps no revival: {:?}", st.bufs);
}

#[test]
fn a_write_of_a_vec_drops_the_revival_of_the_buffer_field_inside_it() {
    let k = classed(2);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    // `Vec`'s own `Buf` field, reached by a nested path: only its alias class is used, as a single-step key on another base.
    let nested = cx.field_key(&Place { local: THIS, proj: vec![Proj::Field(4), Proj::Field(0)] }).expect("a Vec has a keyed buffer field");
    let BufKey::Field { class, path, .. } = nested else { panic!("{nested:?}") };
    let key = BufKey::Field { base: k.y, class, path, nested: false };
    let mut st = grow_state(&k.bufs);
    st.bufs.mark_fields_dead();
    st.bufs.revive(&key);
    assert!(st.bufs.is_revived(&key));
    // `this.v = this.v`: a `Vec` holds a `Buf`, so a projected write of one may replace that storage.
    run(&cx, &mut st, &assign(field_of(THIS, 4), field_of(THIS, 4)), 6);
    assert!(!st.bufs.is_revived(&key), "a Vec-typed projected write drops the revival of the Vec's buffer class: {:?}", st.bufs);
}

/// `H.run` with the block of the `touch` call emptied of statements, and that block's index.
fn call_block(k: &Classed) -> (Body, usize) {
    let mut body = k.body.clone();
    let bi = body.blocks.iter().position(|b| matches!(b.term.as_ref().map(|t| &t.kind), Some(TermKind::Call { callee, .. }) if callee == "H.touch")).unwrap();
    body.blocks[bi].stmts.clear();
    (body, bi)
}

#[test]
fn call_mediated_replacement_invalidates_revived_field() {
    let k = classed(2);
    let (body, bi) = call_block(&k);
    for (preserving, kept) in [(BTreeSet::new(), false), (BTreeSet::from(["H.touch".to_string()]), true)] {
        // The callee has a contract, as `Summaries::of` gives one in the same pass as `field_preserving` (it grows no buffer).
        let sums = Summaries { field_preserving: preserving, effects: BTreeMap::from([("H.touch".to_string(), BufEffects::default())]), ..Summaries::default() };
        let cx = make_ctx(&body, &k.tcx, None, &sums);
        let mut st = revived_scratch(&cx, &k);
        cx.block(bi, &mut st, &mut |_, _| {});
        assert_eq!(!cx.is_dead(&st, &field_of(THIS, SCRATCH)), kept, "a call that may write fields drops the revival, a field-preserving one keeps it: {:?}", st.bufs);
    }
}

#[test]
fn join_drops_revived_fact_when_only_one_path_keeps_it() {
    let k = classed(2);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let kept = revived_scratch(&cx, &k);
    let mut dropped = kept.clone();
    // A write of the same alias class through an alias of the holder, of a value that is not a fresh buffer.
    run(&cx, &mut dropped, &assign(field_of(k.y, SCRATCH), field_of(THIS, SCRATCH)), 7);
    let scratch = field_of(THIS, SCRATCH);
    assert!(cx.is_dead(&join(&kept, &dropped), &scratch) && cx.is_dead(&join(&dropped, &kept), &scratch), "live on one path only");
    assert!(!cx.is_dead(&join(&kept, &kept.clone()), &scratch), "kept on both paths");
}

#[test]
fn explicit_relocation_mark_overrides_a_revived_exact_key() {
    let k = classed(3);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    // Unrecorded relocation, then a grow of a local loaded from `y.scratch` (the alias class of `this.scratch`), then a fresh
    // store into `this.scratch`: the explicit mark still wins over the exact revival.
    let mut st = grow_state(&k.bufs);
    st.bufs.mark_fields_dead();
    let loaded = k.bufs[1];
    run(&cx, &mut st, &assign(Place::local(loaded), field_of(k.y, SCRATCH)), 3);
    run(&cx, &mut st, &grow(k.bufs[2], loaded), 4);
    store_fresh(&cx, &mut st, k.bufs[0], 5, field_of(THIS, SCRATCH));
    let key = cx.revive_key(&field_of(THIS, SCRATCH)).unwrap();
    assert!(st.bufs.is_revived(&key), "the store revived its exact place: {:?}", st.bufs);
    assert!(cx.is_dead(&st, &field_of(THIS, SCRATCH)), "a same-alias-class relocation mark beats the revival: {:?}", st.bufs);
    // A grow of a local loaded from the same alias class after the revival drops it.
    let mut st = revived_scratch(&cx, &k);
    run(&cx, &mut st, &assign(Place::local(loaded), field_of(k.y, SCRATCH)), 6);
    run(&cx, &mut st, &grow(k.bufs[2], loaded), 7);
    assert!(!st.bufs.is_revived(&key) && cx.is_dead(&st, &field_of(THIS, SCRATCH)), "{:?}", st.bufs);
}

#[test]
fn growing_a_local_loaded_from_a_field_consumes_locals_of_its_alias_class_only() {
    let k = classed(4);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let (lx, ly, lc) = (k.bufs[0], k.bufs[1], k.bufs[2]);
    let mut st = grow_state(&k.bufs);
    run(&cx, &mut st, &assign(Place::local(lx), field_of(THIS, SCRATCH)), 1);
    run(&cx, &mut st, &assign(Place::local(ly), field_of(k.y, SCRATCH)), 2);
    run(&cx, &mut st, &assign(Place::local(lc), field_of(k.c, 0)), 3);
    let kx = cx.field_key(&field_of(THIS, SCRATCH)).unwrap();
    let kc = cx.field_key(&field_of(k.c, 0)).unwrap();
    // `H.scratch` and `Child.buf` share index 1 vs 0 here but are told apart by class, not index.
    assert!(matches!((kx, kc), (BufKey::Field { class: a, .. }, BufKey::Field { class: b, .. }) if a != b));
    run(&cx, &mut st, &grow(k.bufs[3], lx), 4);
    assert!(dead(&st, ly), "`y.scratch` may be `this.scratch`: {:?}", st.bufs);
    assert!(!dead(&st, lc) && !cx.is_dead(&st, &field_of(k.c, 0)), "`Child.buf` is another alias class: {:?}", st.bufs);
}

/// `x = A; alias = A; tmp = x.scratch; x = B; grown = grow(tmp); x.scratch = fresh; use(alias.scratch)`: `tmp` still names the
/// storage of `A.scratch` after `x` names `B`, so the grow consumes `A.scratch` and a store into `B.scratch` must not revive it.
/// `y` plays `x`, `this` plays `alias`; `redefine` is the statement that makes `y` name another object.
fn stale_holder_state(cx: &Ctx<'_>, k: &Classed, redefine: bool, copy_tmp: bool) -> S {
    let mut st = grow_state(&k.bufs);
    let (tmp, copy, grown, fresh) = (k.bufs[0], k.bufs[1], k.bufs[2], k.bufs[3]);
    run(cx, &mut st, &assign(Place::local(k.y), Place::local(THIS)), 1);
    run(cx, &mut st, &assign(Place::local(tmp), field_of(k.y, SCRATCH)), 2);
    let src = if copy_tmp {
        run(cx, &mut st, &assign(Place::local(copy), Place::local(tmp)), 3);
        copy
    } else {
        tmp
    };
    if redefine {
        run(cx, &mut st, &assign(Place::local(k.y), field_of(THIS, 3)), 4);
    }
    run(cx, &mut st, &grow(grown, src), 5);
    store_fresh(cx, &mut st, fresh, 6, field_of(k.y, SCRATCH));
    st
}

/// `y = this; tmp = y.scratch; <redefine>; grow(tmp); y.scratch = fresh`, then whether `y.scratch` is dead. `redefine` runs between
/// the load and the grow.
fn reassigned_holder_state(cx: &Ctx<'_>, k: &Classed, redefine: &[Statement]) -> S {
    let mut st = grow_state(&k.bufs);
    run(cx, &mut st, &assign(Place::local(k.y), Place::local(THIS)), 1);
    run(cx, &mut st, &assign(Place::local(k.bufs[0]), field_of(k.y, SCRATCH)), 2);
    for (i, r) in redefine.iter().enumerate() {
        run(cx, &mut st, r, 3 + i as u32);
    }
    run(cx, &mut st, &grow(k.bufs[1], k.bufs[0]), 8);
    store_fresh(cx, &mut st, k.bufs[2], 9, field_of(k.y, SCRATCH));
    st
}

#[test]
fn an_identity_preserving_reassignment_keeps_the_relocation_on_the_holders_own_key() {
    let k = classed(3);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let live = |st: &S| !cx.is_dead(st, &field_of(k.y, SCRATCH));
    // Positive: `y` already names the object `this` names, so `y = this` changes nothing and the store replaces the
    // relocated field (what `e2c6108` accepted).
    let st = reassigned_holder_state(&cx, &k, &[assign(Place::local(k.y), Place::local(THIS))]);
    assert!(live(&st), "positive control: {:?}", st.bufs);
    // Negative: `y` is redefined to another object (the existing different-object case).
    let st = reassigned_holder_state(&cx, &k, &[assign(Place::local(k.y), field_of(THIS, 3))]);
    assert!(!live(&st), "a different object keeps the old storage dead: {:?}", st.bufs);
    // Unknown identity: `y` and `c` were never copied from one another, so `y = c` proves nothing.
    let st = reassigned_holder_state(&cx, &k, &[assign(Place::local(k.y), Place::local(k.c))]);
    assert!(!live(&st), "unproven identity stays conservative: {:?}", st.bufs);
    // The proof is lost when either side is redefined in between: `this` now names another object, so `y = this` is a
    // different object than the one `y` named.
    let st = reassigned_holder_state(&cx, &k, &[assign(Place::local(THIS), field_of(THIS, 3)), assign(Place::local(k.y), Place::local(THIS))]);
    assert!(!live(&st), "a redefined `this` ends the identity proof: {:?}", st.bufs);
    // A copy of the proven alias keeps nothing it was not given: `c = y` says nothing about `y = c` later.
    let st = reassigned_holder_state(&cx, &k, &[assign(Place::local(k.c), Place::local(k.y)), assign(Place::local(k.y), Place::local(k.c))]);
    assert!(live(&st), "`c = y` then `y = c` is an identity-preserving pair too: {:?}", st.bufs);
}

#[test]
fn the_same_object_proof_is_agreed_at_joins_and_dropped_on_redefinition() {
    let k = classed(1);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let mut with = s();
    run(&cx, &mut with, &assign(Place::local(k.y), Place::local(THIS)), 1);
    assert!(with.bufs.same_object(k.y, THIS) && with.bufs.same_object(THIS, k.y), "a plain copy proves identity both ways");
    let without = s();
    assert!(!join(&with, &without).bufs.same_object(k.y, THIS) && !join(&without, &with).bufs.same_object(k.y, THIS), "one path only proves nothing");
    assert!(join(&with, &with.clone()).bufs.same_object(k.y, THIS), "both paths keep it");
    let mut redefined = with.clone();
    run(&cx, &mut redefined, &assign(Place::local(THIS), field_of(THIS, 3)), 2);
    assert!(!redefined.bufs.same_object(k.y, THIS), "redefining either side drops it");
    // A buffer copy proves nothing about objects, and a call result or field read never sets a pair.
    let mut other = s();
    run(&cx, &mut other, &assign(Place::local(k.c), field_of(THIS, CHILD)), 3);
    assert!(!other.bufs.same_object(k.c, THIS));
}

#[test]
fn a_store_into_the_new_holder_does_not_revive_the_storage_a_stale_local_relocated() {
    let k = classed(4);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let old_object = field_of(THIS, SCRATCH);
    // Control: without the holder redefinition the store is into the object that was relocated, so it is live again.
    let st = stale_holder_state(&cx, &k, false, false);
    assert!(!cx.is_dead(&st, &field_of(k.y, SCRATCH)), "control: a store into the relocated field itself revives it: {:?}", st.bufs);
    // The holder is redefined before the grow: `this.scratch` (the old object) stays consumed, whichever local carries the buffer.
    for copy_tmp in [false, true] {
        let st = stale_holder_state(&cx, &k, true, copy_tmp);
        assert!(cx.is_dead(&st, &old_object), "copy_tmp={copy_tmp}: the old object's relocated storage stays dead: {:?}", st.bufs);
    }
}

#[test]
fn holder_replacement_after_relocation_stays_conservative() {
    let k = classed(3);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let mut st = grow_state(&k.bufs);
    // A grow of a local loaded from `c.buf` consumes `Child.buf`.
    run(&cx, &mut st, &assign(Place::local(k.bufs[0]), field_of(k.c, 0)), 1);
    run(&cx, &mut st, &grow(k.bufs[1], k.bufs[0]), 2);
    let kc = cx.field_key(&field_of(k.c, 0)).unwrap();
    assert!(st.bufs.is_dead_key(&kc));
    // `c = this.other`: `c` names another `Child`, which may be the consumed one.
    run(&cx, &mut st, &assign(Place::local(k.c), field_of(THIS, 3)), 3);
    let BufKey::Field { class, path, nested, .. } = kc else { unreachable!() };
    assert!(!st.bufs.is_dead_key(&kc) && st.bufs.is_dead_key(&BufKey::Field { base: Local(u32::MAX), class, path, nested }), "the mark moves off the old base, alias class kept: {:?}", st.bufs);
    assert!(cx.is_dead(&st, &field_of(k.c, 0)), "the new holder's field stays dead");
    // A revival belongs to the old object: redefining its base drops it.
    let mut st = grow_state(&k.bufs);
    st.bufs.mark_fields_dead();
    store_fresh(&cx, &mut st, k.bufs[2], 5, field_of(k.c, 0));
    assert!(!cx.is_dead(&st, &field_of(k.c, 0)));
    run(&cx, &mut st, &assign(Place::local(k.c), field_of(THIS, 3)), 6);
    assert!(!st.bufs.is_revived(&kc) && cx.is_dead(&st, &field_of(k.c, 0)), "{:?}", st.bufs);
}

#[test]
fn unknown_projections_and_unknown_storage_keep_the_conservative_fallback() {
    let k = classed(1);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let unknown = [
        Place { local: THIS, proj: vec![Proj::Variant(0), Proj::Field(0)] },
        Place { local: THIS, proj: vec![Proj::Some] },
        Place { local: k.bufs[0], proj: vec![Proj::Index(Box::new(Operand::Const(Const::Int(0))))] },
    ];
    let kc = cx.field_key(&field_of(k.c, 0)).unwrap();
    let states: Vec<(&str, S, bool)> = vec![
        ("clean", s(), false),
        ("any field", { let mut st = s(); st.bufs.mark_fields_dead(); st }, true),
        ("a recorded field class", { let mut st = s(); st.bufs.mark_dead(kc); st }, true),
        ("an allocation", { let mut st = s(); st.bufs.mark_dead(BufKey::Site(3)); st }, false),
    ];
    for p in &unknown {
        assert_eq!(cx.field_key(p), None, "{p:?}");
        for (name, st, dead_expected) in &states {
            assert_eq!(cx.is_dead(st, p), *dead_expected, "{name}: {p:?}");
            assert_eq!(cx.is_dead(st, p), st.bufs.some_field_dead(), "{name}: {p:?}");
        }
    }
}

fn parts(k: BufKey) -> (u32, u32, bool) {
    let BufKey::Field { class, path, nested, .. } = k else { panic!("not a field key: {k:?}") };
    (class, path, nested)
}

const OTHER: u32 = 3;

/// `this.child.buf`, `this.other.buf`, `c.buf` (`c = this.child`) and `this.scratch` of `CLASSED`'s `H.run`.
fn nested_places(k: &Classed) -> (Place, Place, Place, Place) {
    let nested = |holder| Place { local: THIS, proj: vec![Proj::Field(holder), Proj::Field(0)] };
    (nested(CHILD), nested(OTHER), field_of(k.c, 0), field_of(THIS, SCRATCH))
}

#[test]
fn a_nested_field_path_key_is_exact_for_bookkeeping_and_terminal_for_aliasing() {
    let k = classed(1);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let (h_child_buf, h_other_buf, c_buf, h_scratch) = nested_places(&k);
    let k_child = parts(cx.field_key(&h_child_buf).expect("nested class-field path has a key"));
    let k_other = parts(cx.field_key(&h_other_buf).expect("nested class-field path has a key"));
    let k_direct = cx.field_key(&c_buf).expect("direct class-field path has a key");
    let k_scratch = parts(cx.field_key(&h_scratch).expect("scratch has a key"));
    assert!(k_child.2 && !parts(k_direct).2, "nested flags: {k_child:?} {k_direct:?}");
    assert_eq!(k_child.0, parts(k_direct).0, "same terminal declaring class+index");
    assert_eq!(k_child.0, k_other.0, "different prefixes to Child.buf conservatively alias");
    assert_ne!(k_child.0, k_scratch.0, "Child.buf vs H.scratch are different fields");
    assert_ne!(k_child.1, k_other.1, "full paths differ for exact bookkeeping");
    assert_ne!(k_child.1, parts(k_direct).1, "direct vs nested exact paths differ");
    assert_eq!(cx.revive_key(&h_child_buf), None, "nested places are never revived");
    let mut st = s();
    st.bufs.mark_dead(BufKey::Field { base: Local(77), class: k_child.0, path: 0, nested: true });
    for (name, place) in [("nested", &h_child_buf), ("other", &h_other_buf), ("direct", &c_buf)] {
        assert!(cx.is_dead(&st, place), "{name}: same alias class must be dead");
    }
    assert!(!cx.is_dead(&st, &h_scratch), "unrelated field stays live");
    // Exact revival: after any_field_dead, storing into the single-step direct place revives only that exact place.
    let mut st = s();
    st.bufs.mark_fields_dead();
    st.bufs.revive(&k_direct);
    assert!(!cx.is_dead(&st, &c_buf));
    assert!(cx.is_dead(&st, &h_child_buf), "an aliasing/nested path is not exactly revived");
    assert!(cx.is_dead(&st, &h_other_buf));
}

#[test]
fn a_projection_without_a_class_field_path_keeps_the_any_dead_field_fallback() {
    let k = classed(1);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    // A class-field prefix followed by an enum payload, `Some` or an array element has no class-field path.
    for no_path_place in [
        Place { local: THIS, proj: vec![Proj::Field(CHILD), Proj::Variant(0), Proj::Field(0)] },
        Place { local: THIS, proj: vec![Proj::Field(CHILD), Proj::Some] },
        Place { local: THIS, proj: vec![Proj::Field(SCRATCH), Proj::Index(Box::new(Operand::Const(Const::Int(0))))] },
    ] {
        assert_eq!(cx.field_key(&no_path_place), None, "non-class-field path has no key: {no_path_place:?}");
        let mut st = s();
        st.bufs.mark_dead(BufKey::Field { base: Local(77), class: 0, path: 0, nested: false });
        assert!(cx.is_dead(&st, &no_path_place), "{no_path_place:?}");
        let mut st = s();
        st.bufs.mark_fields_dead();
        assert!(cx.is_dead(&st, &no_path_place), "{no_path_place:?}");
        let mut st = s();
        st.bufs.mark_dead(BufKey::Site(1));
        assert!(!cx.is_dead(&st, &no_path_place), "a site-wide mark does not touch fields: {no_path_place:?}");
    }
}

#[test]
fn nested_field_store_never_revives() {
    let k = classed(1);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let (h_child_buf, h_other_buf, c_buf, _) = nested_places(&k);
    let mut st = grow_state(&k.bufs);
    st.bufs.mark_fields_dead();
    store_fresh(&cx, &mut st, k.bufs[0], 5, h_child_buf.clone());
    let kn = cx.field_key(&h_child_buf).unwrap();
    assert!(!st.bufs.is_revived(&kn), "a nested store records no revival: {:?}", st.bufs);
    for (name, place) in [("nested", &h_child_buf), ("other", &h_other_buf), ("direct", &c_buf)] {
        assert!(cx.is_dead(&st, place), "{name}: a nested store revives nothing: {:?}", st.bufs);
    }
}

/// `BufCap` read of `p`: its findings.
fn read_cap(cx: &Ctx<'_>, st: &mut S, p: Place, site: u32) -> Vec<String> {
    run(cx, st, &stmt_of(StmtKind::Intrinsic { dst: Some(Place::local(Local(0))), op: IntrinsicOp::BufCap, args: vec![Operand::Copy(p)], arena: None }), site)
}

#[test]
fn a_grow_through_one_access_path_consumes_every_path_to_the_same_field() {
    // Evidence class STATE: the transfer function on the real `H.run` body of `CLASSED`.
    let k = classed(4);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let (h_child_buf, h_other_buf, c_buf, h_scratch) = nested_places(&k);
    for (via, read) in [("c.buf", &h_child_buf), ("this.child.buf", &c_buf)] {
        let (grown, other_path, scratch) = (k.bufs[0], k.bufs[1], k.bufs[2]);
        let (grown_from, other_from) = if via == "c.buf" { (&c_buf, &h_child_buf) } else { (&h_child_buf, &c_buf) };
        let mut st = grow_state(&k.bufs);
        run(&cx, &mut st, &assign(Place::local(grown), grown_from.clone()), 1);
        run(&cx, &mut st, &assign(Place::local(other_path), other_from.clone()), 2);
        run(&cx, &mut st, &assign(Place::local(scratch), h_scratch.clone()), 3);
        run(&cx, &mut st, &grow(k.bufs[3], grown), 4);
        assert!(dead(&st, other_path), "{via}: a local loaded through the other path is consumed: {:?}", st.bufs);
        assert!(!dead(&st, scratch) && !cx.is_dead(&st, &h_scratch), "{via}: H.scratch is another alias class: {:?}", st.bufs);
        assert!(cx.is_dead(&st, &h_other_buf), "{via}: another prefix to Child.buf conservatively aliases: {:?}", st.bufs);
        let found = read_cap(&cx, &mut st, read.clone(), 5);
        assert!(found.iter().any(|m| m.contains("T1") && m.contains("relocated")), "{via}: the read through the other path is rejected: {found:?}");
    }
}

#[test]
fn a_nested_relocation_mark_beats_an_exact_revival_of_its_alias_class() {
    let k = classed(3);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let (h_child_buf, _, c_buf, _) = nested_places(&k);
    let mut st = grow_state(&k.bufs);
    st.bufs.mark_fields_dead();
    run(&cx, &mut st, &assign(Place::local(k.bufs[1]), h_child_buf), 1);
    run(&cx, &mut st, &grow(k.bufs[2], k.bufs[1]), 2);
    store_fresh(&cx, &mut st, k.bufs[0], 5, c_buf.clone());
    let kc = cx.revive_key(&c_buf).unwrap();
    assert!(st.bufs.is_revived(&kc), "the store revived its exact place: {:?}", st.bufs);
    assert!(cx.is_dead(&st, &c_buf), "the nested relocation mark of the alias class beats the revival: {:?}", st.bufs);
}

// --- #460: a whole-handle write through `*x` redefines the class handle `x` like `x = ..` ---

fn deref_place(l: Local) -> Place {
    Place { local: l, proj: vec![Proj::Deref] }
}

/// `main` of `HOLDER` with two `S` handles `x`, `y`, and a state in which `y` carries a full set of facts and `x` stale ones.
fn with_two_handles(f: impl FnOnce(&Ctx<'_>, Local, Local, S)) {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (x, y) = two_holders(&tcx, body);
    assert_ne!(x, y);
    let sums = Summaries::default();
    let cx = make_ctx(body, &tcx, None, &sums);
    let mut st = s();
    st.f.insert(y, Own::Param(Local(3)));
    st.oid.insert(y, 11);
    st.pts.insert(y, BTreeSet::from([11, 12]));
    st.pv.insert(y, Pv::from([Alt { pairs: Some(BTreeMap::new()), obs: BTreeSet::new(), poison: false }]));
    st.f.insert(x, Own::Param(Local(1)));
    st.oid.insert(x, 5);
    st.pts.insert(x, BTreeSet::from([5]));
    f(&cx, x, y, st);
}

#[test]
fn a_deref_handle_copy_gives_the_target_the_facts_of_a_bare_source_like_a_bare_copy() {
    with_two_handles(|cx, x, y, st| {
        for dst in [Place::local(x), deref_place(x)] {
            let mut st = st.clone();
            run(cx, &mut st, &assign(dst.clone(), Place::local(y)), 0);
            assert_eq!(st.f.get(&x), Some(&Own::Param(Local(3))), "{dst:?}");
            assert_eq!(st.oid.get(&x), Some(&11), "{dst:?}");
            assert_eq!(st.pts.get(&x), Some(&BTreeSet::from([11, 12])), "{dst:?}");
            assert_eq!(st.pv.get(&x), Some(&Pv::from([Alt { pairs: Some(BTreeMap::new()), obs: BTreeSet::new(), poison: false }])), "{dst:?}");
        }
    });
}

#[test]
fn a_deref_handle_copy_of_a_field_or_a_dereferenced_source_invalidates_the_target_and_proves_no_identity() {
    with_two_handles(|cx, x, y, st| {
        for src in [Place { local: y, proj: vec![Proj::Field(1)] }, deref_place(y)] {
            let mut st = st.clone();
            st.bufs.set_same(x, y);
            run(cx, &mut st, &assign(deref_place(x), src.clone()), 0);
            assert_eq!((st.f.get(&x), st.oid.get(&x), st.pts.get(&x)), (None, None, None), "{src:?}");
            assert!(!st.bufs.same_object(x, y), "{src:?}");
        }
    });
}

#[test]
fn a_deref_handle_copy_keeps_the_buffer_keys_only_with_a_proven_identity_and_the_field_owner_facts() {
    with_two_handles(|cx, x, y, st| {
        let (b, k) = (known(7), BTreeMap::from([((5u32, 0u32), Own::Param(Local(2)))]));
        let mut proven = st.clone();
        proven.bufs.set_same(x, y);
        proven.bufs.set(x, fact(&[b]));
        proven.fo = k.clone();
        run(cx, &mut proven, &assign(deref_place(x), Place::local(y)), 0);
        assert_eq!(proven.bufs.fact(x), fact(&[b]), "same_object(x, y): the keys of x survive");
        assert_eq!(proven.fo, k, "a handle redefinition writes no field");
        let mut unproven = st.clone();
        unproven.bufs.set(x, fact(&[b]));
        run(cx, &mut unproven, &assign(deref_place(x), Place::local(y)), 0);
        assert_ne!(unproven.bufs.fact(x), fact(&[b]), "no proof: the old keys are forgotten");
        // A real field write still invalidates `fo`.
        let mut written = st.clone();
        written.fo = k.clone();
        run(cx, &mut written, &assign(Place { local: x, proj: vec![Proj::Deref, Proj::Field(0)] }, Place::local(y)), 0);
        assert!(written.fo.is_empty(), "{:?}", written.fo);
    });
}

#[test]
fn a_deref_handle_copy_publishes_nothing_but_a_field_write_still_does() {
    let k = classed(0);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let esc_after = |dst: Place| {
        let mut st = s();
        st.pts.insert(THIS, BTreeSet::from([7]));
        run(&cx, &mut st, &assign(dst, Place::local(THIS)), 0);
        st.esc
    };
    let bare = esc_after(Place::local(k.y));
    assert!(bare.is_empty(), "{bare:?}");
    assert_eq!(esc_after(Place { local: k.y, proj: vec![Proj::Deref] }), bare, "`*y = this` is as local as `y = this`");
    assert_eq!(esc_after(field_of(k.y, 0)), BTreeSet::from([7]), "a real field write publishes the source");
}

#[test]
fn a_deref_handle_copy_keeps_the_revivals_of_independent_fields_and_still_forgets_the_old_object() {
    let k = classed(2);
    let sums = Summaries::default();
    let cx = make_ctx(&k.body, &k.tcx, None, &sums);
    let key = cx.revive_key(&field_of(THIS, SCRATCH)).unwrap();
    for dst in [Place::local(k.y), Place { local: k.y, proj: vec![Proj::Deref] }] {
        let mut st = revived_scratch(&cx, &k);
        st.bufs.set(k.y, fact(&[known(9)]));
        run(&cx, &mut st, &assign(dst.clone(), Place::local(THIS)), 6);
        assert!(st.bufs.is_revived(&key) && !cx.is_dead(&st, &field_of(THIS, SCRATCH)), "{dst:?}: {:?}", st.bufs);
        assert_ne!(st.bufs.fact(k.y), fact(&[known(9)]), "{dst:?}: the old facts of `y` are forgotten");
    }
}

// --- #467 C1: a forwarded buffer keeps the identity of the argument ---

#[test]
fn a_returned_parameter_is_forwarded_with_its_index_and_nothing_else_is() {
    with_returned_buf(|cx| {
        let r = cx.body.ret;
        let mut st = s();
        st.bufs.set(r, Fact::of(Store::Entry(2)));
        assert_eq!(cx.returned_buf(&st), Some(BufResult::Forwarded(2)), "the index is the parameter's own position");
        let variant = |edit: &dyn Fn(&mut S)| {
            let mut v = st.clone();
            edit(&mut v);
            cx.returned_buf(&v)
        };
        assert_eq!(variant(&|v| v.bufs.set(r, Fact { consumed: true, ..Fact::of(Store::Entry(2)) })), None, "a relocated parameter");
        assert_eq!(variant(&|v| v.bufs.set(r, fact(&[Store::Entry(0), Store::Entry(1)]))), None, "two indices");
        for extra in [Store::Unrecorded, Store::Earlier(3), Store::Empty(1), known(4), Store::Known(fkey(1, 0))] {
            assert_eq!(variant(&|v| v.bufs.set(r, fact(&[Store::Entry(2), extra]))), None, "{extra:?}");
        }
        for alone in [Store::Unrecorded, Store::Earlier(3), Store::Empty(1)] {
            assert_eq!(variant(&|v| v.bufs.set(r, Fact::of(alone))), None, "{alone:?}");
        }
    });
}

#[test]
fn forwarding_never_creates_freshness() {
    // `copied` keeps the fact whole: an `Entry` stays an `Entry`, so it is never `publishable`, born or a single fresh site.
    let mut b = Bufs::default();
    b.set(Local(1), Fact::of(Store::Entry(3)));
    let c = b.copied(Local(1));
    assert_eq!(c, Fact::of(Store::Entry(3)));
    b.set(Local(2), c);
    assert!(!b.publishable(Local(2)) && b.single_fresh(Local(2)).is_none());
    // A consumed source stays consumed in the copy.
    b.mark_dead(BufKey::Site(9));
    b.set(Local(4), Fact { consumed: true, ..Fact::of(Store::Entry(3)) });
    assert!(b.copied(Local(4)).consumed);
}

#[test]
fn a_redefined_base_moves_the_field_keys_of_a_snapshot_like_those_of_the_state() {
    let (l, other) = (Local(5), Local(6));
    let moved = Store::Known(BufKey::Field { base: Local(u32::MAX), class: 90, path: 0, nested: false });
    let f = Fact::of(Store::Known(BufKey::Field { base: l, class: 90, path: 0, nested: false }));
    assert_eq!(f.clone().rebased(l), Fact::of(moved));
    assert_eq!(f.clone().rebased(other), f, "another base is untouched");
    let mut b = Bufs::default();
    b.set(Local(1), f);
    b.forget(l);
    assert_eq!(b.fact(Local(1)), Fact::of(moved), "`forget` applies the same rule");
}

// --- #467: the owner proof of a grow, on the alternatives of the name ---

fn grow_findings(alts: &[Store], owner: Option<Own>, arena_owner: Own) -> Vec<String> {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 2);
    let (src, dst) = (ex[0], ex[1]);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let mut st = grow_state(&[]);
    st.f.insert(Local(1), arena_owner);
    match owner {
        Some(o) => {
            st.f.insert(src, o);
        }
        None => {
            st.f.remove(&src);
        }
    }
    set(&mut st, src, alts);
    let mut found = Vec::new();
    cx.stmt(&mut st, &grow(dst, src), 3, 0, &mut |_, m| found.push(m));
    found.into_iter().filter(|m| m.contains("BufGrow")).collect()
}

const ARENA: Own = Own::Dyn(Local(9));

#[test]
fn a_fresh_or_ref_arg_owner_is_not_a_proof_that_two_arenas_are_one() {
    for o in [Own::Fresh, Own::RefArg(0), Own::AnyScoped, Own::NotScoped] {
        let f = grow_findings(&[known(1)], Some(o), o);
        assert_eq!(f.len(), 1, "{o:?} on both sides proves nothing: {f:?}");
        assert!(f[0].contains("OwnerUnknown"), "{f:?}");
    }
    assert!(grow_findings(&[known(1)], Some(ARENA), ARENA).is_empty(), "control: one proven arena");
}

#[test]
fn a_grow_looks_at_every_alternative_not_at_the_joined_owner() {
    // `st.f` says `ARENA` (the join of an empty buffer and an owned one reduces to the owner), yet the alternatives decide.
    assert!(grow_findings(&[Store::Empty(1), known(1)], Some(ARENA), ARENA).is_empty(), "an empty alternative is allowed by a grow");
    assert!(grow_findings(&[known(1), known(2)], Some(ARENA), ARENA).is_empty(), "several sites of one proven arena");
    let f = grow_findings(&[known(1), known(2)], Some(Own::Dyn(Local(8))), ARENA);
    assert!(f.len() == 1 && f[0].contains("OwnerMismatch"), "{f:?}");
    let f = grow_findings(&[known(1), known(2)], None, ARENA);
    assert!(f.len() == 1 && f[0].contains("OwnerUnknown"), "{f:?}");
    let f = grow_findings(&[Store::Known(fkey(1, 0)), Store::Known(fkey(1, 1))], Some(ARENA), ARENA);
    assert!(f.len() == 1 && f[0].contains("MultipleAlternatives"), "{f:?}");
    let f = grow_findings(&[Store::Unrecorded], None, ARENA);
    assert!(f.len() == 1 && f[0].contains("OwnerUnknown"), "{f:?}");
}

fn store_findings(alts: &[Store], with_arena: bool) -> Vec<String> {
    let (tcx, bodies) = program_bodies(HOLDER);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (b2, ex) = with_bufs(body, &tcx, 1);
    let sums = Summaries::default();
    let cx = make_ctx(&b2, &tcx, None, &sums);
    let mut st = grow_state(&[ex[0]]);
    set(&mut st, ex[0], alts);
    let arena = with_arena.then_some(ArenaTarget::ObjectArena(Local(1)));
    let s = stmt_of(StmtKind::Intrinsic { dst: None, op: IntrinsicOp::SlotStore, args: vec![Operand::Copy(Place::local(ex[0])), Operand::Const(Const::Int(0)), Operand::Const(Const::Int(1))], arena });
    let mut found = Vec::new();
    cx.stmt(&mut st, &s, 3, 0, &mut |_, m| found.push(m));
    found.into_iter().filter(|m| m.contains("SlotStore")).collect()
}

#[test]
fn a_store_into_an_arena_is_strict_and_a_store_without_one_needs_no_owner() {
    assert!(store_findings(&[Store::Empty(1)], false).is_empty(), "no arena, no requirement");
    assert!(store_findings(&[Store::Unrecorded], false).is_empty());
    let f = store_findings(&[Store::Empty(1)], true);
    assert!(f.len() == 1 && f[0].contains("Strict") && f[0].contains("Empty"), "{f:?}");
    let f = store_findings(&[Store::Empty(1), known(1)], true);
    assert!(f.len() == 1 && f[0].contains("reason: Empty"), "an empty alternative under Strict: {f:?}");
    assert!(store_findings(&[known(1)], true).is_empty(), "an owned buffer in its own arena");
}

// --- the order of a call's transfer (#467): the effects hit what the operands name before the call, the result comes after ---

const CALLS: &str = "class H {\n    n: i32\n    unsafe fun next(b: Buf<i32>): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), 2)\n    }\n\
    unsafe fun fwd(b: Buf<i32>, c: Buf<i32>): Buf<i32> {\n        return b\n    }\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val a = bufEmpty::<i32>()\n        val c = bufEmpty::<i32>()\n        val r = h.next(move a)\n        val f = h.fwd(move c, bufEmpty::<i32>())\n        return 0\n    }\n}\n";

/// The block of `main` calling `callee`, with the places of its arguments and its destination.
fn call_in_main(body: &Body, callee: &str) -> (usize, Vec<Place>, Place) {
    body.blocks.iter().enumerate().find_map(|(bi, b)| match &b.term.as_ref()?.kind {
        TermKind::Call { callee: c, args, dest, .. } if c == callee => Some((bi, args.iter().map(|a| a.place().cloned().unwrap_or_else(|| Place::local(Local(0)))).collect(), dest.clone())),
        _ => None,
    }).expect("main calls the callee")
}

/// `body` with the destination of its `callee` call replaced.
fn with_dest(body: &Body, callee: &str, new_dest: &Place) -> Body {
    let mut b = body.clone();
    for blk in &mut b.blocks {
        if let Some(TermKind::Call { callee: c, dest, .. }) = blk.term.as_mut().map(|t| &mut t.kind) {
            if c == callee {
                *dest = new_dest.clone();
            }
        }
    }
    b
}

fn reloc_sums(callee: &str, result: BufResult, relocates: &[usize]) -> Summaries {
    Summaries {
        buf: BTreeMap::from([(callee.to_string(), result)]),
        effects: BTreeMap::from([(callee.to_string(), BufEffects { relocates: relocates.iter().copied().collect(), ..BufEffects::default() })]),
        ..Summaries::default()
    }
}

/// Transfer-contract tests: the summaries are synthetic (a state no one program produces, since ownership rejects an old alias across
/// loop iterations), the transfer is the production `Ctx::block`.
#[test]
fn a_call_that_relocates_its_argument_and_returns_a_new_instance_of_the_same_site_consumes_the_old_one() {
    let (tcx, bodies) = program_bodies(CALLS);
    let main = bodies.iter().find(|b| b.name == "main").unwrap();
    let (bi, args, dest) = call_in_main(main, "H.next");
    let (mut b2, ex) = with_bufs(main, &tcx, 2);
    // Only the call is under test: the statements before it in its block would redefine the state set up below.
    b2.blocks[bi].stmts.clear();
    let (a, recv) = (args[1].local, args[0].local);
    let (alias, other) = (ex[0], ex[1]);
    let key = BufKey::Site(TERM_SITE + bi as u32);
    let sums = reloc_sums("H.next", BufResult::FreshIn(0), &[1]);
    let state = || {
        let mut st = grow_state(&[]);
        st.f.insert(recv, Own::Dyn(Local(9)));
        st.pv.insert(recv, alt(Root::By(BTreeSet::new())));
        st.bufs.mark_born(key);
        set(&mut st, a, &[Store::Known(key)]);
        set(&mut st, alias, &[Store::Known(key)]);
        set(&mut st, other, &[Store::Known(BufKey::Site(7))]);
        st
    };
    // The destination is a new local, then the argument itself (`a = next(a)`).
    for (name, body, result) in [("fresh destination", b2.clone(), dest.local), ("dest == argument", with_dest(&b2, "H.next", &Place::local(a)), a)] {
        let cx = make_ctx(&body, &tcx, None, &sums);
        let mut st = state();
        cx.block(bi, &mut st, &mut |_, _| {});
        assert!(dead(&st, alias), "{name}: the other alias of the relocated instance is consumed");
        assert!(a == result || dead(&st, a), "{name}: the argument is consumed");
        assert!(!dead(&st, result), "{name}: the new instance is live");
        assert_eq!(st.bufs.fact(result), fact(&[Store::Known(key)]), "{name}: `Site(K)` names the new instance");
        assert!(!dead(&st, other), "{name}: an independent allocation stays live");
        assert!(!st.bufs.key_dead(&key), "{name}: the key is the new instance's");
        // The next execution of the site hands the first result back in (`previous = move fresh`), with its own alias.
        let mut again = st.clone();
        set(&mut again, a, &[Store::Known(key)]);
        again.bufs.set(alias, fact(&[Store::Known(key)]));
        cx.block(bi, &mut again, &mut |_, _| {});
        assert!(dead(&again, alias), "{name}: second execution: the alias of the instance handed in is consumed");
        assert!(!dead(&again, result) && !dead(&again, other), "{name}: second execution: the result and the independent buffer are live");
    }
}

#[test]
fn a_forwarded_result_is_the_argument_as_the_relocation_of_the_same_call_left_it() {
    let (tcx, bodies) = program_bodies(CALLS);
    let main = bodies.iter().find(|b| b.name == "main").unwrap();
    let (bi, args, dest) = call_in_main(main, "H.fwd");
    let (fwd, other) = (args[1].local, args[2].local);
    let mut main = main.clone();
    main.blocks[bi].stmts.clear();
    let main = &main;
    // A parameter's storage has no key a relocation marks dead: only the `consumed` flag of a name can tell it was relocated.
    let param = Store::Entry(1);
    let run_with = |relocates: &[usize]| {
        let sums = reloc_sums("H.fwd", BufResult::Forwarded(1), relocates);
        let cx = make_ctx(main, &tcx, None, &sums);
        let mut st = s();
        set(&mut st, fwd, &[param]);
        set(&mut st, other, &[param]);
        cx.block(bi, &mut st, &mut |_, _| {});
        st
    };
    // `fwd(a, c)` returns `a` and relocates `c`, which may be `a`'s storage: the result is the consumed storage.
    let st = run_with(&[2]);
    assert!(st.bufs.fact(dest.local).consumed && dead(&st, dest.local), "the result keeps the consumed state of its argument");
    assert_eq!(st.bufs.fact(dest.local).alts, BTreeSet::from([param]), "and its storage identity");
    // Contract check, not a Bork reproducer: no relocation, the result is as live as its argument.
    let st = run_with(&[]);
    assert!(!dead(&st, dest.local) && !dead(&st, fwd), "no relocation: live");
    assert_eq!(st.bufs.fact(dest.local), fact(&[param]), "the identity of the argument, no new `Site`");
    assert!(!st.bufs.is_born(&BufKey::Site(TERM_SITE + bi as u32)), "a forwarded result is never a new allocation");
}

// #481: the production summaries of the very programs tests/adaptive_storage_calls.rs executes (same files, `include_str!`).
const STORAGE_CALL_FIXTURES: &[(&str, &str)] = &[
    ("relocating_buf", include_str!("../../../tests/fixtures/adaptive_storage_calls/relocating_buf.bork")),
    ("relocating_segbuf", include_str!("../../../tests/fixtures/adaptive_storage_calls/relocating_segbuf.bork")),
    ("fresh_in_buf", include_str!("../../../tests/fixtures/adaptive_storage_calls/fresh_in_buf.bork")),
    ("fresh_in_segbuf", include_str!("../../../tests/fixtures/adaptive_storage_calls/fresh_in_segbuf.bork")),
    ("forwarded_buf", include_str!("../../../tests/fixtures/adaptive_storage_calls/forwarded_buf.bork")),
    ("forwarded_segbuf", include_str!("../../../tests/fixtures/adaptive_storage_calls/forwarded_segbuf.bork")),
    ("bound_buf", include_str!("../../../tests/fixtures/adaptive_storage_calls/bound_buf.bork")),
    ("bound_segbuf", include_str!("../../../tests/fixtures/adaptive_storage_calls/bound_segbuf.bork")),
];

// #485: FreshIn whose result already holds an active lease, closed block (`active`) and open block (`open`, the control).
const ACTIVE_FIXTURES: &[(&str, &str, bool)] = &[
    ("fresh_in_active_buf", include_str!("../../../tests/fixtures/adaptive_storage_calls/fresh_in_active_buf.bork"), false),
    ("fresh_in_active_segbuf", include_str!("../../../tests/fixtures/adaptive_storage_calls/fresh_in_active_segbuf.bork"), false),
    ("fresh_in_active_buf_open", include_str!("../../../tests/fixtures/adaptive_storage_calls/fresh_in_active_buf_open.bork"), true),
    ("fresh_in_active_segbuf_open", include_str!("../../../tests/fixtures/adaptive_storage_calls/fresh_in_active_segbuf_open.bork"), true),
];

fn body_named<'a>(bodies: &'a [Body], name: &str) -> &'a Body {
    let mut it = bodies.iter().filter(|b| b.name == name);
    let b = it.next().unwrap_or_else(|| panic!("no body {name}"));
    assert!(it.next().is_none(), "two bodies named {name}");
    b
}

/// Follows plain `Assign(x, Use(Move|Copy y))` / `Move` forwarding back to the origin local.
fn origin(body: &Body, mut l: Local) -> Local {
    // Bounded: a copy cycle (`a = b; b = a`) must not hang the test.
    'next: for _ in 0..=body.locals.len() {
        for st in body.blocks.iter().flat_map(|b| &b.stmts) {
            match &st.kind {
                StmtKind::Assign(d, Rvalue::Use(Operand::Move(src) | Operand::Copy(src))) | StmtKind::Move { dst: d, src }
                    if d.local == l && d.proj.is_empty() && src.proj.is_empty() => {
                    l = src.local;
                    continue 'next;
                }
                _ => {}
            }
        }
        break;
    }
    l
}

fn intrinsics(body: &Body) -> Vec<(IntrinsicOp, Option<Local>, Vec<Local>)> {
    body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|st| match &st.kind {
        StmtKind::Intrinsic { dst, op, args, .. } => {
            Some((*op, dst.as_ref().map(|d| origin(body, d.local)), args.iter().filter_map(|a| a.place().map(|p| origin(body, p.local))).collect()))
        }
        _ => None,
    }).collect()
}

#[test]
fn fresh_in_active_fixtures_have_a_fresh_in_summary_and_no_relocation() {
    for (name, src, _) in ACTIVE_FIXTURES {
        let (tcx, bodies) = program_bodies(src);
        let sums = Summaries::of(&bodies, &tcx);
        assert_eq!(named(&sums).get("H.built"), Some(&BufResult::FreshIn(0)), "{name}: built() is FreshIn(0), not Forwarded/Unknown");
        let built = sums.effects.get("H.built").unwrap_or_else(|| panic!("{name}: no effects for H.built"));
        assert!(built.relocates.is_empty(), "{name}: built relocates no argument: {built:?}");
        let put = sums.effects.get("H.put").unwrap_or_else(|| panic!("{name}: no effects for H.put"));
        assert!(put.relocates.is_empty(), "{name}: put relocates nothing: {put:?}");
        assert_eq!(put.fields, super::calls::FieldGrowth::NoGrowth, "{name}");
        assert!(!named(&sums).contains_key("H.regrow"), "{name}: no regrow helper");
    }
}

#[test]
fn fresh_in_active_fixtures_store_before_growing_and_return_the_grown_storage() {
    for (name, src, _) in ACTIVE_FIXTURES {
        let (tcx, bodies) = program_bodies(src);
        let built = body_named(&bodies, "H.built");
        let seg = name.contains("segbuf");
        let (first, grow) = if seg { (IntrinsicOp::SegGrow, IntrinsicOp::SegGrow) } else { (IntrinsicOp::BufAlloc, IntrinsicOp::BufGrow) };
        let ops = intrinsics(built);
        let kinds: Vec<_> = ops.iter().map(|o| o.0).filter(|o| matches!(o, IntrinsicOp::BufAlloc | IntrinsicOp::SlotStore | IntrinsicOp::BufGrow | IntrinsicOp::SegGrow)).collect();
        assert_eq!(kinds, vec![first, IntrinsicOp::SlotStore, grow], "{name}: allocate, store the Ref, THEN grow: {kinds:?}");
        let by = |op| ops.iter().filter(move |o| o.0 == op).collect::<Vec<_>>();
        let (alloc, store, grown) = if seg {
            let g = by(IntrinsicOp::SegGrow);
            (g[0], by(IntrinsicOp::SlotStore)[0], g[1])
        } else {
            (by(IntrinsicOp::BufAlloc)[0], by(IntrinsicOp::SlotStore)[0], by(IntrinsicOp::BufGrow)[0])
        };
        let storage = alloc.1.expect("the allocation has a destination");
        assert_eq!(store.2.first(), Some(&storage), "{name}: the Ref is stored into the storage that is grown next");
        assert_eq!(grown.2.first(), Some(&storage), "{name}: the growth consumes that same storage");
        assert_eq!(grown.1.map(|l| origin(built, l)), Some(origin(built, built.ret)), "{name}: the result of the last growth is what built returns");
        let put = body_named(&bodies, "H.put");
        assert!(intrinsics(put).iter().any(|o| o.0 == IntrinsicOp::SlotStore), "{name}: put overwrites a slot");
        let adap = |b: &Body| b.locals.iter().filter(|l| tcx.is_adap_ref(l.ty)).count();
        assert!(adap(built) >= 1 && adap(put) >= 1, "{name}: built and put hold an adaptive Ref local");
        assert_eq!(adap(body_named(&bodies, "main")), 0, "{name}: main holds no adaptive Ref local");
    }
}

fn ancestors(body: &Body, mut r: RegionId) -> Vec<RegionId> {
    let mut v = vec![r];
    while let Some(p) = body.regions[r.0 as usize].parent {
        v.push(p);
        r = p;
    }
    v
}

/// Regions of `main`'s calls in order: (callee, region at the call, flattened position).
fn main_calls(main: &Body) -> Vec<(String, RegionId, usize)> {
    let mut pos = 0;
    let mut v = Vec::new();
    for b in &main.blocks {
        pos += b.stmts.len();
        if let Some(Terminator { kind: TermKind::Call { callee, .. }, region, .. }) = &b.term {
            v.push((callee.clone(), *region, pos));
        }
        pos += 1;
    }
    v
}

#[test]
fn fresh_in_active_fixtures_close_the_node_region_before_the_overwrite() {
    for (name, src, open) in ACTIVE_FIXTURES {
        let (_, bodies) = program_bodies(src);
        let main = body_named(&bodies, "main");
        let calls = main_calls(main);
        let at = |callee: &str, nth: usize| calls.iter().filter(|c| c.0 == callee).nth(nth).unwrap_or_else(|| panic!("{name}: call {callee} #{nth}")).clone();
        let (built, put) = (at("H.built", 0), at("H.put", 0));
        let make_a = at("make", 0);
        assert!(make_a.2 < built.2 && built.2 < at("make", 1).2 && at("make", 1).2 < put.2, "{name}: make, built, make, put in order");
        assert_eq!(make_a.1, built.1, "{name}: built runs in the first node's block");
        // The block that owns node A: the innermost region of `make()` that does not also enclose `H.put`.
        let live_at_put = ancestors(main, put.1);
        let owner = ancestors(main, make_a.1).into_iter().find(|r| !live_at_put.contains(r));
        let exits_before_put = |r: RegionId| main.blocks.iter().scan(0, |pos, b| { let p = *pos; *pos += b.stmts.len() + 1; Some((p, b)) })
            .any(|(p, b)| b.stmts.iter().enumerate().any(|(i, s)| s.kind == StmtKind::RegionExit(r) && p + i < put.2));
        if *open {
            assert!(owner.is_none(), "{name}: A's region must still enclose H.put (open control): {owner:?}");
        } else {
            let r = owner.unwrap_or_else(|| panic!("{name}: A's region still encloses H.put"));
            assert!(exits_before_put(r), "{name}: RegionExit({r:?}) must precede H.put");
        }
    }
}

#[test]
fn raw_storage_fixtures_have_the_summaries_their_executables_rely_on() {
    for (name, src) in STORAGE_CALL_FIXTURES {
        let (tcx, bodies) = program_bodies(src);
        let sums = Summaries::of(&bodies, &tcx);
        let named = named(&sums);
        let fx = |f: &str| sums.effects.get(f).unwrap_or_else(|| panic!("{name}: no effects for {f}"));
        if name.starts_with("bound") {
            assert_eq!(fx("H.grow").fields, super::calls::FieldGrowth::Rebound, "{name}: H.grow settles the field's relocation");
            assert_eq!(fx("H.put").fields, super::calls::FieldGrowth::NoGrowth, "{name}");
            continue;
        }
        if !name.starts_with("fresh_in") {
            assert_eq!(named.get("H.fresh"), Some(&BufResult::FreshIn(0)), "{name}: fresh storage lives in the receiver's arena");
        }
        assert!(fx("H.regrow").relocates.contains(&1), "{name}: regrow(b) relocates its argument (index 1, receiver is 0): {:?}", fx("H.regrow"));
        if name.starts_with("forwarded") {
            assert_eq!(named.get("H.same"), Some(&BufResult::Forwarded(1)), "{name}: same(b) hands argument 1 back");
            assert!(fx("H.same").relocates.is_empty(), "{name}");
        } else {
            assert!(!named.contains_key("H.same"), "{name}: same is not part of this program");
        }
        if name.starts_with("fresh_in") {
            assert_eq!(named.get("H.built"), Some(&BufResult::FreshIn(0)), "{name}: built() creates and grows in the receiver's arena");
        }
    }
}

// #481: structural proof that the public fixtures reach the growth intrinsic through the helper, on the production executable MIR.
const PUBLIC_GROWTH_FIXTURES: &[(&str, &str, &str, &str)] = &[
    ("vec_grow_through_relocating_call", include_str!("../../../programs/build/adaptive_refs/vec_grow_through_relocating_call.bork"), "fill", "BufGrow"),
    ("vec_grow_through_new_buffer_call", include_str!("../../../programs/build/adaptive_refs/vec_grow_through_new_buffer_call.bork"), "fresh", "BufGrow"),
    ("vec_grow_through_forwarding_call", include_str!("../../../programs/build/adaptive_refs/vec_grow_through_forwarding_call.bork"), "pass", "BufGrow"),
    ("segvec_grow_through_relocating_call", include_str!("../../../programs/build/adaptive_refs/segvec_grow_through_relocating_call.bork"), "fill", "SegGrow"),
    ("segvec_grow_through_new_buffer_call", include_str!("../../../programs/build/adaptive_refs/segvec_grow_through_new_buffer_call.bork"), "fresh", "SegGrow"),
    ("segvec_grow_through_forwarding_call", include_str!("../../../programs/build/adaptive_refs/segvec_grow_through_forwarding_call.bork"), "pass", "SegGrow"),
];

fn callees(body: &Body) -> Vec<String> {
    body.blocks.iter().filter_map(|b| b.term.as_ref()).filter_map(|t| match &t.kind {
        TermKind::Call { callee, .. } => Some(callee.clone()),
        _ => None,
    }).collect()
}

#[test]
fn public_growth_fixtures_reach_the_grow_intrinsic_through_their_helper() {
    for (name, src, helper, intrinsic) in PUBLIC_GROWTH_FIXTURES {
        let (tcx, bodies) = program_bodies(src);
        let by_name: BTreeMap<&str, &Body> = bodies.iter().map(|b| (b.name.as_str(), b)).collect();
        let main = by_name.get("main").unwrap_or_else(|| panic!("{name}: no main"));
        assert!(callees(main).iter().any(|c| c == helper), "{name}: main must call `{helper}`: {:?}", callees(main));
        // The helper (or, for `new_buffer`/`forwarding`, main's own pushes after it) must end in the grow intrinsic of THIS container type.
        let mut reach = BTreeSet::new();
        let mut work: Vec<String> = callees(main);
        while let Some(c) = work.pop() {
            if reach.insert(c.clone()) {
                if let Some(b) = by_name.get(c.as_str()) {
                    work.extend(callees(b));
                }
            }
        }
        let grow_owner = if *intrinsic == "BufGrow" { "Vec.reserveExact" } else { "SegVec.grow" };
        assert!(reach.iter().any(|c| c.starts_with(grow_owner)), "{name}: main must reach `{grow_owner}`: {reach:?}");
        let grows = by_name.iter().filter(|(n, _)| n.starts_with(grow_owner)).any(|(_, b)| {
            b.blocks.iter().flat_map(|bb| bb.stmts.iter()).any(|s| format!("{s:?}").contains(intrinsic))
        });
        assert!(grows, "{name}: `{grow_owner}` must contain the {intrinsic} intrinsic");
        let _ = &tcx;
    }
}
/// #481 classification: on the public path the container object itself is moved or copied (a class value); no raw `Buf` is returned by a
/// call, so the public fixtures are NOT evidence of raw `FreshIn`/`Forwarded` (the internal fixtures are). Pinned so a lowering change is noticed.
#[test]
fn public_growth_fixtures_move_the_container_object_not_a_raw_buffer() {
    for (name, src, helper, _) in PUBLIC_GROWTH_FIXTURES {
        let (tcx, bodies) = program_bodies(src);
        assert!(Summaries::of(&bodies, &tcx).buf.is_empty(), "{name}: a public fixture unexpectedly returns a raw buffer");
        if *helper == "pass" {
            let b = bodies.iter().find(|b| b.name == "pass").unwrap();
            assert!(callees(b).is_empty(), "{name}: `return move v` must lower without a call (no assignFrom copy)");
            let moved = b.blocks.iter().flat_map(|bb| bb.stmts.iter()).any(|s| matches!(&s.kind, StmtKind::Assign(d, Rvalue::Use(Operand::Move(_))) if d.local == Local(0)));
            assert!(moved, "{name}: the result must be a plain Move of the parameter");
        }
    }
}

/// #481 effect propagation: a wrapper that only calls a growing helper must itself be summarised as relocating its argument
/// (the fixture source plus one wrapper, called from `main` on a storage of its own).
#[test]
fn a_wrapper_of_a_growing_helper_relocates_the_same_argument() {
    for (name, src) in STORAGE_CALL_FIXTURES.iter().filter(|(n, _)| n.starts_with("relocating")) {
        let ty = if name.ends_with("segbuf") { "SegBuf<Ref<Node>>" } else { "Buf<Ref<Node>>" };
        let src = src
            .replacen("    unsafe fun put(", &format!("    unsafe fun twice(b: {ty}) {{\n        val g = this.regrow(b)\n    }}\n    unsafe fun put("), 1)
            .replacen("            val before", "            val x = h.fresh()\n            h.twice(x)\n            val before", 1);
        let (tcx, bodies) = program_bodies(&src);
        let sums = Summaries::of(&bodies, &tcx);
        let fx = sums.effects.get("H.twice").unwrap_or_else(|| panic!("{name}: no effects for the wrapper"));
        assert!(fx.relocates.contains(&1), "{name}: wrapper must relocate argument 1: {fx:?}");
    }
}

/// #591: a handle read from a buffer, and a view of one, depend on the observation the buffer was reached under.
#[test]
fn an_element_depends_on_the_observation_its_buffer_was_reached_under() {
    let program = |read: &str| {
        format!(
            "class Node {{ id: i32 }}\nclass Hold {{ v: Buf<ArenaRef<Node>> }}\nunsafe fun hold(): ArenaRef<Hold> {{ return Hold(bufEmpty::<ArenaRef<Node>>()) }}\n\
             fun main(): i32 {{\n    unsafe {{\n        val m = hold()\n        var q: ArenaRef<Node> = None\n        if val x = m {{\n            val b = x.v\n            {read}\n        }}\n        return 0\n    }}\n}}\n"
        )
    };
    for read in ["val t: ArenaRef<Node> = slotLoad(&b, 0)\n            q = t", "val t: ArenaRef<Node> = slotTake(&b, 0)\n            q = t", "val c = b\n            val t: ArenaRef<Node> = slotLoad(&c, 0)\n            q = t"] {
        let (tcx, mut bodies) = program_bodies(&program(read));
        let i = bodies.iter().position(|b| b.name == "main").unwrap();
        let find = |bodies: &[Body]| crate::mir::safepoint::verify_executable_with(&bodies[i], &tcx, &Summaries::of(bodies, &tcx)).into_iter().map(|e| e.message).collect::<Vec<_>>();
        let plain = find(&bodies);
        assert!(!plain.iter().any(|m| m.contains("after observation")), "{read}: {plain:?}");
        let block = bodies[i].blocks.iter_mut().find(|b| b.stmts.iter().any(|s| matches!(s.kind, StmtKind::ObservationRegister { .. }))).unwrap();
        let obs = block.stmts.iter().find_map(|s| if let StmtKind::ObservationRegister { obs, .. } = s.kind { Some(obs) } else { None }).unwrap();
        let store = bodies[i].blocks.iter().enumerate().find_map(|(n, b)| b.stmts.iter().position(|s| s.region != RegionId(0) && matches!(s.kind, StmtKind::Ref(RefOp::Store { .. }))).map(|j| (n, j))).unwrap();
        // Before the clone that the store takes.
        let release = Statement { kind: StmtKind::ObservationRelease(obs), debug: None, ..bodies[i].blocks[store.0].stmts[store.1].clone() };
        bodies[i].blocks[store.0].stmts.insert(store.1 - 1, release);
        let ended = find(&bodies);
        assert!(ended.iter().any(|m| m.contains("is read after observation")), "{read}: {ended:?}");
        // The operations themselves, a view (`&v[i]`) as well: it cannot be written for a `Vec` in an observed object.
        let named = |n: &str| Local(bodies[i].locals.iter().position(|l| l.name.as_deref() == Some(n)).unwrap() as u32);
        let (b, t, gone) = (named("b"), named("t"), End::Gone(Local(90)));
        let sums = Summaries::default();
        let cx = make_ctx(&bodies[i], &tcx, None, &sums);
        for op in [IntrinsicOp::SlotLoad, IntrinsicOp::SlotTake, IntrinsicOp::SlotView, IntrinsicOp::SlotViewRw] {
            let view = matches!(op, IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw).then(|| Operand::Copy(Place::local(named("m"))));
            let args = view.into_iter().chain([Operand::Copy(Place::local(b)), Operand::Const(Const::Int(0))]).collect();
            let mut st = s();
            st.carrier.insert(b, BTreeSet::from([gone]));
            run(&cx, &mut st, &stmt_of(StmtKind::Intrinsic { dst: Some(Place::local(t)), op, args, arena: None }), 0);
            assert!(st.carrier[&t].contains(&gone), "{op:?}");
        }
    }
}

/// #591: an object a closure hands back may be one it captured.
#[test]
fn an_object_from_a_closure_depends_on_what_the_closure_does() {
    let (tcx, bodies) = program_bodies("class Node { id: i32 }\nfun main(): i32 {\n    val f = { -> Node(3) }\n    val o = f()\n    return o.id\n}\n");
    let mut body = bodies.iter().find(|b| b.name == "main").unwrap().clone();
    let bi = body.blocks.iter().position(|b| matches!(&b.term, Some(Terminator { kind: TermKind::CallClosure { .. }, .. }))).unwrap();
    body.blocks[bi].stmts.clear();
    let Some(TermKind::CallClosure { callee, dest, .. }) = body.blocks[bi].term.as_ref().map(|t| t.kind.clone()) else { unreachable!() };
    let sums = Summaries::default();
    let cx = make_ctx(&body, &tcx, None, &sums);
    let (mut st, pin) = (s(), End::Pin(Local(90)));
    st.carrier.insert(callee.place().unwrap().local, BTreeSet::from([pin]));
    cx.block_body(bi, &mut st, &mut |_, _| {});
    assert!(st.carrier[&dest.local].contains(&pin), "{:?}", st.carrier[&dest.local]);
}
