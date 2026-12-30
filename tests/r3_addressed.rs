//! #533 (E2b) PR 3: targeted RED tests for R3 in both directions, join propagation,
//! weaker-root propagation, containers, and `SlotHome` observation safety.

mod common;

use bork::frontend::check_allowing_unsafe;
use bork::mir::build::build_program;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::{AllocKind, ArenaTarget, Body, Local, StmtKind, Summaries};
use bork::mono::monomorphize;

fn bodies_with(source: &str, edit: impl Fn(&mut Body)) -> (bork::ty::TyCtx, Vec<Body>) {
    let mut checked = check_allowing_unsafe(source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = monomorphize(&hir, &mut checked.tcx, &report).expect("monomorphizes");
    let mut bodies = build_program(&mono, &checked.tcx).expect("builds");
    bodies.iter_mut().for_each(&edit);
    (checked.tcx, bodies)
}

fn findings_with(source: &str, edit: impl Fn(&mut Body)) -> Vec<String> {
    let (tcx, bodies) = bodies_with(source, edit);
    let sums = Summaries::of(&bodies, &tcx);
    bodies
        .iter()
        .flat_map(|b| verify_executable_with(b, &tcx, &sums).into_iter().map(move |e| format!("{}: {e}", b.name)))
        .collect()
}

fn scope_nth_arena(body: &mut Body, body_name: &str, class: &str, k: usize) {
    if body.name != body_name {
        return;
    }
    let arena = body
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .filter_map(|s| match &s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { class: c }, arena: ArenaTarget::Fresh(n), .. } if c == class => Some(Local(*n)),
            _ => None,
        })
        .nth(k)
        .unwrap_or_else(|| panic!("{body_name} has no arena #{k} for {class}"));
    let mut changed = 0;
    for s in body.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
        if let StmtKind::ArenaCreateDynamic { dst, parent, scoped } = &mut s.kind {
            if *dst == arena {
                *parent = ArenaTarget::Current;
                *scoped = true;
                changed += 1;
            }
        }
    }
    assert_eq!(changed, 1, "expected one ArenaCreateDynamic for {arena:?}");
}

fn set_store_owner_current(body: &mut Body, body_name: &str, k: usize) {
    if body.name != body_name {
        return;
    }
    let mut stores = body.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()).filter_map(|s| match &mut s.kind {
        StmtKind::Ref(bork::mir::RefOp::Store { owner: owner @ ArenaTarget::Home(_), .. }) => Some(owner),
        _ => None,
    });
    *stores.nth(k).expect("a store owned by the home of a variable") = ArenaTarget::Current;
}

#[test]
fn direction_a_closure_writes_scoped_ref_into_outer_var_is_refused() {
    let src = include_str!("../docs/mir/data/569/programs/s7_block.bork");
    assert!(findings_with(src, |_| {}).is_empty(), "unedited s7_block must pass");
    let errs = findings_with(src, |b| scope_nth_arena(b, "main", "N", 0));
    assert!(errs.iter().any(|m| m.contains("Conf: a closure may store") && m.contains("scoped arena")), "{errs:?}");
}

#[test]
fn direction_b_creator_writes_scoped_ref_after_closure_creation_is_refused() {
    let src = include_str!("../docs/mir/data/569/programs/p4_none.bork");
    assert!(findings_with(src, |_| {}).is_empty(), "unedited p4_none must pass");
    let errs = findings_with(src, |b| {
        scope_nth_arena(b, "main", "N", 0);
        set_store_owner_current(b, "main", 0);
    });
    assert!(errs.iter().any(|m| m.contains("Conf: a Ref that may point into scoped arena") && m.contains("passed to a call")), "{errs:?}");
}

#[test]
fn reverse_write_creator_assigns_scoped_ref_read_by_closure_is_refused() {
    let src = include_str!("../docs/mir/data/569/programs/rev_write.bork");
    assert!(findings_with(src, |_| {}).is_empty(), "unedited rev_write must pass");
    let errs = findings_with(src, |b| {
        scope_nth_arena(b, "main", "N", 0);
        set_store_owner_current(b, "main", 0);
    });
    assert!(errs.iter().any(|m| m.contains("Conf: a closure may store") && m.contains("scoped arena")), "{errs:?}");
}

#[test]
fn container_captured_by_address_becomes_opaque_beside_scoped() {
    let src = include_str!("../docs/mir/data/569/programs/b_vec.bork");
    let errs = findings_with(src, |_| {});
    assert!(errs.iter().any(|m| m.contains("Conf: a Ref that may point into scoped arena") && m.contains("passed to a call")), "{errs:?}");
}

#[test]
fn field_read_written_by_closure_beside_unrelated_scoped_is_refused() {
    let src = include_str!("../docs/mir/data/569/programs/d3.bork");
    let errs = findings_with(src, |_| {});
    assert!(errs.iter().any(|m| m.contains("Conf: a Ref that may point into scoped arena") && m.contains("passed to a call")), "{errs:?}");
}

#[test]
fn join_carries_an_obligation_into_a_block_without_writes() {
    let src = "class N { id: i32 }\n\
fun use(a: ArenaRef<N>): i32 { return if val x = a { x.id } else { 0 } }\n\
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
    return use(v)\n\
}\n\
fun main(): i32 { return branch(true) }\n";
    assert!(findings_with(src, |_| {}).is_empty(), "unedited must pass");
    let errs = findings_with(src, |b| {
        scope_nth_arena(b, "branch", "N", 0);
        set_store_owner_current(b, "branch", 0);
    });
    assert!(errs.iter().any(|m| m.contains("Conf: a closure may store") && m.contains("scoped arena")), "{errs:?}");
}

#[test]
fn closure_writes_captured_ref_fixture_is_accepted() {
    let src = include_str!("fixtures/closure_writes/closure_writes_captured_ref.bork");
    assert!(findings_with(src, |_| {}).is_empty());
}

#[test]
fn ref_to_callable_edge_passes_c4() {
    let src = "class N { id: i32 }\n\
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
    assert!(findings_with(src, |_| {}).is_empty());
}

fn arena_of(body: &Body, class: &str, k: usize) -> Local {
    body.blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .filter_map(|s| match &s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { class: c }, arena: ArenaTarget::Fresh(n), .. } if c == class => Some(Local(*n)),
            _ => None,
        })
        .nth(k)
        .unwrap_or_else(|| panic!("no arena #{k} for {class} in {}", body.name))
}

fn set_home_current(body: &mut Body, body_name: &str) {
    if body.name != body_name {
        return;
    }
    for s in body.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
        match &mut s.kind {
            StmtKind::Alloc { arena: a @ ArenaTarget::Home(_), .. }
            | StmtKind::RegisterDrop { arena: a @ ArenaTarget::Home(_), .. }
            | StmtKind::Ref(bork::mir::RefOp::Store { owner: a @ ArenaTarget::Home(_), .. }) => *a = ArenaTarget::Current,
            _ => {}
        }
    }
}

fn edit_beside(body: &mut Body, body_name: &str, c1: &str, k1: usize, c2: &str, k2: usize) {
    if body.name != body_name {
        return;
    }
    let to = arena_of(body, c2, k2);
    let mut of = body.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()).filter_map(|s| match &mut s.kind {
        StmtKind::Alloc { dst, kind: AllocKind::Object { class }, arena } if class == c1 => Some((dst.local, arena)),
        _ => None,
    });
    let (object, arena) = of.nth(k1).expect("allocation of class");
    *arena = ArenaTarget::Fresh(to.0);
    drop(of);
    for s in body.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
        match &mut s.kind {
            StmtKind::Ref(bork::mir::RefOp::Store { slot: p, owner: a, .. }) | StmtKind::RegisterDrop { place: p, arena: a, .. } if p.local == object => {
                *a = ArenaTarget::Fresh(to.0);
            }
            _ => {}
        }
    }
}

#[test]
fn home_closure_other_is_refused() {
    let src = include_str!("../docs/mir/data/569/programs/home_literal.bork");
    assert!(findings_with(src, |b| scope_nth_arena(b, "main", "N", 1)).is_empty(), "home_literal_scoped must pass");
    let errs = findings_with(src, |b| {
        scope_nth_arena(b, "main", "N", 1);
        set_home_current(b, "main$closure0");
    });
    assert!(errs.iter().any(|m| m.contains("Conf: Store:") && m.contains("not proven")), "{errs:?}");
}

#[test]
fn b_rebound_is_refused() {
    let src = include_str!("../docs/mir/data/569/programs/b_rebound.bork");
    let errs = findings_with(src, |_| {});
    assert!(errs.iter().any(|m| m.contains("Conf: a Ref that may point into scoped arena") && m.contains("passed to a call")), "{errs:?}");
}

#[test]
fn home_controls_keep_expected_verdicts() {
    let factory = include_str!("../docs/mir/data/569/programs/home_factory.bork");
    assert!(findings_with(factory, |b| scope_nth_arena(b, "main", "N", 1)).is_empty(), "home_factory_scoped must pass");

    let creator = include_str!("../docs/mir/data/569/programs/home_creator.bork");
    assert!(findings_with(creator, |b| edit_beside(b, "main", "Q", 1, "N", 0)).is_empty(), "home_creator_beside must pass");
    let errs = findings_with(creator, |b| scope_nth_arena(b, "main", "N", 1));
    assert!(errs.iter().any(|m| m.contains("Conf: Store:") && m.contains("not proven")), "home_creator_scoped: {errs:?}");
}

#[test]
fn borrow_then_field_keeps_in_home() {
    let src = include_str!("fixtures/closure_writes/borrow_then_field.bork");
    assert!(findings_with(src, |_| {}).is_empty());
}
