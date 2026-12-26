//! M4 of #555, the second line of defence: what the verifier says of an `FnOnce` that is taken out of a container or bound by a `Match`, without a word from the type
//! checker or sema. Every forbidden operation has a twin that differs in that operation alone and passes, so the operation is what is refused.

use super::*;
use crate::hir::CaptureMode;
use crate::ty::ClosureKind;

/// The locals: `_0` the result; `_1: K` with an `FnOnce` and a number; `_3: FnOnce` that the body owns; `_4: FnOnce`; `_5: i32`; `_6: &FnOnce`; `_7: E` with an `FnOnce` in its first
/// variant; `_8: FnOnce?`; `_9: Buf<FnOnce>`; `_10: H` with a `K`; `_11: &K`; `_12: [FnOnce; 2]`; `_13: K`; `_14: FnOnce` temporary; `_15: &FnOnce` that is there; `_16: (FnOnce) -> i32`; `_17` an arena.
fn once_env() -> (Env, Vec<LocalDecl>, std::collections::HashMap<String, Vec<TyId>>) {
    // The names of the prelude's types come with it.
    let source = "class K { o: i32 }\nclass H { k: K }\nenum E {\n    A(f: i32),\n    B,\n}\nfun f(k: K, h: H, e: E, o: i32?) {}\nfun main() {\n    var v = Vec::<i32>()\n    v.push(1)\n}\n";
    let mut tcx = crate::frontend::check(source).tcx;
    let def = |t: &TyCtx, name: &str| t.def_named(name).unwrap_or_else(|| panic!("no {name}"));
    let (int, unit, boolean) = (tcx.prim_id(Prim::I32), tcx.prim_id(Prim::Unit), tcx.prim_id(Prim::Bool));
    let handle = tcx.arena_ref(int);
    let once = tcx.func_of(ClosureKind::FnOnce, vec![], int);
    let (k, h, e) = (def(&tcx, "K"), def(&tcx, "H"), def(&tcx, "E"));
    let (k, h, e) = (tcx.class(k, vec![]), tcx.class(h, vec![]), tcx.enum_ty(e, vec![]));
    let (view, view_k, optional) = (tcx.ref_to(once), tcx.ref_to(k), tcx.nullable(once).unwrap());
    let (buf, array, takes) = (tcx.buf_of(once), tcx.array(once, 2), tcx.func_of(ClosureKind::Fn, vec![once], int));
    use LocalKind::{Arg, Hidden, Return, Temp, Val};
    let locals = vec![
        local(int, Return), local(k, Arg), local(unit, Hidden(HiddenKind::RegionArena)), local(once, Arg), local(once, Val), local(int, Temp), local(view, Val), local(e, Arg),
        local(optional, Arg), local(buf, Arg), local(h, Arg), local(view_k, Arg), local(array, Arg), local(k, Temp), local(once, Temp), local(view, Arg), local(takes, Arg), local(int, Temp),
    ];
    let classes = [("K", vec![once, int]), ("H", vec![k]), ("E@0", vec![once, int]), ("E@1", vec![])].map(|(n, f)| (n.to_string(), f)).into();
    (Env { tcx, int, unit, handle, boolean }, locals, classes)
}

fn at(l: u32, proj: Vec<Proj>) -> Place {
    Place { local: Local(l), proj }
}
/// `_1.0`, the `FnOnce` of the object.
fn field() -> Place {
    at(1, vec![Proj::Field(0)])
}
fn payload() -> Place {
    at(7, vec![Proj::Variant(0), Proj::Field(0)])
}
fn copy(p: Place) -> Operand {
    Operand::Copy(p)
}
fn take(p: Place) -> Operand {
    Operand::Move(p)
}
fn set(dst: Place, op: Operand) -> StmtKind {
    StmtKind::Assign(dst, Rvalue::Use(op))
}
fn number(n: i64) -> Operand {
    Operand::Const(Const::Int(n))
}
fn call(callee: Operand, args: Vec<Operand>, next: u32) -> TermKind {
    TermKind::CallClosure { callee, args, hidden: vec![], dest: p(5), target: Some(BlockId(next)) }
}
fn direct(args: Vec<Operand>) -> TermKind {
    TermKind::Call { callee: "g".into(), args, hidden: vec![], dest: p(5), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }
}
fn arm(pat: MirPat, bindings: Vec<(u32, Place)>, target: u32) -> MirArm {
    MirArm { pat, bindings: bindings.into_iter().map(|(l, p)| (Local(l), p)).collect(), target: BlockId(target) }
}
fn matching(scrutinee: Place, arms: Vec<MirArm>) -> TermKind {
    TermKind::Match { scrutinee, arms }
}

/// What the verifier says of these blocks. The result is set on entry and the region is open, so nothing else is wrong with them.
fn said(blocks: Vec<(Vec<StmtKind>, TermKind)>) -> Vec<String> {
    let (e, locals, classes) = once_env();
    let mut b = body(&e, vec![], TermKind::Return);
    (b.locals, b.classes) = (locals, std::rc::Rc::new(classes));
    let last = blocks.len() - 1;
    b.blocks = blocks
        .into_iter()
        .enumerate()
        .map(|(i, (mut stmts, t))| {
            if i == 0 {
                stmts.splice(0..0, [StmtKind::RegionEnter(RegionId(0)), set(p(0), number(0))]);
            }
            if i == last {
                stmts.push(StmtKind::RegionExit(RegionId(0)));
            }
            Block { stmts: stmts.into_iter().map(stmt).collect(), term: term(t) }
        })
        .collect();
    messages(&e, &b)
}
fn one(stmts: Vec<StmtKind>) -> Vec<String> {
    said(vec![(stmts, TermKind::Return)])
}
/// A terminator with one successor.
fn ending(t: TermKind) -> Vec<String> {
    said(vec![(vec![], t), (vec![], TermKind::Return)])
}

const OUT: &str = "FnOnce: an owned FnOnce is taken out of a projection";
const VIEW: &str = "FnOnce: a view of an FnOnce becomes an owner";
const GONE: &str = "_3 is read after it was moved";

#[track_caller]
fn pair(what: &str, bad: Vec<String>, needle: &str, twin: Vec<String>) {
    assert!(bad.iter().any(|m| m.contains(needle)), "{what}: expected `{needle}` in {bad:#?}");
    assert_eq!(twin, Vec::<String>::new(), "{what}: the twin");
}

#[test]
fn no_operand_takes_an_fnonce_out_of_a_projection() {
    let own = || one(vec![set(p(4), take(p(3)))]);
    pair("copy", one(vec![set(p(4), copy(field()))]), OUT, own());
    pair("move", one(vec![set(p(4), take(field()))]), OUT, own());
    pair("reborrow", one(vec![set(p(4), Operand::Reborrow(field()))]), OUT, one(vec![set(p(5), Operand::Reborrow(at(1, vec![Proj::Field(1)])))]));
    pair("return", said(vec![(vec![set(p(4), copy(field()))], TermKind::Return)]), OUT, own());
    let moved = |src| one(vec![StmtKind::Move { dst: p(4), src }]);
    pair("move statement", moved(field()), OUT, moved(p(3)));
}

#[test]
fn the_type_at_the_end_of_the_projection_decides() {
    use Proj::{Deref, Field, Index, Some, Variant};
    for (what, l, proj) in [
        ("field", 1, vec![Field(0)]),
        ("field of a field", 10, vec![Field(0), Field(0)]),
        ("field behind a borrow", 11, vec![Deref, Field(0)]),
        ("payload", 7, vec![Variant(0), Field(0)]),
        ("optional", 8, vec![Some]),
        ("element", 12, vec![Index(Box::new(number(0)))]),
    ] {
        for op in [copy as fn(Place) -> Operand, take] {
            let bad = one(vec![set(p(4), op(at(l, proj.clone())))]);
            assert!(bad.iter().any(|m| m.contains(OUT)), "{what}: {bad:#?}");
        }
    }
    // The number beside it, and the object around it.
    assert_eq!(one(vec![set(p(5), copy(at(1, vec![Field(1)])))]), Vec::<String>::new());
    assert_eq!(one(vec![set(p(5), copy(at(10, vec![Field(0), Field(1)])))]), Vec::<String>::new());
    assert_eq!(one(vec![set(p(5), copy(at(7, vec![Variant(0), Field(1)])))]), Vec::<String>::new());
    assert_eq!(one(vec![set(p(13), copy(at(10, vec![Field(0)])))]), Vec::<String>::new());
    // A place without a known type gives no `FnOnce` either.
    has(&one(vec![set(p(4), copy(at(1, vec![Field(9)])))]), "a value of an unknown type flows into");
}

#[test]
fn a_read_is_judged_by_its_statement() {
    let current = ArenaTarget::Current;
    let copied = |src| StmtKind::CopyInto { dst: p(4), src, arena: current.clone() };
    pair("CopyInto", one(vec![copied(field())]), OUT, one(vec![set(p(14), take(p(3))), copied(p(14))]));
    let promoted = |src| StmtKind::Promote { dst: p(4), src, arena: current.clone() };
    pair("Promote", one(vec![promoted(field())]), OUT, one(vec![set(p(14), take(p(3))), promoted(p(14))]));
    // A bare source is used up by both.
    has(&one(vec![set(p(14), take(p(3))), promoted(p(14)), promoted(p(14))]), "_14 is read after it was moved");
    has(&one(vec![promoted(p(3))]), "FnOnce: Promote copies bare FnOnce local `_3` without moving it");
    // The registration of a drop looks at its place and takes nothing out.
    let registered = |place| one(vec![StmtKind::RegisterDrop { arena: current.clone(), place, glue: DropGlue::Enum("E".into()) }]);
    assert_eq!((registered(field()), registered(p(7))), (vec![], vec![]));
    // A borrow looks at it. One that makes an owner does not.
    let borrow = |dst, src| StmtKind::Borrow { dst: p(dst), src, rw: false };
    pair("Borrow of a field", one(vec![borrow(4, field())]), VIEW, one(vec![borrow(6, field())]));
    pair("Borrow of a local", one(vec![borrow(4, p(3))]), VIEW, one(vec![borrow(6, p(3)), set(p(4), take(p(3)))]));
}

#[test]
fn a_projection_may_be_written() {
    let made = |dst: u32| vec![StmtKind::Alloc { dst: p(dst), kind: AllocKind::Object { class: "K".into() }, arena: ArenaTarget::Current }, set(at(dst, vec![Proj::Field(0)]), take(p(3))), set(at(dst, vec![Proj::Field(1)]), number(4))];
    assert_eq!(one(made(13)), Vec::<String>::new());
    assert_eq!(one(vec![set(field(), take(p(3)))]), Vec::<String>::new());
}

#[test]
fn no_call_and_no_closure_takes_an_fnonce_out_of_a_projection() {
    for op in [copy as fn(Place) -> Operand, take] {
        pair("callee", ending(call(op(field()), vec![], 1)), OUT, ending(call(take(p(3)), vec![], 1)));
        pair("argument of a value call", ending(call(copy(p(16)), vec![op(field())], 1)), OUT, ending(call(copy(p(16)), vec![take(p(3))], 1)));
        pair("argument", ending(direct(vec![op(field())])), OUT, ending(direct(vec![take(p(3))])));
        let lent = |capture| {
            one(vec![StmtKind::Assign(p(4), Rvalue::Closure { function: "c".into(), captures: vec![capture], modes: vec![CaptureMode::InPlace], owned_refs: vec![false], arena: ArenaTarget::Current })])
        };
        pair("capture", lent(op(field())), OUT, lent(take(p(3))));
        let current = || Some(ArenaTarget::Current);
        let stored = |v| {
            one(vec![
                StmtKind::Intrinsic { dst: Some(p(17)), op: IntrinsicOp::ArenaOf, args: vec![], arena: current() },
                StmtKind::Intrinsic { dst: Some(p(9)), op: IntrinsicOp::BufAlloc, args: vec![copy(p(17)), number(1)], arena: None },
                StmtKind::Intrinsic { dst: None, op: IntrinsicOp::SlotStore, args: vec![copy(p(9)), number(0), v], arena: current() },
            ])
        };
        pair("SlotStore", stored(op(field())), OUT, stored(take(p(3))));
    }
}

#[test]
fn a_slot_gives_no_owned_fnonce() {
    let read = |op, dst| {
        let args = if matches!(op, IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw) { vec![copy(p(1)), copy(p(9)), number(0)] } else { vec![copy(p(9)), number(0)] };
        one(vec![StmtKind::Intrinsic { dst: Some(p(dst)), op, args, arena: None }])
    };
    for op in [IntrinsicOp::SlotLoad, IntrinsicOp::SlotTake, IntrinsicOp::SlotView, IntrinsicOp::SlotViewRw] {
        pair("slot", read(op, 4), "FnOnce: an owned FnOnce is taken out of a slot", read(IntrinsicOp::SlotView, 6));
    }
}

#[test]
fn a_view_never_becomes_an_owner() {
    pair("assignment", one(vec![set(p(4), copy(p(15)))]), VIEW, one(vec![set(p(6), copy(p(15)))]));
    pair("callee", ending(call(copy(p(15)), vec![], 1)), VIEW, ending(call(take(p(3)), vec![], 1)));
    pair("argument", ending(call(copy(p(16)), vec![copy(p(15))], 1)), VIEW, ending(call(copy(p(16)), vec![take(p(3))], 1)));
    let bound = |from: u32, to| ending(matching(p(from), vec![arm(MirPat::Bind, vec![(to, p(from))], 1)]));
    pair("pattern", bound(15, 4), VIEW, bound(15, 6));
}

// The whole value in a pattern (INV-M4-9 to 12).

fn bind(l: u32, from: Place, target: u32) -> MirArm {
    arm(MirPat::Bind, vec![(l, from)], target)
}

#[test]
fn a_payload_is_bound_as_a_view_only() {
    let pat = || MirPat::Variant { enum_name: "E".into(), index: 0, fields: vec![MirPat::Bind, MirPat::Wildcard] };
    let bound = |l| ending(matching(p(7), vec![arm(pat(), vec![(l, payload())], 1), arm(MirPat::Wildcard, vec![], 1)]));
    pair("payload", bound(4), OUT, bound(6));
    let optional = |l| ending(matching(p(8), vec![arm(MirPat::Some(Box::new(MirPat::Bind)), vec![(l, at(8, vec![Proj::Some]))], 1), arm(MirPat::None, vec![], 1)]));
    pair("optional", optional(4), OUT, optional(6));
    pair("field", ending(matching(field(), vec![bind(4, field(), 1)])), OUT, ending(matching(field(), vec![bind(6, field(), 1)])));
}

#[test]
fn a_whole_value_is_moved_into_its_arm() {
    let g = || call(take(p(4)), vec![], 2);
    let end = || (vec![], TermKind::Return);
    // `match _3 { bind _4 }` and one call of `_4`.
    let once = said(vec![(vec![], matching(p(3), vec![bind(4, p(3), 1)])), (vec![], g()), end()]);
    pair("called twice in the arm", said(vec![(vec![], matching(p(3), vec![bind(4, p(3), 1)])), (vec![], g()), (vec![], call(take(p(4)), vec![], 3)), end()]), "_4 is read after it was moved", once.clone());
    // The source after the pattern, in the arm that has it.
    pair("source in its arm", said(vec![(vec![], matching(p(3), vec![bind(4, p(3), 1)])), (vec![], call(take(p(3)), vec![], 2)), end()]), GONE, once.clone());
    // The same value bound again.
    pair("bound twice", said(vec![(vec![], matching(p(3), vec![bind(4, p(3), 1)])), (vec![], matching(p(3), vec![bind(14, p(3), 2)])), end()]), GONE, once.clone());
    let two = arm(MirPat::Bind, vec![(4, p(3)), (14, p(3))], 1);
    pair("two owners in one arm", said(vec![(vec![], matching(p(3), vec![two])), end()]), "FnOnce: one arm binds `_3` more than once", once);
}

#[test]
fn a_binding_moves_its_source_on_its_own_edge() {
    let end = || (vec![], TermKind::Return);
    let goto = |b| TermKind::Goto(BlockId(b));
    let head = || (vec![], matching(p(3), vec![bind(4, p(3), 1), arm(MirPat::Wildcard, vec![], 2)]));
    // bb1 has the value as `_4`, bb2 has it as `_3`; after the join bb3 it may be gone.
    let disjoint = said(vec![head(), (vec![set(p(14), take(p(4)))], goto(3)), (vec![set(p(14), take(p(3)))], goto(3)), end()]);
    let joined = said(vec![head(), (vec![set(p(14), take(p(4)))], goto(3)), (vec![], goto(3)), (vec![set(p(14), take(p(3)))], TermKind::Return)]);
    pair("after the join", joined, GONE, disjoint);
}

#[test]
fn a_binding_in_a_loop_needs_a_new_value_each_time() {
    // bb0 -> bb1 { match _4 { bind _14 } } -> bb2 -> bb1 or bb3
    let looped = |fresh: bool| {
        let again = TermKind::Switch { value: copy(p(5)), cases: vec![(1, BlockId(1))], otherwise: BlockId(3) };
        let made = Rvalue::Closure { function: "c".into(), captures: vec![], modes: vec![], owned_refs: vec![], arena: ArenaTarget::Current };
        let value = if fresh { vec![StmtKind::Assign(p(4), made)] } else { vec![] };
        said(vec![
            (vec![set(p(5), number(0)), set(p(4), take(p(3)))], TermKind::Goto(BlockId(1))),
            (value, matching(p(4), vec![bind(14, p(4), 2)])),
            (vec![], again),
            (vec![], TermKind::Return),
        ])
    };
    pair("loop", looped(false), "_4 is read after it was moved", looped(true));
}

#[test]
fn a_view_leaves_its_source_alone() {
    let viewed = |t: TermKind| said(vec![(vec![], matching(p(3), vec![bind(6, p(3), 1)])), (vec![], t), (vec![], TermKind::Return)]);
    pair("called through the view", viewed(call(copy(p(6)), vec![], 2)), VIEW, viewed(call(take(p(3)), vec![], 2)));
}

/// End to end, the rule of the type checker turned off: every program of `tests/fixtures/fnonce_fields` is checked, specialised and built, and it is the verifier that
/// refuses it, for the `FnOnce` that leaves its container. A program that stops earlier, or for another reason, proves nothing and fails here.
#[test]
fn without_the_rule_of_the_type_checker_the_verifier_refuses_every_program() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fnonce_fields");
    let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()).collect();
    files.sort();
    let mut routes = std::collections::BTreeSet::new();
    for file in &files {
        let name = file.file_stem().unwrap().to_str().unwrap();
        crate::hir::takes::OFF.set(true);
        let mut checked = crate::frontend::check(&std::fs::read_to_string(file).unwrap());
        assert!(checked.is_ok(), "{name}: check: {:?}", checked.diagnostics);
        let mono = crate::mono::monomorphize(checked.hir.as_ref().unwrap(), &mut checked.tcx, checked.report.as_ref().unwrap()).unwrap_or_else(|e| panic!("{name}: mono: {e:?}"));
        let bodies: Vec<Body> = crate::mir::build::build_function_results(&mono, &checked.tcx).unwrap().into_iter().map(|b| b.unwrap_or_else(|e| panic!("{name}: build: {e:?}"))).collect();
        let sums = crate::mir::Summaries::of(bodies.iter(), &checked.tcx);
        let said: Vec<String> = bodies.iter().flat_map(|b| verify_with(b, &checked.tcx, &sums)).map(|e| e.message).collect();
        assert!(said.iter().any(|m| m.starts_with(OUT)), "{name}: {said:#?}");
        routes.insert(name.split('_').next().unwrap().to_string());
    }
    assert_eq!((files.len(), routes.into_iter().collect::<Vec<_>>().join(" ")), (83, "k555 w1 w2 w3 w4 w5 w6 w7 w8".to_string()));
}

/// Each operand that is a projection is typed once for the rule, in as many steps as the projection has, and each edge into an arm of a `Match` is looked at once for each visit of its block.
#[test]
fn the_rule_takes_linear_work() {
    let work = |blocks: Vec<(Vec<StmtKind>, TermKind)>| {
        crate::mir::reset_work();
        assert_eq!(said(blocks), Vec::<String>::new());
        let w = crate::mir::work();
        (w.fnonce_projections, w.fnonce_proj_steps, w.match_edges)
    };
    let number_of = |deep: usize| copy(at(11, (0..deep).map(|_| Proj::Deref).chain([Proj::Field(1)]).collect()));
    for n in [100, 1000, 10_000] {
        assert_eq!(work(vec![((0..n).map(|_| set(p(5), copy(p(0)))).collect(), TermKind::Return)]), (0, 0, 0), "locals, {n}");
        assert_eq!(work(vec![((0..n).map(|_| set(p(5), number_of(1))).collect(), TermKind::Return)]), (n, 2 * n, 0), "operands, {n}");
        assert_eq!(work(vec![(vec![set(p(5), number_of(n - 1))], TermKind::Return)]), (1, n, 0), "one projection of {n} steps");
        let arms = (0..n).map(|i| arm(MirPat::Lit(crate::ast::PatLit::Int(i as i64)), vec![], 1)).chain([arm(MirPat::Wildcard, vec![], 1)]).collect();
        assert_eq!(work(vec![(vec![], matching(p(0), arms)), (vec![], TermKind::Return)]), (0, 0, n + 1), "arms, {n}");
    }
}

// What a `Match` binds is there in its arm, and only there (review of #563). It is a fact of the edge, as the move of the source is.

const UNSET: &str = "_4 is read before it was assigned on every path";

fn goto(b: u32) -> TermKind {
    TermKind::Goto(BlockId(b))
}
/// `_4` is used up.
fn used() -> Vec<StmtKind> {
    vec![set(p(14), take(p(4)))]
}
/// A closure of its own for `_l`.
fn made(l: u32) -> StmtKind {
    StmtKind::Assign(p(l), Rvalue::Closure { function: "c".into(), captures: vec![], modes: vec![], owned_refs: vec![], arena: ArenaTarget::Current })
}
fn other(target: u32) -> MirArm {
    arm(MirPat::Wildcard, vec![], target)
}

#[test]
fn a_binding_is_assigned_in_its_own_arm_only() {
    let of = |first: Vec<StmtKind>, second: Vec<StmtKind>| said(vec![(vec![], matching(p(3), vec![bind(4, p(3), 1), other(2)])), (first, goto(3)), (second, goto(3)), (vec![], TermKind::Return)]);
    pair("read in the other arm", of(vec![], used()), UNSET, of(used(), vec![]));
    // So is any other value, and a view.
    let number_of = |first: Vec<StmtKind>, second: Vec<StmtKind>| {
        let pat = MirPat::Variant { enum_name: "E".into(), index: 0, fields: vec![MirPat::Wildcard, MirPat::Bind] };
        said(vec![(vec![], matching(p(7), vec![arm(pat, vec![(5, at(7, vec![Proj::Variant(0), Proj::Field(1)]))], 1), other(2)])), (first, goto(3)), (second, goto(3)), (vec![], TermKind::Return)])
    };
    let read = || vec![set(p(0), copy(p(5)))];
    pair("a number", number_of(vec![], read()), "_5 is read before it was assigned on every path", number_of(read(), vec![]));
    let view_of = |first: Vec<StmtKind>, second: Vec<StmtKind>| said(vec![(vec![], matching(p(3), vec![bind(6, p(3), 1), other(2)])), (first, goto(3)), (second, goto(3)), (vec![set(p(4), take(p(3)))], TermKind::Return)]);
    let looked = || vec![set(p(15), copy(p(6)))];
    // The view does not use the source up: it is moved after the join, whichever arm was taken.
    pair("a view", view_of(vec![], looked()), "_6 is read before it was assigned on every path", view_of(looked(), vec![]));
}

#[test]
fn a_moved_local_comes_back_only_in_the_arm_that_binds_it() {
    let of = |first: Vec<StmtKind>, second: Vec<StmtKind>| {
        let gone = vec![made(4), set(p(14), take(p(4)))];
        said(vec![(gone, matching(p(3), vec![bind(4, p(3), 1), other(2)])), (first, goto(3)), (second, goto(3)), (vec![], TermKind::Return)])
    };
    pair("moved before the match", of(vec![], used()), "_4 is read after it was moved", of(used(), vec![]));
}

#[test]
fn a_binding_reaches_a_join_from_every_arm_or_not_at_all() {
    let of = |second: MirArm| said(vec![(vec![], matching(p(3), vec![bind(4, p(3), 1), second])), (vec![], goto(3)), (vec![], goto(3)), (used(), TermKind::Return)]);
    pair("bound in one arm", of(other(2)), UNSET, of(bind(4, p(3), 2)));
    // The same with one block for both arms: each edge brings its own state.
    let shared = |second: MirArm, then: Vec<StmtKind>| said(vec![(vec![], matching(p(3), vec![bind(4, p(3), 1), second])), (then, TermKind::Return)]);
    pair("one block, bound by one", shared(other(1), used()), UNSET, shared(bind(4, p(3), 1), used()));
    pair("one block, moved by one", shared(other(1), vec![set(p(14), take(p(3)))]), GONE, shared(other(1), vec![]));
    let twice = |arms: Vec<MirArm>, then: Vec<StmtKind>| said(vec![(vec![], matching(p(3), arms)), (then, TermKind::Return)]);
    pair("one block, three arms", twice(vec![bind(4, p(3), 1), bind(4, p(3), 1), other(1)], used()), UNSET, twice(vec![bind(4, p(3), 1), bind(4, p(3), 1), bind(4, p(3), 1)], used()));
}

#[test]
fn a_binding_in_a_loop_is_assigned_each_time_round() {
    // bb1 matches `_3` and binds `_4`, bb2 uses it up and goes round again, the other arm is the only way out, to bb3.
    let of = |first: Vec<StmtKind>, fresh: bool, out: Vec<StmtKind>| {
        let value = if fresh { vec![made(3)] } else { vec![] };
        said(vec![(first, goto(1)), (value, matching(p(3), vec![bind(4, p(3), 2), other(3)])), (used(), goto(1)), (out, TermKind::Return)])
    };
    pair("the source is not made again", of(vec![], false, vec![]), GONE, of(vec![], true, vec![]));
    // `_4` is there from the start, but a round of the loop may have used it up; the arm that leaves does not bring it back.
    pair("what a round used up", of(vec![made(4)], true, used()), "_4 is read after it was moved", of(vec![made(4)], true, vec![]));
}
