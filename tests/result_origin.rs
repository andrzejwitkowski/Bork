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

// --- `Fresh` is only claimed when the returned value neither is, holds nor reaches an argument (#390) ---

const H: &str = "class Node { id: i32 }\nclass Holder { n: Node }\nclass Pair { a: Holder\n b: i32 }\n";

fn run(fns: &str, main_body: &str, callee: &str) -> RetOrigin {
    origin(&format!("{H}{fns}\nfun main(): i32 {{\n{main_body}\n return 0\n}}\n"), callee)
}

#[test]
fn a_fresh_object_that_retains_an_argument_is_not_fresh() {
    // Stored in a field of the returned object, and in a nested object.
    assert_eq!(run("fun wrap(p: Node): Holder { return Holder(move p) }", " val r = wrap(Node(1))\n println(r.n.id)", "wrap"), RetOrigin::Unknown);
    assert_eq!(run("fun wrap(p: Node): Pair { return Pair(Holder(move p), 1) }", " val r = wrap(Node(1))\n println(r.a.n.id)", "wrap"), RetOrigin::Unknown);
    // A nullable wrapper holds it too.
    assert_eq!(run("fun opt(p: Node): Holder? { return Some(Holder(move p)) }", " val r = opt(Node(1))", "opt"), RetOrigin::Unknown);
}

#[test]
fn a_returned_object_modified_through_a_helper_is_judged_by_what_the_helper_stored() {
    // `fill` stores its argument in `h` and returns nothing; `make` returns a freshly allocated `h` that now retains `p`.
    // "The return value is resolved" is not enough: nothing the returned value reaches may be a parameter's origin.
    let src = "fun fill(h: &rw Holder, p: Node) { h.n = move p }\nfun make(p: Node): Holder {\n var h = Holder(Node(0))\n fill(&rw h, move p)\n return move h\n}";
    assert_eq!(run(src, " val r = make(Node(1))\n println(r.n.id)", "make"), RetOrigin::Unknown);
}

#[test]
fn a_closure_that_captures_an_argument_is_not_fresh() {
    let src = "class Cb { f: (i32) -> i32 }\nfun mk(p: Node): Cb { return Cb(move (p) { x -> x + p.id }) }";
    assert_eq!(run(src, " val r = mk(Node(1))\n println(r.f(1))", "mk"), RetOrigin::Unknown);
}

#[test]
fn an_alias_through_a_local_cannot_hide_a_retained_argument() {
    // The frontend rejects the aliasing shape outright (the local would be freed before the holder), which is the existing
    // invariant that keeps it out of the planner; the direct form above is the reachable one.
    let src = format!("{H}fun wrap(p: Node): Holder {{\n val q = move p\n val r = Holder(move q)\n return move r\n}}\nfun main(): i32 {{\n val r = wrap(Node(1))\n println(r.n.id)\n return 0\n}}\n");
    let result = bork::frontend::check(&src);
    assert!(!result.is_ok() && result.diagnostics.iter().any(|d| d.message.contains("freed before the value that stores it")), "{:?}", result.diagnostics);
}

#[test]
fn an_object_built_from_scalars_or_independent_of_its_argument_stays_fresh_or_conservative() {
    // Built only from a scalar: fresh. Built from a *read* of the argument: the analysis cannot follow the read, so unknown.
    assert_eq!(run("fun mk(n: i32): Holder { return Holder(Node(n)) }", " val r = mk(1)\n println(r.n.id)", "mk"), RetOrigin::Fresh);
    assert_eq!(run("fun mk(p: Node): Holder { return Holder(Node(p.id)) }", " val r = mk(Node(1))\n println(r.n.id)", "mk"), RetOrigin::Unknown);
}

#[test]
fn generic_instances_are_judged_separately() {
    let src = "class Node { id: i32 }\nclass W<T> { v: T }\nfun mkw<T>(x: T): W<T> { return W(x) }\nfun main(): i32 {\n val a: W<Node> = mkw(Node(1))\n val b: W<i32> = mkw(2)\n println(a.v.id)\n return b.v\n}\n";
    assert_eq!(origin(src, "mkw<Node>"), RetOrigin::Unknown);
    assert_eq!(origin(src, "mkw<i32>"), RetOrigin::Fresh);
}

#[test]
fn recursive_and_mutually_recursive_functions_are_never_fresh() {
    let fwd = format!("{H}fun a(p: Node, n: i32): Node {{\n if (n == 0) {{ return move p }}\n return b(move p, n - 1)\n}}\nfun b(p: Node, n: i32): Node {{ return a(move p, n) }}\nfun main(): i32 {{\n val r = a(Node(1), 2)\n println(r.id)\n return 0\n}}\n");
    assert_eq!(origin(&fwd, "a"), RetOrigin::Unknown);
    assert_eq!(origin(&fwd, "b"), RetOrigin::Unknown);
    // Even when every path builds its own value, a call result is an unresolved seed in the planner: conservative.
    let own = format!("{H}fun a(n: i32): Node {{\n if (n == 0) {{ return Node(1) }}\n return b(n - 1)\n}}\nfun b(n: i32): Node {{ return a(n) }}\nfun main(): i32 {{\n val r = a(2)\n println(r.id)\n return 0\n}}\n");
    assert_eq!(origin(&own, "a"), RetOrigin::Unknown);
    assert_eq!(origin(&own, "b"), RetOrigin::Unknown);
}

#[test]
fn neutral_planner_builds_never_claim_freshness() {
    // The planner reads the neutral build; if it carried `Fresh` the plan would be feeding on its own verdict.
    let mut result = check(&program("fun make(n: i32): Node { return Node(n) }", " val a = make(1)\n println(a.id)"));
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
    let neutral = bork::mir::build::build_program_neutral(&mono, &result.tcx).expect("builds");
    let final_build = bork::mir::build::build_program(&mono, &result.tcx).expect("builds");
    let origins = |bodies: &[bork::mir::Body]| -> Vec<RetOrigin> {
        bodies.iter().flat_map(|b| b.blocks.iter().filter_map(|k| k.term.as_ref())).filter_map(|t| match &t.kind { TermKind::Call { ret_origin, .. } => Some(*ret_origin), _ => None }).collect()
    };
    assert!(!origins(&neutral).is_empty() && origins(&neutral).iter().all(|o| *o == RetOrigin::Unknown));
    assert!(origins(&final_build).contains(&RetOrigin::Fresh));
}
