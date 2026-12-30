//! Call-result contract (RFC 0008 A5, #390): the planner derives from the callee's return paths whether its result is
//! `Fresh` (built by the callee) or may alias an argument, and the builder copies that into each `Call`. Source -> plan -> MIR.

use std::collections::BTreeSet;

use bork::frontend::check;
use bork::mir::build::build_program;
use bork::mir::plan::{ArenaClass, LifetimeDomain};
use bork::mir::safepoint::verify_executable_with;
use bork::mir::{Operand, RetOrigin, StmtKind, Summaries, TermKind};
use bork::ty::{TyCtx, TyId};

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

// --- #571: the verifier does not honour the planner's `Fresh`, so no verdict may depend on it ---

const P7_CLOSURE: &str = "class N { id: i32 }\nclass Box { n: N }\nfun mk(p: N): Box {\n var out = Box(N(1))\n val f = { -> out = Box(p) }\n f()\n return out\n}\nfun main(): i32 {\n val b = if (true) {\n val n = N(7)\n mk(move n)\n } else { Box(N(0)) }\n return b.n.id\n}\n";
const P7_DIRECT: &str = "class N { id: i32 }\nclass Box { n: N }\nfun mk(p: N): Box { return Box(p) }\nfun main(): i32 {\n val b = if (true) {\n val n = N(7)\n mk(move n)\n } else { Box(N(0)) }\n return b.n.id\n}\n";
/// Accepted closure-mediated counterpart (`out.n = p` keeps `out` in its original arena while `p` flows through the closure).
const P7_CLOSURE_FIELD: &str = "class N { id: i32 }\nclass Box { n: N }\nfun mk(p: N): Box {\n val out = Box(N(1))\n val f = { -> out.n = move p }\n f()\n return out\n}\nfun main(): i32 {\n val b = if (true) {\n val n = N(7)\n mk(move n)\n } else { Box(N(0)) }\n return b.n.id\n}\n";
/// Refused by the verifier as it is (the arena of `N(0)`), so only the finding about the edited arena shows the edit is seen.
const P7_ENVIRONMENT: &str = "class N { id: i32 }\nclass Cb { f: () -> i32 }\nfun mk(p: N): Cb {\n return Cb(move (p) { -> p.id })\n}\nfun main(): i32 {\n val b = if (true) {\n val n = N(7)\n mk(move n)\n } else { mk(N(0)) }\n return b.f()\n}\n";

/// What the executable verifier says when every call of `mk` claims `claim`, and the scoped dynamic arenas of `main`. With `scoped`,
/// the arena of that `N` allocation (in source order) is first made a scoped one, as a wrong plan would.
fn verdict(source: &str, claim: RetOrigin, scoped: Option<usize>) -> (Vec<String>, BTreeSet<u32>) {
    let mut result = check(source);
    assert!(result.is_ok(), "frontend rejected: {:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mut mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
    if let Some(k) = scoped {
        let mut of: Vec<_> = mono.memory_plan.allocations.iter_mut().filter(|a| a.class_name == "N").collect();
        of.sort_by_key(|a| a.allocation_site.start);
        (of[k].class, of[k].lifetime_domain) = (ArenaClass::Dynamic, LifetimeDomain::LexicalScope(0));
    }
    let mut bodies = build_program(&mono, &result.tcx).expect("builds");
    let mut claimed = 0;
    for t in bodies.iter_mut().flat_map(|b| &mut b.blocks).filter_map(|k| k.term.as_mut()) {
        if let TermKind::Call { callee, ret_origin, .. } = &mut t.kind {
            if callee == "mk" {
                *ret_origin = claim;
                claimed += 1;
            }
        }
    }
    assert!(claimed > 0, "no call of `mk`");
    let sums = Summaries::of(&bodies, &result.tcx);
    let found = bodies.iter().flat_map(|b| verify_executable_with(b, &result.tcx, &sums).into_iter().map(move |e| format!("{}: {e}", b.name))).collect();
    let main = bodies.iter().find(|b| b.name == "main").expect("main");
    let arenas = main.blocks.iter().flat_map(|k| &k.stmts).filter_map(|s| match s.kind {
        StmtKind::ArenaCreateDynamic { dst, scoped: true, .. } => Some(dst.0),
        _ => None,
    });
    (found, arenas.collect())
}

#[test]
fn a_parameter_a_closure_puts_into_the_result_is_not_fresh() {
    assert_eq!(origin(P7_CLOSURE, "mk"), RetOrigin::Unknown);
}

#[test]
fn no_verdict_depends_on_a_claim_of_fresh() {
    // (name, program, the `N` whose arena is edited, accepted as it is)
    // `closure` (`P7_CLOSURE`) is a temporary #566 refusal (24 total): `mk$closure0` allocates `Box` in a dynamic arena rooted in `home(_1)`,
    // which `CaptureWrite::InHome` cannot express. Keep it here to prove `Fresh` vs `Unknown` equality and edited-arena detection.
    for (name, source, k, clean) in [("closure", P7_CLOSURE, 1, false), ("closure_field", P7_CLOSURE_FIELD, 1, true), ("direct", P7_DIRECT, 0, true), ("environment", P7_ENVIRONMENT, 0, false)] {
        let (plain, before) = verdict(source, RetOrigin::Unknown, None);
        assert_eq!(plain.is_empty(), clean, "{name}: {plain:?}");
        if name == "closure" {
            assert_eq!(
                plain,
                vec![
                    "mk: bb0: SP: _7 has no proven protection path at the call (its provenance is unknown)",
                    "mk: bb1[3]: SP: _0 has no proven protection path at the safepoint (its provenance is unknown)",
                ],
                "{name}: unexpected #566 refusal shape"
            );
        }
        assert_eq!(verdict(source, RetOrigin::Fresh, None).0, plain, "{name}");
        let (unknown, after) = verdict(source, RetOrigin::Unknown, Some(k));
        let (fresh, _) = verdict(source, RetOrigin::Fresh, Some(k));
        assert_eq!(fresh, unknown, "{name}");
        let edited = after.difference(&before).next().unwrap_or_else(|| panic!("{name}: no arena was edited"));
        assert!(fresh.iter().any(|m| m.contains(&format!("dynamic arena _{edited} "))), "{name}: {fresh:?}");
    }
}

/// Whether a value of `ty` can hold a handle (the planner's `carries`, over the public type queries).
fn carries(tcx: &TyCtx, ty: TyId) -> bool {
    tcx.is_managed_ref(ty)
        || tcx.holds_object(ty)
        || tcx.is_callable(ty)
        || tcx.array_elem(ty).is_some()
        || tcx.vec_elem(ty).is_some()
        || tcx.data(ty).children().into_iter().any(|c| carries(tcx, c))
}

/// One row for each call the planner marks `Fresh`, with what its arguments can hold.
fn claims_of(file: &std::path::Path) -> Vec<String> {
    let mut result = check(&std::fs::read_to_string(file).expect("readable"));
    let (Some(hir), Some(report)) = (result.hir.take(), result.report.take()) else { return Vec::new() };
    let Ok(mono) = bork::mono::monomorphize(&hir, &mut result.tcx, &report) else { return Vec::new() };
    let Ok(bodies) = build_program(&mono, &result.tcx) else { return Vec::new() };
    let tcx = &result.tcx;
    let mut rows = Vec::new();
    for body in &bodies {
        for t in body.blocks.iter().filter_map(|k| k.term.as_ref()) {
            let TermKind::Call { callee, args, ret_origin: RetOrigin::Fresh, .. } = &t.kind else { continue };
            // By the type of the local an argument is read from.
            let types: Vec<TyId> = args.iter().filter_map(Operand::place).map(|p| body.locals[p.local.0 as usize].ty).collect();
            let class = if types.iter().any(|t| carries(tcx, *t)) {
                "handle"
            } else if types.iter().any(|t| tcx.uses_arena_storage(*t)) {
                "text"
            } else {
                "none"
            };
            rows.push(format!("{}\t{}\t{callee}\t{class}", file.display(), body.name));
        }
    }
    rows
}

fn bork_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("a directory").flatten() {
        let path = entry.path();
        if path.is_dir() {
            bork_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "bork") {
            out.push(path);
        }
    }
}

/// #571, for #576: the claims of the corpus, none of which the verifier honours. Rewrites `docs/mir/data/571/fresh.tsv`.
#[test]
#[ignore = "rewrites docs/mir/data/571/fresh.tsv"]
fn fresh_claims_report() {
    let mut files = Vec::new();
    for dir in ["programs", "tests"] {
        bork_files(std::path::Path::new(dir), &mut files);
    }
    files.sort();
    // The compiler recurses deeper than a test thread's default stack allows.
    let rows = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || files.iter().flat_map(|f| claims_of(f)).collect::<Vec<_>>())
        .expect("a thread")
        .join()
        .expect("no panic");
    let of = |class: &str| rows.iter().filter(|r| r.ends_with(class)).count();
    let totals = format!("# claims {}: handle {}, text {}, none {}; honoured 0", rows.len(), of("\thandle"), of("\ttext"), of("\tnone"));
    println!("{totals}");
    std::fs::create_dir_all("docs/mir/data/571").expect("the data directory");
    std::fs::write("docs/mir/data/571/fresh.tsv", format!("{totals}\n# program\tbody\tcallee\targuments\n{}\n", rows.join("\n"))).expect("written");
}
