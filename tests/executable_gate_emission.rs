//! #440 Task 6: production emission and public CLI evidence for every repaired executable-gate case and every new
//! negative. Evidence classes: `EMIT` = production MIR (`build_program`) through `verify_executable_with`,
//! `emit_module_from` and the public `bork build`; `MIR` = a production body edited before the same verifier and emission
//! (never executed).
//!
//! The public CLI parses with `frontend::check`, which rejects `unsafe` (`` `unsafe` is only allowed in the prelude``).
//! The buffer fixtures (cases 3-5) need `unsafe`, so their CLI half asserts exactly that frontend rejection: the public
//! build cannot express them, and their verifier/emission evidence is in-process only.
#![cfg(feature = "codegen")]
mod common;

use bork::codegen::llvm::emit_module_from;
use bork::frontend::check_allowing_unsafe;
use bork::mir::build::build_program;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::{Body, Summaries};
use common::gate_fixtures;
use inkwell::context::Context;
use std::process::Command;

const NO_OWNER: &str = "without a proof that its owner is that object's arena";
const PASSED_RELOCATED: &str = "is passed to a call but names a buffer whose storage may have been relocated";
const RELOCATED: &str = "names a buffer whose storage may have been relocated";
const GROW_OWNER: &str = "T1: BufGrow: the source buffer is not proven to be owned by the destination arena";
const UNSAFE_CLI: &str = "`unsafe` is only allowed in the prelude";

struct Outcome {
    findings: Vec<String>,
    emit: Result<(), String>,
    status: Option<i32>,
    stderr: String,
}

/// Production MIR of `source`, after `edit`, through the executable verifier and LLVM emission.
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

fn run_case(name: &str, source: &str) -> Outcome {
    let (findings, emit) = verify_and_emit(source, |_| {});
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("b440-emission-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (src, bin) = (dir.join("case.bork"), dir.join("case.bin"));
    std::fs::write(&src, source).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bork")).args(["build", "-o"]).arg(&bin).arg(&src).output().expect("run bork build");
    let built = bin.exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(built, out.status.success(), "binary presence must match the build status");
    Outcome { findings, emit, status: out.status.code(), stderr: String::from_utf8_lossy(&out.stderr).into_owned() }
}

/// The public CLI half: `unsafe` fixtures are rejected by the frontend; the rest end as `want`.
fn assert_cli(source: &str, o: &Outcome, want: Result<(), &str>) {
    if source.contains("unsafe") {
        assert_ne!(o.status, Some(0), "public bork build must reject `unsafe`");
        assert!(o.stderr.contains(UNSAFE_CLI) && !o.stderr.contains("invalid MIR"), "{}", o.stderr);
        return;
    }
    match want {
        Ok(()) => assert_eq!(o.status, Some(0), "public bork build failed: {}", o.stderr),
        Err(needle) => {
            assert_ne!(o.status, Some(0), "public bork build must fail");
            assert!(o.stderr.contains("invalid MIR") && o.stderr.contains(needle), "CLI stderr must report invalid MIR / {needle:?}: {}", o.stderr);
        }
    }
}

fn assert_emits(name: &str, source: &str) {
    let o = run_case(name, source);
    assert!(o.findings.is_empty(), "expected zero findings: {:?}", o.findings);
    assert!(o.emit.is_ok(), "expected LLVM emission Ok: {:?}", o.emit);
    assert_cli(source, &o, Ok(()));
}

/// `needle` is in the findings, and emission (which reports the first finding) fails as `invalid MIR` naming `first`.
fn assert_rejected_as(name: &str, source: &str, needle: &str, first: &str) {
    let o = run_case(name, source);
    assert!(o.findings.iter().any(|m| m.contains(needle)), "expected finding {needle:?}: {:?}", o.findings);
    let err = o.emit.clone().expect_err("emission must reject the negative");
    assert!(err.contains("invalid MIR") && err.contains(first), "emission error must name `invalid MIR` and {first:?}: {err}");
    assert_cli(source, &o, Err(first));
}

fn assert_rejected_and_not_emitted(name: &str, source: &str, needle: &str) {
    assert_rejected_as(name, source, needle, needle);
}

// ---- positives (EMIT) ----

#[test]
fn case1_pure_call_emits() {
    assert_emits("case1_pure_call", &gate_fixtures::case1_pure_call());
}

#[test]
fn case2_loop_site_emits() {
    assert_emits("case2_loop_site", &gate_fixtures::case2_loop_site());
}

#[test]
fn case3_wrapper_emits() {
    assert_emits("case3_wrapper", &gate_fixtures::case3_wrapper());
}

#[test]
fn case4_other_class_emits() {
    assert_emits("case4_other_class", &gate_fixtures::case4_other_class());
}

#[test]
fn case4_other_class_read_emits() {
    assert_emits("case4_other_class_read", &gate_fixtures::case4_other_class_read());
}

#[test]
fn case4_other_class_local_emits() {
    assert_emits("case4_other_class_local", &gate_fixtures::case4_other_class_local());
}

#[test]
fn case5_nested_emits() {
    assert_emits("case5_nested", &gate_fixtures::case5_nested());
}

// ---- clean callee-only controls of the case-1 negatives (EMIT) ----

#[test]
fn case1_callee_only_controls_emit() {
    assert_emits("case1_argument_write_callee_only", &gate_fixtures::case1_argument_write_callee_only());
    assert_emits("case1_argument_write_child_callee_only", &gate_fixtures::case1_argument_write_child_callee_only());
    assert_emits("case1_fresh_write_callee_only", &gate_fixtures::case1_fresh_write_callee_only());
}

// ---- negatives (EMIT) ----

#[test]
fn case1_argument_write_is_not_emitted() {
    // #489: `touch` writes `Parent.n`, not `Parent.child`, so `Parent.child`'s `Conf` proof is preserved.
    assert_emits("case1_argument_write", &gate_fixtures::case1_argument_write());
}

#[test]
fn case1_argument_write_child_is_not_emitted() {
    assert_rejected_and_not_emitted("case1_argument_write_child", &gate_fixtures::case1_argument_write_child(), "Conf: Create");
}

#[test]
fn case1_fresh_write_is_not_emitted() {
    // #489: `touch` writes only a field of a fresh `Box`, not `Parent.child`.
    assert_emits("case1_fresh_write", &gate_fixtures::case1_fresh_write());
}

#[test]
fn case1_wrapper_argument_write_is_not_emitted() {
    // #489: `relay` calling `touch(Parent.n)` preserves `Parent.child`; `relay` calling `touch(Parent.child)` is rejected and not emitted.
    assert_emits("case1_wrapper_argument_write", &gate_fixtures::case1_wrapper_argument_write());
    assert_rejected_and_not_emitted("case1_wrapper_argument_write_child", &gate_fixtures::case1_wrapper_argument_write_child(), "Conf: Create");
}

/// Plain regression negative, NOT loop-identity evidence: the loop's region exits drop every field-owner fact, so this
/// program is rejected regardless of iteration identity (the identity half is proven at MIR/state level in the lease tests).
#[test]
fn case2_after_loop_regression_is_not_emitted() {
    assert_rejected_and_not_emitted("case2_after_loop", &gate_fixtures::case2_after_loop(), "Conf: Create");
}

#[test]
fn case3_mutual_recursion_is_not_emitted() {
    assert_rejected_and_not_emitted("case3_mutual_recursion", &gate_fixtures::case3_mutual_recursion(), NO_OWNER);
}

#[test]
fn case3_mixed_returns_is_not_emitted() {
    assert_rejected_and_not_emitted("case3_mixed_returns", &gate_fixtures::case3_mixed_returns(), NO_OWNER);
}

#[test]
fn case3_conflicting_owners_is_not_emitted() {
    assert_rejected_and_not_emitted("case3_conflicting_owners", &gate_fixtures::case3_conflicting_owners(), NO_OWNER);
}

#[test]
fn case4_same_class_alias_is_not_emitted() {
    assert_rejected_and_not_emitted("case4_same_class_alias", &gate_fixtures::case4_same_class_alias(), PASSED_RELOCATED);
}

/// The source case-5 negatives carry the relocation finding, but their grow source (`c.buf` / `this.child.buf`) has no
/// proven owner either, and that BufGrow finding comes first, so emission names it. Relocation-only: the MIR test below.
#[test]
fn case5_alias_then_nested_is_not_emitted() {
    assert_rejected_as("case5_alias_then_nested", &gate_fixtures::case5_alias_then_nested(), RELOCATED, GROW_OWNER);
}

#[test]
fn case5_nested_then_alias_is_not_emitted() {
    assert_rejected_as("case5_nested_then_alias", &gate_fixtures::case5_nested_then_alias(), RELOCATED, GROW_OWNER);
}

// ---- edited MIR (MIR/EMIT) ----

/// `case5_nested`'s `H.run` with the post-grow read `_9 = copy this.child.buf` retargeted to the grown field
/// `this.scratch`: the grow itself is untouched (its source is owned by the destination arena), so relocation is the only
/// finding, and emission rejects it with that text. Never executed.
#[test]
fn a_read_of_the_grown_field_is_the_only_finding_and_is_not_emitted() {
    use bork::mir::{Operand, Proj, Rvalue, StmtKind};
    let src = gate_fixtures::case5_nested();
    let (clean, emit) = verify_and_emit(&src, |_| {});
    assert!(clean.is_empty() && emit.is_ok(), "unedited control: {clean:?} {emit:?}");
    let retarget = |b: &mut Body| {
        if b.name != "H.run" {
            return;
        }
        let mut edited = 0;
        for st in b.blocks.iter_mut().flat_map(|k| k.stmts.iter_mut()) {
            if let StmtKind::Assign(_, Rvalue::Use(Operand::Copy(p))) = &mut st.kind {
                if p.proj == [Proj::Field(2), Proj::Field(0)] {
                    p.proj = vec![Proj::Field(1)];
                    edited += 1;
                }
            }
        }
        assert_eq!(edited, 1, "exactly the one nested read is retargeted");
    };
    let (findings, emit) = verify_and_emit(&src, retarget);
    assert!(!findings.is_empty() && findings.iter().all(|m| m.starts_with("fn H.run") && m.contains("T1") && m.contains(RELOCATED)), "{findings:#?}");
    let err = emit.expect_err("emission must reject the edited body");
    assert!(err.contains("invalid MIR") && err.contains(RELOCATED), "{err}");
}

#[test]
fn nested_alias_relocation_with_proven_ownership_is_the_only_finding() {
    // Control: the same program reading another class's buffer (`H.scratch`) emits with no finding.
    let (clean, emit) = verify_and_emit(&gate_fixtures::case5_owned_grow("h.scratch"), |_| {});
    assert!(clean.is_empty() && emit.is_ok(), "clean control: {clean:#?} {emit:?}");
    // `Child.run` grows its own `this.buf` (owned by its arena: no ownership finding), then reads `h.child.buf`, a nested
    // path of the same `Child.buf` alias class: relocation is the only finding, and emission rejects it for that.
    let (findings, emit) = verify_and_emit(&gate_fixtures::case5_owned_grow("h.child.buf"), |_| {});
    assert!(!findings.is_empty() && findings.iter().all(|m| m.starts_with("fn Child.run") && m.contains("T1") && m.contains(RELOCATED)), "{findings:#?}");
    let err = emit.expect_err("emission must reject the nested alias read");
    assert!(err.contains("invalid MIR") && err.contains(RELOCATED) && !err.contains("owned by the destination"), "{err}");
}

/// Redefines the holder local `x` to the parameter `other` right before the grow of the loaded buffer local: the production
/// builder cannot express a reassigned reference local, so the statement is inserted into the production MIR.
/// With `deref_destination` the destination is `*x` (`Proj::Deref`), the same slot as far as LLVM is concerned.
fn redefine_holder_before_the_grow(to: &'static str, deref_destination: bool) -> impl Fn(&mut Body) {
    move |b| redefine_holder_to(b, to, deref_destination)
}

fn redefine_holder_to(b: &mut Body, to: &str, deref_destination: bool) {
    use bork::mir::{IntrinsicOp, Operand, Place, Proj, Rvalue, Statement, StmtKind};
    if b.name != "H.run" {
        return;
    }
    let local = |name: &str| bork::mir::Local(b.locals.iter().position(|l| l.name.as_deref() == Some(name)).unwrap_or_else(|| panic!("no local {name}")) as u32);
    let (x, other) = (local("x"), local(to));
    let (bi, si) = b.blocks.iter().enumerate().find_map(|(bi, k)| k.stmts.iter().position(|s| matches!(&s.kind, StmtKind::Intrinsic { op: IntrinsicOp::BufGrow, .. })).map(|si| (bi, si))).expect("the body grows a buffer");
    let mut redefine: Statement = b.blocks[bi].stmts[si].clone();
    redefine.kind = StmtKind::Assign(if deref_destination { Place { local: x, proj: vec![Proj::Deref] } } else { Place::local(x) }, Rvalue::Use(Operand::Copy(Place::local(other))));
    b.blocks[bi].stmts.insert(si, redefine);
}

#[test]
fn a_holder_redefined_before_the_relocation_keeps_the_old_object_consumed() {
    for (copy, deref) in [(false, false), (false, true), (true, false), (true, true)] {
        let src = gate_fixtures::holder_redefined_before_relocation(copy);
        // Control (unedited): `x` is `this`, so the store replaces the relocated field itself and the read is live.
        let (clean, emit) = verify_and_emit(&src, |_| {});
        assert!(clean.is_empty() && emit.is_ok(), "copy={copy} deref={deref} control: {clean:#?} {emit:?}");
        // `x` names `other` when the loaded local is grown: the store into `x.buf` is another object's field, and
        // `this.buf` (the storage the grow consumed) is read afterwards.
        let (findings, emit) = verify_and_emit(&src, redefine_holder_before_the_grow("other", deref));
        assert!(!findings.is_empty() && findings.iter().all(|m| m.starts_with("fn H.run") && m.contains("T1") && m.contains(RELOCATED)), "copy={copy} deref={deref}: {findings:#?}");
        assert!(findings.iter().all(|m| !m.contains("owned by the destination") && !m.contains("not proven to be a new allocation") && !m.contains(NO_OWNER)), "copy={copy} deref={deref}: relocation is the only cause: {findings:#?}");
        let err = emit.expect_err("emission must reject the stale-holder read");
        assert!(err.contains("invalid MIR") && err.contains(RELOCATED), "copy={copy} deref={deref}: {err}");
    }
}

#[test]
fn an_identity_preserving_reassignment_before_the_relocation_is_accepted() {
    // `x = this` is already `x`'s object, so the redefinition inserted before the grow changes nothing: the store into `x.buf`
    // replaces the relocated `this.buf`, the read of `this.buf` is live, and the edited body verifies and emits like the control.
    for (copy, deref) in [(false, false), (false, true), (true, false), (true, true)] {
        let src = gate_fixtures::holder_redefined_before_relocation(copy);
        let (findings, emit) = verify_and_emit(&src, redefine_holder_before_the_grow("this", deref));
        assert!(findings.is_empty() && emit.is_ok(), "copy={copy} deref={deref}: {findings:#?} {emit:?}");
    }
}

#[test]
fn a_counted_root_between_arenas_of_one_loop_iteration_emits() {
    assert_emits("loop_control", gate_fixtures::LOOP_CONTROL);
    assert_emits("loop_root", gate_fixtures::LOOP_ROOT);
}

// ---- #467 C1: `Forwarded` buffer results ----

const NOT_NEW: &str = "is not proven to be a new allocation that no other field holds";

#[test]
fn forward_emits() {
    assert_emits("forward", &gate_fixtures::forward());
}

#[test]
fn forward_wrapper_emits() {
    assert_emits("forward_wrapper", &gate_fixtures::forward_wrapper());
}

#[test]
fn forward_independent_emits() {
    assert_emits("forward_independent", &gate_fixtures::forward_independent());
}

#[test]
fn forward_field_read_of_another_class_emits() {
    assert_emits("forward_field", &gate_fixtures::forward_field("this.other"));
}

#[test]
fn forward_after_is_rejected_and_not_emitted() {
    assert_rejected_and_not_emitted("forward_after", &gate_fixtures::forward_after(), RELOCATED);
}

#[test]
fn forward_publish_twice_is_rejected_and_not_emitted() {
    assert_rejected_and_not_emitted("forward_publish", &gate_fixtures::forward_publish(true), NOT_NEW);
}

// ---- #467 C2: owner requirements and growth through fields ----

#[test]
fn owner_contracts_that_hold_emit() {
    assert_emits("empty_grow", &gate_fixtures::empty_grow());
    assert_emits("owned_mixed", &gate_fixtures::owned_mixed());
}

/// The verifier accepts it; the LLVM backend does not lower a call whose result overwrites a `var` (`Home` sink) yet, so there is no
/// emission half: the gate and the backend agree on every program the backend covers.
#[test]
fn joined_same_arena_grow_passes_the_verifier() {
    let (findings, _) = verify_and_emit(&gate_fixtures::joined_same_arena_grow(), |_| {});
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn a_strict_requirement_an_empty_buffer_cannot_meet_is_rejected_and_not_emitted() {
    for (name, src) in [("empty_mixed", gate_fixtures::empty_mixed(false)), ("empty_mixed_reversed", gate_fixtures::empty_mixed(true)), ("joined_mixed", gate_fixtures::joined_mixed())] {
        assert_rejected_and_not_emitted(name, &src, "owner requirement for buffer argument 1 and receiver argument 0 is not proven");
    }
}

#[test]
fn a_buffer_of_another_arena_and_unproven_arenas_are_rejected_and_not_emitted() {
    assert_rejected_and_not_emitted("cross", &gate_fixtures::cross(), "T1: call `H.extend`");
    assert_rejected_and_not_emitted("joined_different_arena_grow", &gate_fixtures::joined_different_arena_grow(), GROW_OWNER);
}

#[test]
fn a_segmented_buffer_grown_in_its_own_arena_emits_and_in_another_is_rejected_and_not_emitted() {
    assert_emits("seg_own_arena", &gate_fixtures::seg_cross("a"));
    assert_rejected_and_not_emitted("seg_cross", &gate_fixtures::seg_cross("c"), "T1: call `H.extend`");
}

#[test]
fn a_requirement_nobody_can_export_is_rejected_and_not_emitted() {
    for (name, src) in [("recursive", gate_fixtures::recursive_owner_requirement()), ("mutual", gate_fixtures::mutual_recursive_owner_requirement()), ("no_return", gate_fixtures::no_return_owner_requirement())] {
        assert_rejected_and_not_emitted(name, &src, GROW_OWNER);
    }
}

#[test]
fn a_use_after_a_relocation_a_callee_made_is_rejected_and_not_emitted() {
    assert_rejected_and_not_emitted("after", &gate_fixtures::after(false), RELOCATED);
    assert_rejected_and_not_emitted("after_wrapper", &gate_fixtures::after(true), RELOCATED);
    assert_rejected_and_not_emitted("field_grow", &gate_fixtures::field_effect("this.grow()", "old.cap()"), RELOCATED);
    assert_rejected_and_not_emitted("field_lost_reload", &gate_fixtures::field_effect("this.lose()", "this.buf.cap()"), RELOCATED);
}

#[test]
fn growth_through_fields_that_leaves_the_caller_valid_emits() {
    assert_emits("field_read", &gate_fixtures::field_effect("this.peek()", "old.cap()"));
    assert_emits("field_grow_reload", &gate_fixtures::field_effect("this.grow()", "this.buf.cap()"));
    assert_emits("local_grow_wrapper", &gate_fixtures::field_effect("val r = this.wrap_mk()", "old.cap()"));
}
