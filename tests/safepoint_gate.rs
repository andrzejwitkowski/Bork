//! Executable lowering cannot bypass the safepoint contract (RFC 0008 8.4, #390): a body the builder left without a
//! required poll, or whose payload has no proven protection path, never reaches LLVM.
#![cfg(feature = "codegen")]

use bork::codegen::llvm::{build_bodies, emit_module_from};
use bork::frontend::check;
use bork::mir::{StmtKind, TermKind};

const SOURCE: &str = "fun twice(n: i32): i32 { return n + n }\nfun main(): i32 {\n    var i = 0\n    while (i < 3) {\n        i = twice(i) + 1\n    }\n    return i\n}\n";

fn emit(strip: impl Fn(&mut bork::mir::Body)) -> Result<(), String> {
    emit_source(SOURCE, strip)
}

fn emit_source(source: &str, strip: impl Fn(&mut bork::mir::Body)) -> Result<(), String> {
    let checked = check(source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.as_ref().unwrap(), checked.report.as_ref().unwrap());
    let mut tcx = checked.tcx.clone();
    let mono = bork::mono::monomorphize(hir, &mut tcx, report).expect("monomorphizes");
    let mut bodies = build_bodies(&mono, &tcx).expect("builds");
    for body in bodies.iter_mut().flatten() {
        strip(body);
    }
    let context = inkwell::context::Context::create();
    emit_module_from(&context, &mono, &tcx, None, bodies).map(|_| ()).map_err(|d| d.message)
}

#[test]
fn the_unmodified_program_lowers() {
    emit(|_| {}).expect("the builder's own MIR satisfies SP");
}

#[test]
fn a_body_without_its_polls_is_rejected_before_lowering() {
    let err = emit(|b| b.blocks.iter_mut().for_each(|k| k.stmts.retain(|s| s.kind != StmtKind::CollectionSafepoint))).expect_err("no polls");
    assert!(err.contains("invalid MIR") && err.contains("CollectionSafepoint"), "{err}");
}

#[test]
fn a_loop_backedge_without_its_poll_is_rejected_before_lowering() {
    // Keep the entry and return polls; drop only the one on the latch (the block that jumps back).
    let err = emit(|b| {
        let n = b.blocks.len();
        for i in 0..n {
            let back = matches!(&b.blocks[i].term, Some(t) if matches!(&t.kind, TermKind::Goto(to) if (to.0 as usize) < i));
            if back {
                b.blocks[i].stmts.retain(|s| s.kind != StmtKind::CollectionSafepoint);
            }
        }
    })
    .expect_err("backedge without a poll");
    assert!(err.contains("backedge"), "{err}");
}

#[test]
fn a_payload_without_a_protected_root_is_rejected_before_lowering() {
    let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/programs/build/option/assign_option_in_loop.bork")).unwrap();
    emit_source(&source, |_| {}).expect("the builder's own MIR satisfies SP");
    // Drop every strong root the builder registered: the dynamic arena behind `o` is then collectable at the next poll.
    let err = emit_source(&source, |b| b.blocks.iter_mut().for_each(|k| k.stmts.retain(|s| !matches!(s.kind, StmtKind::RegisterStrongRoot { .. })))).expect_err("unrooted payload");
    assert!(err.contains("invalid MIR") && err.contains("strong root"), "{err}");
}

#[test]
fn an_array_element_read_before_a_call_lowers() {
    let source = "fun f(): i32 { return 1 }\nfun main(): i32 {\n    val a = [\"hello\", \"world\"]\n    val s = a[0]\n    val k = f()\n    println(s)\n    return k\n}\n";
    emit_source(source, |_| {}).expect("an element of a lexical array is protected across the call");
}

#[test]
fn recreating_a_rooted_arena_without_rooting_it_again_is_rejected_before_lowering() {
    let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/programs/build/option/assign_option_in_loop.bork")).unwrap();
    // Right after every `RegisterStrongRoot`, create the same arena again: the objects allocated in it afterwards live in a
    // new instance that has no root, and the earlier instance's root must not stand in for it.
    let err = emit_source(&source, |b| {
        for block in b.blocks.iter_mut() {
            let mut out = Vec::new();
            let mut last_create: Option<bork::mir::Statement> = None;
            for st in block.stmts.drain(..) {
                let is_root = matches!(st.kind, StmtKind::RegisterStrongRoot { .. });
                if matches!(st.kind, StmtKind::ArenaCreateDynamic { .. }) {
                    last_create = Some(st.clone());
                }
                out.push(st);
                if is_root {
                    out.extend(last_create.clone());
                }
            }
            block.stmts = out;
        }
    })
    .expect_err("an unrooted new instance");
    assert!(err.contains("invalid MIR") && err.contains("strong root"), "{err}");
}

/// A payload read through a holder that lives in a dynamic arena (RFC 0008 8.4 A5, "field/buffer pointers"): accepted only
/// while the holder is observed and the read stays in the holder's own arena (`contained`); a second class field or an
/// array element reached through the holder has no per-field proof and is rejected.
#[test]
fn payload_reads_through_a_dynamic_holder_are_accepted_only_inside_the_holders_arena() {
    let head = "class Box {\n    name: String\n}\nclass Node {\n    name: String\n    b: Box\n    xs: [String; 1]\n}\nclass Link {\n    next: ArenaRef<Node>\n}\nfun f(): i32 { return 1 }\nfun main(): i32 {\n    val r: ArenaRef<Node> = Node(\"live\", Box(\"in\"), [\"e\"])\n    var k = 0\n";
    let link = "    val l: ArenaRef<Link> = Link(r)\n    if val a = l {\n        if val n = a.next {\n            BODY\n        }\n    }\n";
    let direct = "    if val n = r {\n        BODY\n    }\n";
    let tail = "    return k\n}\n";
    let run = |shape: &str, body: &str| emit_source(&format!("{head}{}{tail}", shape.replace("BODY", body)), |_| {});
    // Accepted: a field of the observed holder, its nested object handle, and a field reached through an `ArenaRef` field.
    run(direct, "val s = n.name\n k = f()\n println(s)").expect("own field");
    run(direct, "val b = n.b\n k = f()\n println(b.name)").expect("nested object handle");
    run(link, "k = f()\n println(n.name)").expect("through an ArenaRef field");
    // Rejected: provenance of a second class field, an array element, or either reached through a link is not tracked.
    for (shape, body) in [(direct, "val s = n.b.name\n k = f()\n println(s)"), (direct, "val s = n.xs[0]\n k = f()\n println(s)"), (link, "val s = n.b.name\n k = f()\n println(s)")] {
        let err = run(shape, body).expect_err(body);
        assert!(err.contains("no proven protection path"), "{body}: {err}");
    }
}

/// A scalar argument carries no pointer: reading it through an indexed place must not make a call result unproven.
#[test]
fn a_scalar_argument_read_through_an_index_does_not_poison_a_closure_call_result() {
    let source = "fun f(): i32 { return 1 }\nfun main(): i32 {\n    val g: (i32) -> String = { x -> \"ok\" }\n    val xs = [1, 2]\n    val s = g(xs[0])\n    val k = f()\n    println(s)\n    return k\n}\n";
    emit_source(source, |_| {}).expect("an integer argument cannot affect the string's lifetime");
}
