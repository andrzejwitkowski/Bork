//! Call-result contract (RFC 0008 A5, #390): the planner derives from the callee's return paths whether its result is
//! `Fresh` (built by the callee) or may alias an argument, and the builder copies that into each `Call`. Source -> plan -> MIR.

use bork::frontend::check;
use bork::mir::{RetOrigin, TermKind};

const HEAD: &str = "class Node { id: i32 }\n";

fn origins(source: &str) -> (std::collections::HashMap<String, RetOrigin>, Vec<(String, RetOrigin)>) {
    let mut result = check(source);
    assert!(result.is_ok(), "frontend rejected: {:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
    let bodies = bork::mir::build::build_program(&mono, &result.tcx).expect("builds");
    let calls = bodies
        .iter()
        .flat_map(|b| b.blocks.iter().filter_map(|k| k.term.as_ref()))
        .filter_map(|t| match &t.kind {
            TermKind::Call { callee, ret_origin, .. } => Some((callee.clone(), *ret_origin)),
            _ => None,
        })
        .collect();
    (mono.memory_plan.result_origins.clone(), calls)
}

fn origin(source: &str, callee: &str) -> RetOrigin {
    let (plan, calls) = origins(source);
    let at_call = calls.iter().find(|(c, _)| c == callee).unwrap_or_else(|| panic!("no call of {callee}: {calls:?}")).1;
    // The plan and the call the builder emitted must agree: the MIR carries the planner's evidence, nothing else.
    assert_eq!(at_call, plan.get(callee).copied().unwrap_or_default(), "{callee}: {plan:?}");
    at_call
}

fn program(fns: &str, main_body: &str) -> String {
    format!("{HEAD}{fns}\nfun main(): i32 {{\n{main_body}\n return 0\n}}\n")
}

#[test]
fn a_function_that_builds_its_result_is_fresh() {
    let src = program("fun make(n: i32): Node { return Node(n) }", " val a = make(1)\n println(a.id)");
    assert_eq!(origin(&src, "make"), RetOrigin::Fresh);
}

#[test]
fn a_function_that_returns_a_moved_class_parameter_is_not_fresh() {
    let src = program("fun pass(p: Node): Node { return move p }", " val a = pass(Node(1))\n println(a.id)");
    assert_eq!(origin(&src, "pass"), RetOrigin::Unknown);
}

#[test]
fn one_forwarding_return_path_makes_the_whole_result_unknown() {
    let src = program(
        "fun pick(a: Node, c: bool): Node {\n if (c) {\n return move a\n }\n return Node(2)\n}",
        " val a = pick(Node(1), true)\n println(a.id)",
    );
    assert_eq!(origin(&src, "pick"), RetOrigin::Unknown);
}

#[test]
fn a_call_result_returned_onward_is_never_more_fresh_than_its_callee() {
    let fwd = program("fun pass(p: Node): Node { return move p }\nfun outer(p: Node): Node { return pass(move p) }", " val a = outer(Node(1))\n println(a.id)");
    assert_eq!(origin(&fwd, "outer"), RetOrigin::Unknown);
    let fresh = program("fun make(n: i32): Node { return Node(n) }\nfun outer(n: i32): Node { return make(n) }", " val a = outer(1)\n println(a.id)");
    // A call result is a seed of unresolved provenance in the planner (`promote_unknown`), so even a fresh callee's result
    // forwarded onward is `Unknown`: conservative, never the other way round.
    assert_eq!(origin(&fresh, "outer"), RetOrigin::Unknown);
    assert_eq!(origin(&fresh, "make"), RetOrigin::Fresh);
}

#[test]
fn a_recursive_function_is_not_assumed_fresh_unless_every_path_is() {
    let fwd = program(
        "fun rec(p: Node, n: i32): Node {\n if (n == 0) {\n return move p\n }\n return rec(move p, n - 1)\n}",
        " val a = rec(Node(1), 2)\n println(a.id)",
    );
    assert_eq!(origin(&fwd, "rec"), RetOrigin::Unknown);
}

#[test]
fn a_callee_absent_from_the_plan_and_the_default_are_unknown() {
    // The contract is only ever `Fresh` when the planner says so; a callee absent from the plan stays `Unknown`.
    let (plan, _) = origins(&program("fun make(n: i32): Node { return Node(n) }", " val a = make(1)\n println(a.id)"));
    assert!(plan.get("no_such_callee").is_none());
    assert_eq!(RetOrigin::default(), RetOrigin::Unknown);
}
