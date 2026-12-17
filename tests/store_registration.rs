//! #483 P1: a `Store` into a local `Ref`/`ArenaRef` slot must not leave a new lease without a release. The production MIR of
//! `clone_val_weak` (a `var` initialised with `None`, registered, then written by `Store`) is edited: only the `RegisterDrop`
//! of that slot is removed. The edited body goes through the executable verifier and LLVM emission, like the gate fixtures.
#![cfg(feature = "codegen")]

use bork::codegen::llvm::emit_module_from;
use bork::frontend::check_allowing_unsafe;
use bork::mir::build::build_program;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::{Body, DropGlue, RefOp, StmtKind, Summaries};
use inkwell::context::Context;

const WEAK: &str = "class Node { id: i32 }\nfun main(): i32 {\n    val keep: ArenaRef<Node> = Node(7)\n    {\n        var a: ArenaRef<Node> = None\n        a = keep\n        println(strongCount(a))\n        val b = a\n        println(weakCount(b))\n    }\n    return 0\n}\n";
const ADAPTIVE: &str = "class Node { id: i32 }\nfun main(): i32 {\n    val keep: Ref<Node> = Node(7)\n    {\n        var a: Ref<Node> = None\n        a = move keep\n        if val n = a { println(n.id) }\n    }\n    return 0\n}\n";

fn verify_and_emit(source: &str, edit: impl Fn(&mut Body)) -> (Vec<String>, Result<(), String>) {
    let mut checked = check_allowing_unsafe(source);
    assert!(checked.is_ok(), "frontend rejected fixture: {:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut checked.tcx, &report).expect("monomorphization succeeds");
    let mut bodies = build_program(&mono, &checked.tcx).expect("production executable MIR builds");
    bodies.iter_mut().for_each(edit);
    let sums = Summaries::of(&bodies, &checked.tcx);
    let findings = bodies.iter().flat_map(|b| verify_executable_with(b, &checked.tcx, &sums).into_iter().map(move |e| format!("fn {}: {e}", b.name))).collect();
    let ctx = Context::create();
    let emit = emit_module_from(&ctx, &mono, &checked.tcx, None, bodies.into_iter().map(Ok).collect()).map(|_| ()).map_err(|d| d.message);
    (findings, emit)
}

/// Removes only the `RegisterDrop` of the first local that a bare `Store` writes.
fn drop_registration_of_stored_slot(body: &mut Body) {
    let slot = body.blocks.iter().flat_map(|b| &b.stmts).find_map(|s| match &s.kind {
        StmtKind::Ref(RefOp::Store { slot, .. }) if slot.is_bare() => Some(slot.local),
        _ => None,
    });
    let Some(slot) = slot else { return };
    for b in &mut body.blocks {
        b.stmts.retain(|s| !matches!(&s.kind, StmtKind::RegisterDrop { place, glue: DropGlue::RefSlot, .. } if place.is_bare() && place.local == slot));
    }
}

#[test]
fn production_mir_with_its_registrations_is_clean() {
    for src in [WEAK, ADAPTIVE] {
        let (findings, emit) = verify_and_emit(src, |_| {});
        assert_eq!(findings, Vec::<String>::new());
        emit.expect("emission");
    }
}

const NEEDLE: &str = "T1: Store into the Ref slot";
const CAUSE: &str = "whose release is not registered on every path";

/// The edited production MIR is rejected by the executable verifier with the expected T1 AND by the real LLVM emission path, which
/// fails as `invalid MIR` naming the same cause (the pattern of `assert_rejected_and_not_emitted` in `executable_gate_emission.rs`).
#[test]
fn store_into_an_unregistered_ref_slot_is_rejected_and_not_emitted_on_production_mir() {
    for src in [WEAK, ADAPTIVE] {
        let (findings, emit) = verify_and_emit(src, drop_registration_of_stored_slot);
        assert!(findings.iter().any(|f| f.contains(NEEDLE) && f.contains(CAUSE)), "expected the T1 finding: {findings:?}");
        let err = emit.expect_err("emission must reject a Store into an unregistered slot");
        assert!(err.contains("invalid MIR") && err.contains(NEEDLE) && err.contains(CAUSE), "emission must fail as invalid MIR with the same cause: {err}");
    }
}
