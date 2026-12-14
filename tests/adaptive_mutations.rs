//! #448 mutation proofs for the lease checks T1 (storage relocation / clone window) and O1 (observation state) on ADAPTIVE programs.
//! Each case takes the production executable MIR of an opt-in fixture (`build_function_results_with(.., true)`, no process-wide
//! environment), applies ONE edit to ONE function, and requires (1) the clean MIR is accepted by the full executable verifier and by
//! `emit_module_from`; (2) the mutant is rejected by the same verifier with the named finding at the mutated block and statement,
//! and by `emit_module_from` as `invalid MIR`. A mutant is never executed. Public AdaptiveRef stays gated: only this test builds the opt-in.
#![cfg(feature = "codegen")]

use std::path::Path;

use bork::codegen::llvm::emit_module_from;
use bork::frontend::check;
use bork::mir::build::build_function_results_with;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::{Body, Operand, RefOp, Rvalue, Statement, StmtKind, Summaries};

/// Where a mutation landed: function, block, statement index of the edited (or inserted) statement.
type At = (String, usize, usize);

struct Outcome {
    /// Where the edit was applied (`None` for the clean run).
    at: Option<At>,
    /// Findings of the full executable verifier on the mutated function, as (block, stmt, message).
    direct: Vec<(Option<u32>, Option<usize>, String)>,
    /// `emit_module_from` result.
    emit: Result<(), String>,
}

/// A fixture name under `programs/adaptive_refs_pending`, or (when it contains a newline) inline source.
fn source_of(fixture: &str) -> String {
    if fixture.contains('\n') {
        return fixture.to_string();
    }
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/adaptive_refs_pending").join(fixture)).unwrap()
}

/// `mutate(bodies, true)` applies the edit; `mutate(bodies, false)` applies only the preparation shared with the clean run.
fn run(fixture: &str, mutate: Option<&dyn Fn(&mut Vec<Body>, bool) -> At>, apply: bool) -> Outcome {
    let checked = check(&source_of(fixture));
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.as_ref().unwrap(), checked.report.as_ref().unwrap());
    let mut tcx = checked.tcx.clone();
    let mono = bork::mono::monomorphize(hir, &mut tcx, report).expect("monomorphizes");
    let mut bodies = build_function_results_with(&mono, &tcx, true).expect("the opt-in build succeeds");
    // Rebuild a mutable copy: `Body` is Clone, the build errors (none expected) are surfaced.
    let mut plain: Vec<Body> = bodies.drain(..).map(|b| b.expect("every function builds")).collect();
    let at = mutate.map(|m| m(&mut plain, apply)).filter(|_| apply);
    let sums = Summaries::of(plain.iter(), &tcx);
    let direct = match &at {
        Some((function, ..)) => verify_executable_with(plain.iter().find(|b| &b.name == function).expect("function"), &tcx, &sums),
        None => plain.iter().flat_map(|b| verify_executable_with(b, &tcx, &sums)).collect(),
    }
    .into_iter()
    .map(|e| (e.block.map(|b| b.0), e.stmt, e.message))
    .collect();
    let context = inkwell::context::Context::create();
    let emit = emit_module_from(&context, &mono, &tcx, None, plain.into_iter().map(Ok).collect()).map(|_| ()).map_err(|d| d.message);
    Outcome { at, direct, emit }
}

/// The clean program passes the full verifier and emission; the mutant yields a finding that starts with `class`, contains `text`, and sits at
/// the mutated statement, and the emission path reports it as `invalid MIR` for the mutated function.
fn assert_mutation(fixture: &str, class: &str, text: &str, mutate: &dyn Fn(&mut Vec<Body>, bool) -> At) {
    let clean = run(fixture, Some(mutate), false);
    assert!(clean.direct.is_empty(), "{fixture}: clean MIR rejected: {:?}", clean.direct);
    clean.emit.unwrap_or_else(|e| panic!("{fixture}: clean emission failed: {e}"));
    let bad = run(fixture, Some(mutate), true);
    let (function, block, stmt) = bad.at.clone().unwrap();
    let hit = bad.direct.iter().find(|(b, s, m)| m.starts_with(class) && m.contains(text) && *b == Some(block as u32) && *s == Some(stmt));
    assert!(hit.is_some(), "{fixture}: no `{class} .. {text}` finding at {function} bb{block}[{stmt}]; got {:?}", bad.direct);
    let err = bad.emit.expect_err("emission must reject the mutant");
    assert!(err.contains(&format!("invalid MIR for `{function}`")) && err.contains(class) && err.contains(text), "{fixture}: {err}");
}

fn body<'a>(bodies: &'a mut [Body], name: &str) -> &'a mut Body {
    bodies.iter_mut().find(|b| b.name == name).unwrap_or_else(|| panic!("no fn {name}"))
}

/// Position (block, stmt) of the first statement of `f` matching `p`; the mutation must find its slot, never assume one.
fn find(b: &Body, p: impl Fn(&StmtKind) -> bool) -> (usize, usize) {
    b.blocks.iter().enumerate().find_map(|(i, k)| k.stmts.iter().position(|s| p(&s.kind)).map(|j| (i, j))).expect("the slot to mutate exists")
}

fn stmt_like(template: &Statement, kind: StmtKind) -> Statement {
    Statement { kind, ..template.clone() }
}

/// O1: the same active observation is released twice before its region ends.
#[test]
fn o1_double_release_of_an_active_observation_is_rejected() {
    assert_mutation("two_observations_independent.bork", "O1:", "released twice", &|bodies, apply| {
        if !apply {
            return (String::new(), 0, 0); // these mutations have no shared preparation
        }
        let main = body(bodies, "main");
        let (b, i) = find(main, |k| matches!(k, StmtKind::ObservationRegister { .. }));
        let StmtKind::ObservationRegister { obs, .. } = main.blocks[b].stmts[i].kind.clone() else { unreachable!() };
        let template = main.blocks[b].stmts[i].clone();
        main.blocks[b].stmts.insert(i + 1, stmt_like(&template, StmtKind::ObservationRelease(obs)));
        main.blocks[b].stmts.insert(i + 2, stmt_like(&template, StmtKind::ObservationRelease(obs)));
        ("main".into(), b, i + 2)
    });
}

/// O1 at a safepoint: an observation released on one incoming path and still pinned on the other reaches a safepoint at the join.
#[test]
fn o1_release_on_one_path_only_is_rejected_at_the_join_safepoint() {
    assert_mutation("two_observations_independent.bork", "SP:", "released on some paths and still pinned on others", &|bodies, apply| {
        if !apply {
            return (String::new(), 0, 0); // these mutations have no shared preparation
        }
        let main = body(bodies, "main");
        let (b, i) = find(main, |k| matches!(k, StmtKind::ObservationRegister { .. }));
        let StmtKind::ObservationRegister { obs, .. } = main.blocks[b].stmts[i].kind.clone() else { unreachable!() };
        let template = main.blocks[b].stmts[i].clone();
        // The registration block ends in the guard switch; its first successor is a trivial block that jumps to the join, which the other
        // (longer) path reaches too. Release only in that trivial successor and poll at the start of the join, before the region exits.
        let bork::mir::TermKind::Switch { cases, .. } = main.blocks[b].term.clone().expect("terminator").kind else { panic!("the registration block ends in a switch") };
        let first = cases[0].1 .0 as usize;
        let bork::mir::TermKind::Goto(join) = main.blocks[first].term.clone().expect("terminator").kind else { panic!("the first successor jumps to the join") };
        let join = join.0 as usize;
        assert!(main.blocks[first].stmts.is_empty(), "the released path is otherwise empty");
        main.blocks[first].stmts.insert(0, stmt_like(&template, StmtKind::ObservationRelease(obs)));
        main.blocks[join].stmts.insert(0, stmt_like(&template, StmtKind::CollectionSafepoint));
        ("main".into(), join, 0)
    });
}

/// T1: the old buffer is used after `BufGrow` moved its storage.
#[test]
fn t1_use_of_the_old_buffer_after_grow_is_rejected() {
    assert_mutation("buf_holds_ref_cycle.bork", "T1:", "relocated", &|bodies, apply| {
        if !apply {
            return (String::new(), 0, 0); // these mutations have no shared preparation
        }
        let push = body(bodies, "Stack.push<Ref<Node>>");
        let (b, i) = find(push, |k| matches!(k, StmtKind::Intrinsic { op, .. } if format!("{op:?}") == "BufGrow"));
        // Re-use the `BufCap(reborrow old)` of the grow guard: the same statement after the grow reads the relocated storage.
        let (cb, ci) = find(push, |k| matches!(k, StmtKind::Intrinsic { op, .. } if format!("{op:?}") == "BufCap"));
        let cap = push.blocks[cb].stmts[ci].clone();
        let StmtKind::Intrinsic { args, .. } = &cap.kind else { unreachable!() };
        let _ = args;
        push.blocks[b].stmts.insert(i + 1, cap);
        ("Stack.push<Ref<Node>>".into(), b, i + 1)
    });
}

/// The clone-to-registration window (RFC 5.5 / T1): `val b = a` clones into a variable that is registered for release right after. The
/// preparation retargets the clone onto `b` (clean); the mutation puts a collecting safepoint inside the window.
const WINDOW: &str = "class Node { id: i32 }\nfun main(): i32 {\n    val n = Node(7)\n    val a: Ref<Node> = n\n    val b = a\n    var k = 0\n    if val x = b { k = x.id }\n    return k\n}\n";

#[test]
fn sp_safepoint_between_clone_and_register_drop_is_rejected() {
    assert_mutation(WINDOW, "SP:", "T1 window open", &|bodies, apply| {
        let main = body(bodies, "main");
        let (b, i) = find(main, |k| matches!(k, StmtKind::Ref(RefOp::Clone { .. })));
        // `_7 = ref_clone _6; _8 = move _7` becomes `_8 = ref_clone _6` (the clone is made straight into the registered variable).
        let StmtKind::Assign(dst, Rvalue::Use(Operand::Move(_))) = main.blocks[b].stmts[i + 1].kind.clone() else { panic!("a move of the clone follows it") };
        let StmtKind::Ref(RefOp::Clone { src, .. }) = main.blocks[b].stmts[i].kind.clone() else { unreachable!() };
        main.blocks[b].stmts[i].kind = StmtKind::Ref(RefOp::Clone { dst, src });
        main.blocks[b].stmts.remove(i + 1);
        if apply {
            let template = main.blocks[b].stmts[i].clone();
            main.blocks[b].stmts.insert(i + 1, stmt_like(&template, StmtKind::CollectionSafepoint));
        }
        ("main".into(), b, i + 1)
    });
}

/// T1, Ref write across a safepoint in the relocation context (Task 12). Right after `BufGrow` in `Stack.push`, a fresh clone of the pushed
/// `Ref` is stored into a buffer with a collecting safepoint between the clone and the store. The safepoint alone is legal (the temporary
/// clone is protected and a poll does not move storage), so the clean control stores into the GROWN buffer and is accepted; the mutant
/// differs ONLY in the destination: the pre-grow buffer, whose storage `BufGrow` relocated, which is a real T1 violation.
#[test]
fn t1_ref_write_through_the_relocated_buffer_across_a_safepoint_is_rejected() {
    assert_mutation("buf_holds_ref_cycle.bork", "T1:", "may have been relocated by a grow", &|bodies, stale| {
        let push = body(bodies, "Stack.push<Ref<Node>>");
        let (b, i) = find(push, |k| matches!(k, StmtKind::Intrinsic { op, .. } if format!("{op:?}") == "BufGrow"));
        let StmtKind::Intrinsic { dst: Some(grown), args, .. } = push.blocks[b].stmts[i].kind.clone() else { panic!("BufGrow has a destination") };
        let Operand::Reborrow(old) = args[0].clone() else { panic!("BufGrow reborrows the old buffer") };
        let (cb, ci) = find(push, |k| matches!(k, StmtKind::Ref(RefOp::Clone { .. })));
        let StmtKind::Ref(RefOp::Clone { dst, src }) = push.blocks[cb].stmts[ci].kind.clone() else { unreachable!() };
        let (sb, si) = find(push, |k| matches!(k, StmtKind::Intrinsic { op, .. } if format!("{op:?}") == "SlotStore"));
        let StmtKind::Intrinsic { op, arena, .. } = push.blocks[sb].stmts[si].kind.clone() else { unreachable!() };
        // A fresh temporary typed like the existing clone temporary.
        let decl = push.locals[dst.local.0 as usize].clone();
        let tmp = bork::mir::Local(push.locals.len() as u32);
        push.locals.push(decl);
        let template = push.blocks[b].stmts[i].clone();
        let target = if stale { old } else { grown.clone() };
        let at = i + 3;
        let store = StmtKind::Intrinsic { op, args: vec![Operand::Reborrow(target), Operand::Const(bork::mir::Const::Int(0)) /* index: the verifier checks storage identity, not bounds */, Operand::Move(bork::mir::Place::local(tmp))], dst: None, arena };
        let stmts = [
            StmtKind::Ref(RefOp::Clone { dst: bork::mir::Place::local(tmp), src }),
            StmtKind::CollectionSafepoint,
            store,
        ];
        for (k, kind) in stmts.into_iter().enumerate() {
            push.blocks[b].stmts.insert(i + 1 + k, stmt_like(&template, kind));
        }
        ("Stack.push<Ref<Node>>".into(), b, at)
    });
}
