//! #530, #536: the work of the analyses between bodies is counted and bounded, for call graphs of several shapes. Many small recursive
//! components are what matters: one large component does not show a scan that is made once per component.

use super::Summaries;
use crate::mir::{Body, TermKind, Work, WORK};
use crate::ty::{TyCtx, TyId};

/// Small bodies the graphs are made of. `hop` and `leaf` take and return a `Ref`; `conv` and `fork` make one out of an `ArenaRef`.
const TEMPLATES: &str = "class N { id: i32 }\n\
fun leaf(a: Ref<N>, i: i32): Ref<N> { return a }\n\
fun hop(a: Ref<N>, i: i32): Ref<N> { return leaf(a, i) }\n\
fun help(a: ArenaRef<N>, i: i32): i32 { return i }\n\
fun conv(a: ArenaRef<N>, i: i32): Ref<N> {\n    if (i > 0) { return conv(a, i - 1) }\n    return a\n}\n\
fun fork(a: ArenaRef<N>, i: i32): Ref<N> {\n    if (i > 0) { return conv(a, i - 1) }\n    if (i < 0) { return conv(a, i) }\n    return a\n}\n\
fun ask(a: ArenaRef<N>, i: i32): Ref<N> {\n    if (help(a, i) > 0) { return ask(a, i - 1) }\n    return a\n}\n\
fun main(): i32 {\n    val x = hop(None, 1)\n    val y = fork(None, 1)\n    val z = ask(None, 1)\n    return 0\n}\n";

fn build(source: &str) -> (TyCtx, Vec<Body>) {
    let mut checked = crate::frontend::check(source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
    (checked.tcx, bodies)
}

/// `(name, template, callees)`: the template under another name, its calls in order going to `callees`.
type Node = (String, &'static str, Vec<String>);

fn graph(templates: &[Body], nodes: Vec<Node>) -> Vec<Body> {
    nodes
        .into_iter()
        .map(|(name, template, callees)| {
            let mut b = templates.iter().find(|b| b.name == template).unwrap().clone();
            b.name = name;
            let mut to = callees.into_iter();
            for t in b.blocks.iter_mut().filter_map(|k| k.term.as_mut()) {
                if let TermKind::Call { callee, .. } = &mut t.kind {
                    *callee = to.next().expect("a callee for every call");
                }
            }
            assert!(to.next().is_none(), "a call for every callee");
            b
        })
        .collect()
}

/// Components of `size` members that adapt, each a ring.
fn rings(n: usize, size: usize) -> Vec<Node> {
    (0..n / size).flat_map(|c| (0..size).map(move |k| (format!("c{c:05}_{k}"), "conv", vec![format!("c{c:05}_{}", (k + 1) % size)]))).collect()
}

/// The shape, its graph of about `n` bodies, how many components drop their premise, and the most analyses of a body.
fn shapes(n: usize) -> Vec<(&'static str, Vec<Node>, usize, usize)> {
    let f = |k: usize| format!("f{k:05}");
    let chain = (0..n).map(|k| if k + 1 < n { (f(k), "hop", vec![f(k + 1)]) } else { (f(k), "leaf", vec![]) }).collect();
    let ring = |template: &'static str| (0..n).map(|k| (f(k), template, vec![f((k + 1) % n)])).collect::<Vec<Node>>();
    // A pair calls itself in a ring, and the next pair.
    let dag = (0..n / 2)
        .flat_map(|c| {
            let at = |c: usize, k: usize| format!("c{c:05}_{k}");
            let first = if c + 1 < n / 2 { (at(c, 0), "fork", vec![at(c, 1), at(c + 1, 0)]) } else { (at(c, 0), "conv", vec![at(c, 1)]) };
            [first, (at(c, 1), "conv", vec![at(c, 0)])]
        })
        .collect();
    // The bodies that do not adapt come first in the order of the names, so their contracts are there when the components are analysed. What a
    // component calls exports a contract for its buffers in Phase C, so the component is analysed there again, first with the premise.
    let after = (0..n / 2).map(|k| (format!("a{k:05}"), "help", vec![])).chain((0..n / 2).map(|k| (format!("z{k:05}"), "ask", vec![format!("a{k:05}"), format!("z{k:05}")]))).collect();
    vec![
        ("a chain", chain, 0, 2),
        ("one component that does not adapt", ring("hop"), 0, 1),
        ("one component that adapts", ring("conv"), 1, 2),
        ("components of one member", rings(n, 1), n, 2),
        ("components of two members", rings(n, 2), n / 2, 2),
        ("components of three members", rings(n, 3), n / 3, 2),
        ("components in a DAG", dag, n / 2, 2),
        ("components after bodies that do not adapt", after, n / 2, 4),
    ]
}

fn measure(bodies: &[Body], tcx: &TyCtx) -> (Summaries, Work) {
    WORK.set(Work::default());
    let sums = Summaries::of(bodies, tcx);
    (sums, WORK.get())
}

fn check(n: usize) {
    let (tcx, templates) = build(TEMPLATES);
    for (shape, nodes, adapting, analyses) in shapes(n) {
        let bodies = graph(&templates, nodes);
        let time = std::time::Instant::now();
        let (sums, w) = measure(&bodies, &tcx);
        let (time, count, stmts) = (time.elapsed(), bodies.len(), bodies.iter().flat_map(|b| &b.blocks).map(|b| b.stmts.len()).sum::<usize>());
        eprintln!("{shape}, {count} bodies with {stmts} statements: {w:?} {time:?}");
        // Twice at most in each phase, and only once more than without the premise if Phase C learns nothing. One analysis steps over a
        // block of these graphs at most three times: two visits, and the report.
        assert!(w.bodies <= analyses * count && w.stmts <= 3 * analyses * stmts, "{shape} {count}: {w:?}");
        assert!(w.members <= 4 * count && w.reruns <= 2 * adapting, "{shape} {count}: {w:?}");
        // An operation looks at one entry. A body has a few of them: its premise, its contract, and the contracts of its callees.
        assert!(w.contract_entries == w.contract_ops && w.contract_ops <= 20 * count, "{shape} {count}: {w:?}");
        let without = bodies.iter().filter(|b| sums.adapts.get(&b.name).is_none()).count();
        let recursive = bodies.iter().filter(|b| b.name.starts_with(['c', 'z']) || shape == "one component that adapts").count();
        assert_eq!(without, recursive, "{shape} {count}: a component that adapts has no contract, every other body has one");
    }
}

#[test]
fn the_work_on_contracts_grows_with_the_bodies_and_not_with_the_contracts_already_there() {
    [12, 120, 1200].into_iter().for_each(check);
}

/// The same for ten times as many: `cargo test --lib scale_tests -- --ignored --nocapture`.
#[test]
#[ignore = "takes a minute without optimization"]
fn the_work_on_twelve_thousand_bodies() {
    check(12_000);
}

#[test]
fn many_calls_of_one_function_look_its_contract_up_once_each() {
    for n in [10, 100, 1000] {
        let calls = "    s = s + get(a)\n".repeat(n);
        let (tcx, bodies) = build(&format!("class N {{ id: i32 }}\nfun get(a: Ref<N>): i32 {{ return 1 }}\nfun main(): i32 {{\n    val a: Ref<N> = N(1)\n    var s = 0\n{calls}    return s\n}}\n"));
        let (_, w) = measure(&bodies, &tcx);
        eprintln!("{n} calls: {w:?}");
        assert!(w.contract_entries == w.contract_ops && w.contract_ops <= 8 * n + 20 && w.bodies <= 4, "{n}: {w:?}");
    }
}

/// #541: an operand that may take over a lease is looked at once. The lines are put into a finished body, because the front end and the lease pass need too
/// much memory for this many (#537); they are wrong, so the lease pass does not run.
#[test]
fn an_operand_that_takes_a_lease_is_looked_at_once() {
    use crate::mir::{Operand, Rvalue, StmtKind};
    let (tcx, bodies) = build("class N { id: i32 }\nfun main(): i32 {\n    val a: Ref<N> = N(1)\n    val b = a\n    val n = 1\n    val m = n\n    return n\n}\n");
    let main = bodies.iter().find(|b| b.name == "main").unwrap();
    let named = |name: &str| crate::mir::Place::local(super::Local(main.locals.iter().position(|l| l.name.as_deref() == Some(name)).unwrap() as u32));
    let looked_at = |to: &str, from: &str, n: usize| {
        let mut body = main.clone();
        let line = crate::mir::Statement { kind: StmtKind::Assign(named(to), Rvalue::Use(Operand::Copy(named(from)))), ..body.blocks[0].stmts[0].clone() };
        let end = body.blocks[0].stmts.len() - 2;
        body.blocks[0].stmts.splice(end..end, vec![line; n]);
        WORK.set(Work::default());
        let found = crate::mir::verify::verify_with(&body, &tcx, &Summaries::default());
        (WORK.get().takes, found.iter().filter(|m| m.message.contains("takes over the lease")).count())
    };
    for n in [100, 1000, 10_000] {
        let (none, _) = looked_at("b", "a", 0);
        assert_eq!(looked_at("b", "a", n), (none + n, n), "copies of a reference");
        assert_eq!(looked_at("m", "n", n), (none + n, 0), "copies of a number");
    }
}

/// A flow whose two types are one is not looked into, however large the type is; arithmetic looks at the type of its result.
#[test]
fn the_flows_of_a_body_are_compared_once_and_equal_types_are_not_walked() {
    for n in [10, 100, 1000] {
        // One class with `n / 5` fields, each of a class of its own.
        let wide = n / 5;
        let classes: String = (0..wide).map(|k| format!("class L{k} {{ id: i32 }}\n")).collect::<String>() + "class C {\n" + &(0..wide).map(|k| format!("    f{k}: L{k}\n")).collect::<String>() + "}\n";
        let value = (0..wide).map(|k| format!("L{k}(1)")).collect::<Vec<_>>().join(", ");
        let copies: String = (0..100).map(|k| format!("    val v{} = v{k}\n", k + 1)).collect();
        for (shape, source, types) in [
            ("a type of many classes", format!("{classes}fun f(v0: &C): i32 {{\n{copies}    return v100.f0.id\n}}\nfun main(): i32 {{\n    val c = C({value})\n    return f(&c)\n}}\n"), 0),
            ("arithmetic", format!("fun main(): i32 {{\n    var s = 0\n{}    return s\n}}\n", "    s = s + 1\n".repeat(n)), 1),
        ] {
            let (tcx, bodies) = build(&source);
            let sums = Summaries::of(&bodies, &tcx);
            for b in &bodies {
                let size = b.blocks.iter().map(|k| k.stmts.len() + 1).sum::<usize>();
                WORK.set(Work::default());
                assert!(crate::mir::verify::verify_with(b, &tcx, &sums).is_empty());
                let w = WORK.get();
                eprintln!("{shape} {n}, {} with {size} statements: {w:?}", b.name);
                assert!(w.flows <= size && w.flow_types <= types * w.flows, "{shape} {n}: {w:?}");
            }
        }
    }
}

/// Two types that differ only at the bottom, `depth` levels down: a closure and the function type of its signature, or two that do not fit.
fn towers(tcx: &mut TyCtx, depth: usize, shape: &str, fit: bool) -> (TyId, TyId) {
    use crate::ty::ClosureKind::Fn;
    let int = tcx.prim_id(crate::hir::Prim::I32);
    let (mut a, mut b) = (tcx.closure(vec![], int, Fn, false, vec![]), tcx.func_of(Fn, vec![], if fit { int } else { tcx.prim_id(crate::hir::Prim::Bool) }));
    for _ in 0..depth {
        // `shared`: every level uses the one below three times, so there are 3^depth ways down and `depth` types.
        [a, b] = [a, b].map(|x| if shape == "shared" { tcx.func_of(Fn, vec![x, x], x) } else { tcx.array(x, 2) });
    }
    (a, b)
}

#[test]
fn a_pair_of_types_is_looked_into_once_however_deep_and_however_shared() {
    use crate::mir::verify::{compatible, Agreed};
    let mut tcx = build("fun main() {}\n").0;
    let mut compare = |depth, shape, fit, agreed: &mut Agreed| {
        let (a, b) = towers(&mut tcx, depth, shape, fit);
        WORK.set(Work::default());
        assert_eq!(compatible(&tcx, a, b, agreed), fit, "{shape} {depth}");
        assert!(compatible(&tcx, a, a, agreed) && compatible(&tcx, b, b, agreed), "one type is not looked into");
        let pairs = WORK.get().type_pairs;
        assert_eq!(compatible(&tcx, a, b, agreed), fit, "{shape} {depth}, asked again");
        assert!(if fit { WORK.get().type_pairs == pairs } else { agreed.is_empty() }, "only what fits is remembered");
        pairs
    };
    for depth in [10, 100, 1000, 10_000] {
        for shape in ["nested", "shared"] {
            for fit in [true, false] {
                let pairs = compare(depth, shape, fit, &mut Agreed::new());
                eprintln!("{shape} {depth} fit={fit}: {pairs} pairs");
                // The result types are one more pair if they are not one type.
                assert!(pairs <= depth + 1 + usize::from(!fit), "{shape} {depth}: {pairs}");
            }
        }
    }
}

/// `n` flows of one pair of compatible types in a body look into it once; `n` flows of one type never do.
#[test]
fn a_body_compares_a_pair_of_types_once_for_all_its_flows() {
    use crate::mir::{Operand, Rvalue, StmtKind};
    let (mut tcx, bodies) = build("fun main(): i32 {\n    var x = 0\n    x = x + 1\n    return x\n}\n");
    // Small enough that a comparison without a memory (3^depth) fails here and does not hang.
    let depth = 8;
    let (a, b) = towers(&mut tcx, depth, "shared", true);
    let main = bodies.iter().find(|b| b.name == "main").unwrap();
    let sums = Summaries::default();
    for n in [10, 100, 1000] {
        for (from, to, pairs) in [(a, b, depth + 1), (b, b, 0)] {
            let mut body = main.clone();
            let at = body.locals.len() as u32;
            body.locals.extend([from, to].map(|ty| crate::mir::LocalDecl { ty, kind: crate::mir::LocalKind::Val, name: None, region: crate::mir::RegionId(0) }));
            let (x, y) = (crate::mir::Place::local(super::Local(at)), crate::mir::Place::local(super::Local(at + 1)));
            let flow = crate::mir::Statement { kind: StmtKind::Assign(y, Rvalue::Use(Operand::Copy(x))), ..body.blocks[0].stmts[0].clone() };
            let end = body.blocks[0].stmts.len() - 1;
            body.blocks[0].stmts.splice(end..end, vec![flow; n]);
            WORK.set(Work::default());
            let found = crate::mir::verify::verify_with(&body, &tcx, &sums);
            assert!(found.iter().all(|m| !m.message.contains("flows into")), "{found:?}");
            let w = WORK.get();
            assert!(w.flows >= n && w.type_pairs == pairs, "{n}: {w:?}");
        }
    }
}

/// Instances that meet in a flow share a name, and so does what they hold in one field: `inner` is given a `Wrap<() -> i32>`, and the `P<() -> i32>` in it is a
/// type no flow has on its own. `Q` is made with callables that never meet, `R` with two groups of them that do not meet each other.
#[test]
fn instances_a_flow_takes_for_each_other_share_a_name_and_so_does_what_they_hold() {
    use std::collections::{BTreeMap, BTreeSet};
    let source = "class P<T> { f: T }\nclass Wrap<T> { p: ArenaRef<P<T>> }\nclass Q<T> { f: T }\nclass R<T> { f: T }\nfun inner(w: &Wrap<() -> i32>) {}\nfun any<T>(q: &Q<T>) {}\nfun one(r: &R<() -> i32>) {}\nfun other(r: &R<FnMut() -> i32>) {}\n\
fun main() {\n    val w = Wrap(P({ -> 1 }))\n    inner(&w)\n    val a = Q({ -> 1 })\n    val b = Q({ -> 2 })\n    val c: Q<() -> i32> = Q({ -> 3 })\n    any(&a)\n    any(&b)\n    any(&c)\n\
    val d = R({ -> 4 })\n    val e = R({ -> 5 })\n    val g = R({ -> 6 })\n    one(&d)\n    one(&e)\n    other(&g)\n}\n";
    let (tcx, bodies) = build(source);
    let views = Summaries::of(&bodies, &tcx).views;
    // The groups of a class, as the sizes and whether each holds the function type its name says.
    let groups = |class: &str| {
        let mut of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        views.iter().filter(|(k, _)| k.starts_with(class)).for_each(|(k, v)| of.entry(v).or_default().push(k));
        of.into_values().map(|g| (g.len(), g.iter().any(|n| n.contains("FnMut")))).collect::<BTreeSet<_>>()
    };
    assert_eq!((groups("P<"), groups("Wrap<")), (BTreeSet::from([(2, false)]), BTreeSet::from([(2, false)])), "{views:?}");
    assert_eq!((groups("Q<"), groups("R<")), (BTreeSet::new(), BTreeSet::from([(3, false), (2, true)])), "{views:?}");
}

/// #533 (E2b) PR 3: scaling counters for addressed captures (`addr_edges`, `addr_grow`, `addr_joins`, `addr_checks`, `addr_lex_max`).
fn addr_program(shape: &str, n: usize) -> String {
    match shape {
        "no_captures" => {
            let mut body = "class N { id: i32 }\nfun main(): i32 {\n    var s = 0\n".to_string();
            for _ in 0..n {
                body.push_str("    s = s + 1\n");
            }
            body.push_str("    return s\n}\n");
            body
        }
        "independent" => {
            let mut body = "class N { id: i32 }\nfun main(): i32 {\n    val k: ArenaRef<N> = N(1)\n".to_string();
            for i in 0..n {
                body.push_str(&format!("    var v{i}: ArenaRef<N> = None\n    val f{i} = {{ -> v{i} = k }}\n    f{i}()\n"));
            }
            body.push_str("    return if val x = v0 { x.id } else { 0 }\n}\n");
            body
        }
        "chain" => {
            let mut body = "class N { id: i32 }\nfun main(): i32 {\n    val k: ArenaRef<N> = N(1)\n".to_string();
            for i in 0..n {
                body.push_str(&format!("    var v{i}: ArenaRef<N> = None\n"));
            }
            body.push_str(&format!("    v{} = k\n", n - 1));
            for i in (0..n - 1).rev() {
                body.push_str(&format!("    val f{i} = {{ -> v{i} = v{} }}\n    f{i}()\n", i + 1));
            }
            body.push_str("    return if val x = v0 { x.id } else { 0 }\n}\n");
            body
        }
        "cycle" => {
            let mut body = "class N { id: i32 }\nfun main(): i32 {\n    val k: ArenaRef<N> = N(1)\n".to_string();
            for i in 0..n {
                body.push_str(&format!("    var v{i}: ArenaRef<N> = None\n"));
            }
            body.push_str("    v0 = k\n");
            for i in 0..n {
                let next = (i + 1) % n;
                body.push_str(&format!("    val f{i} = {{ -> v{i} = v{next} }}\n    f{i}()\n"));
            }
            body.push_str("    return if val x = v0 { x.id } else { 0 }\n}\n");
            body
        }
        "reads" => {
            let mut body = "class N { id: i32 }\nfun main(): i32 {\n    var v: ArenaRef<N> = N(1)\n    var s = 0\n    val f = { -> v = None }\n".to_string();
            for _ in 0..n {
                body.push_str("    s = s + (if val x = v { x.id } else { 0 })\n");
            }
            body.push_str("    f()\n    return s\n}\n");
            body
        }
        "calls" => {
            let mut body = "class N { id: i32 }\nfun id(x: ArenaRef<N>): i32 { return if val y = x { y.id } else { 0 } }\nfun main(): i32 {\n    var v: ArenaRef<N> = N(1)\n    var s = 0\n    val f = { -> v = None }\n".to_string();
            for _ in 0..n {
                body.push_str("    s = s + id(v)\n");
            }
            body.push_str("    f()\n    return s\n}\n");
            body
        }
        _ => unreachable!("{shape}"),
    }
}

fn check_addr_scale(n: usize) {
    for shape in ["no_captures", "independent", "chain", "cycle", "reads", "calls"] {
        // `mir::plan` (outside PR 3 scope) is cubic on a 1000-closure source cycle, and `#537` is quadratic on 1000 `if val` reads.
        if (shape == "cycle" || shape == "reads") && n > 100 {
            continue;
        }
        let t0 = std::time::Instant::now();
        let (tcx, bodies) = build(&addr_program(shape, n));
        let t1 = t0.elapsed();
        WORK.set(Work::default());
        let sums = Summaries::of(&bodies, &tcx);
        let t2 = t0.elapsed();
        let ws = WORK.get();
        let main = bodies.iter().find(|b| b.name == "main").unwrap();
        WORK.set(Work::default());
        let errs = crate::mir::safepoint::verify_executable_with(main, &tcx, &sums);
        let t3 = t0.elapsed();
        assert!(errs.is_empty(), "{shape} {n}: {errs:?}");
        let w = WORK.get();
        eprintln!(
            "ADDR\t{shape}\t{n}\tbuild={t1:?}\tsums={:?}\tverify={:?}\tverify_edges={}\tverify_grow={}\tverify_joins={}\tverify_checks={}\tverify_lex_max={}\ttotal_grow={}\ttotal_checks={}",
            t2 - t1, t3 - t2,
            w.addr_edges, w.addr_grow, w.addr_joins, w.addr_checks, w.addr_lex_max,
            ws.addr_grow + w.addr_grow, ws.addr_checks + w.addr_checks
        );
        if shape == "no_captures" {
            assert_eq!((w.addr_edges, w.addr_grow, w.addr_joins, w.addr_checks, w.addr_lex_max), (0, 0, 0, 0, 0));
            assert_eq!((ws.addr_edges, ws.addr_grow, ws.addr_joins, ws.addr_checks, ws.addr_lex_max), (0, 0, 0, 0, 0));
        }
        if shape == "independent" {
            assert!(w.addr_grow <= 2 * n, "independent {n}: verify addr_grow={}", w.addr_grow);
        }
    }
}

#[test]
fn addressed_work_scales_and_is_zero_without_captures() {
    for n in [100, 1000] {
        check_addr_scale(n);
    }
}

#[test]
#[ignore = "10 000 scale row; may hit #537 memory limit"]
fn addressed_work_at_ten_thousand() {
    check_addr_scale(10_000);
}

/// #573 PR 2: signature-class contract scaling, inactive zero-cost check, and N-regions × N-closures measurement.
fn env_contract_source(shape: &str, n: usize) -> String {
    match shape {
        "n_closures_one_sig" => {
            let mut s = "fun main(): i32 {\n    var acc = 0\n".to_string();
            for i in 0..n {
                s.push_str(&format!("    val f{i} = {{ -> {i} }}\n"));
            }
            s.push_str("    val g: () -> i32 = f0\n    acc = g()\n    return acc\n}\n");
            s
        }
        "n_funcs_with_closure" => {
            let mut s = String::new();
            for i in 0..n {
                s.push_str(&format!("fun f{i}(k: i32): i32 {{ val c = move (k) {{ -> k + {i} }}\n return c() }}\n"));
            }
            s.push_str("fun main(): i32 {\n    var acc = 0\n");
            for i in 0..n {
                s.push_str(&format!("    acc = acc + f{i}(1)\n"));
            }
            s.push_str("    return acc\n}\n");
            s
        }
        "chain_returned_closures" => {
            let mut s = "fun c0(k: i32): () -> i32 { return move (k) { -> k } }\n".to_string();
            for i in 1..n {
                s.push_str(&format!("fun c{i}(k: i32): () -> i32 {{ return c{}(k) }}\n", i - 1));
            }
            s.push_str(&format!("fun main(): i32 {{ val f = c{}(5)\n return f() }}\n", n - 1));
            s
        }
        "class_cycle" => {
            let mut s = "fun apply(cb: () -> i32): i32 { return cb() }\n".to_string();
            for i in 0..n {
                s.push_str(&format!("fun r{i}(k: i32): () -> i32 {{ return move (k) {{ -> apply(move (k) {{ -> k + {i} }}) }} }}\n"));
            }
            s.push_str("fun main(): i32 {\n    var acc = 0\n");
            for i in 0..n {
                s.push_str(&format!("    val f{i} = r{i}(5)\n    acc = acc + f{i}()\n"));
            }
            s.push_str("    return acc\n}\n");
            s
        }
        "inactive" => {
            let mut s = String::new();
            for i in 0..n {
                s.push_str(&format!("fun p{i}(x: i32): i32 {{ return x + {i} }}\n"));
            }
            s.push_str("fun main(): i32 { return p0(1) }\n");
            s
        }
        "n_regions_n_closures" => {
            let mut s = "fun main(): i32 {\n    var acc = 0\n".to_string();
            for i in 0..n {
                s.push_str(&format!("    val k{i} = {i}\n    val f{i} = move (k{i}) {{ -> k{i} }}\n    if (acc >= 0) {{\n        acc = acc + f{i}()\n"));
            }
            for _ in 0..n {
                s.push_str("    }\n");
            }
            s.push_str("    return acc\n}\n");
            s
        }
        _ => unreachable!("{shape}"),
    }
}

#[test]
fn envs_contract_and_region_scaling() {
    for (shape, sizes) in [
        ("inactive", [100usize, 1000].as_slice()),
        ("n_funcs_with_closure", [100, 1000].as_slice()),
        ("chain_returned_closures", [100, 1000].as_slice()),
        ("class_cycle", [100, 300].as_slice()),
        ("n_regions_n_closures", [20, 60].as_slice()),
    ] {
        for &n in sizes {
            let (tcx, bodies) = build(&env_contract_source(shape, n));
            super::envs::ENV_REGION_SCANS.with(|c| c.set(0));
            let t0 = std::time::Instant::now();
            let sums = Summaries::of(&bodies, &tcx);
            let dt = t0.elapsed();
            let st = sums.envs.borrow().stats;
            let scans = super::envs::ENV_REGION_SCANS.with(std::cell::Cell::get);
            eprintln!("ENVSCALE\t{shape}\t{n}\tactive={}\tclosures={}\tclasses={}\tcommits={}\treruns={}\trounds={}\tmeta_builds={}\tregion_scans={scans}\ttime={dt:?}",
                st.active, st.closures, st.classes, st.commits, st.reruns, st.rounds, st.meta_builds);
            if shape == "inactive" {
                assert_eq!((st.active, st.meta_builds, scans), (0, 0, 0));
            }
            if matches!(shape, "n_funcs_with_closure" | "chain_returned_closures") {
                assert_eq!(st.reruns, 0, "{shape} {n}: {st:?}");
                assert_eq!(st.classes, 1, "{shape} {n}: {st:?}");
            }
            if shape == "class_cycle" {
                assert!(st.reruns <= 4 * n, "{shape} {n}: {st:?}");
            }
        }
    }
}

#[test]
fn envs_region_exit_three_axes_scaling() {
    let gen = |r: usize, c: usize, interleaved: bool| {
        let mut s = "class N { id: i32 }\nfun main(): i32 {\n    var acc = 0\n".to_string();
        if interleaved {
            for i in 0..r {
                s.push_str(&format!("    val k{i} = {i}\n    val f{i} = move (k{i}) {{ -> k{i} }}\n    if (acc >= 0) {{\n        acc = acc + f{i}()\n"));
            }
            for _ in 0..r {
                s.push_str("    }\n");
            }
        } else {
            for i in 0..c {
                s.push_str(&format!("    val k{i} = {i}\n    val f{i} = move (k{i}) {{ -> k{i} }}\n"));
            }
            for i in 0..r {
                s.push_str(&format!("    if (acc >= 0) {{\n        val n{i} = N({i})\n        acc = acc + n{i}.id + f0()\n"));
            }
            for _ in 0..r {
                s.push_str("    }\n");
            }
            for i in 0..c {
                s.push_str(&format!("    acc = acc + f{i}()\n"));
            }
        }
        s.push_str("    return acc\n}\n");
        s
    };
    for (label, r, c, inter) in [
        ("both_20", 20, 20, true),
        ("both_40", 40, 40, true),
        ("fixR10_C10", 10, 10, false),
        ("fixR10_C30", 10, 30, false),
        ("varR10_C10", 10, 10, false),
        ("varR30_C10", 30, 10, false),
    ] {
        let (tcx, bodies) = build(&gen(r, c, inter));
        super::envs::ENV_REGION_SCANS.with(|x| x.set(0));
        super::envs::ENV_REGION_EXIT_RUNS.with(|x| x.set(0));
        let t0 = std::time::Instant::now();
        let _sums = Summaries::of(&bodies, &tcx);
        let dt = t0.elapsed();
        let scans = super::envs::ENV_REGION_SCANS.with(std::cell::Cell::get);
        let ex_runs = super::envs::ENV_REGION_EXIT_RUNS.with(std::cell::Cell::get);
        // `Envs::RegionExit` itself is strictly O(V * D) per visit (here V <= 2*C, D <= 3);
        // the extra O(R) factor on nested `if`s comes from pre-existing FIFO `certify::solve` waves.
        assert!(ex_runs > 0);
        assert!(scans <= 4 * ex_runs * (2 * c), "{label}: scans={scans} ex_runs={ex_runs} c={c}");
        eprintln!("ENV3AXIS\t{label}\tR={r}\tC={c}\tex_runs={ex_runs}\tscans={scans}\ttime={dt:?}");
    }
}

fn vm_hwm_kb() -> usize {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("VmHWM:")?.split_whitespace().next()?.parse().ok()))
        .unwrap_or(0)
}

fn worklist_shape_source(shape: &str, n: usize) -> String {
    match shape {
        "both" => {
            let mut s = "class N { id: i32 }\nfun main(): i32 {\n    var acc = 0\n".to_string();
            for i in 0..n {
                s.push_str(&format!("    val k{i} = {i}\n    val f{i} = move (k{i}) {{ -> k{i} }}\n    if (acc >= 0) {{\n        acc = acc + f{i}()\n"));
            }
            for _ in 0..n {
                s.push_str("    }\n");
            }
            s.push_str("    return acc\n}\n");
            s
        }
        "fixR" => {
            let mut s = "class N { id: i32 }\nfun main(): i32 {\n    var acc = 0\n".to_string();
            for i in 0..n {
                s.push_str(&format!("    val k{i} = {i}\n    val f{i} = move (k{i}) {{ -> k{i} }}\n"));
            }
            for i in 0..10 {
                s.push_str(&format!("    if (acc >= 0) {{\n        val n{i} = N({i})\n        acc = acc + n{i}.id + f0()\n"));
            }
            for _ in 0..10 {
                s.push_str("    }\n");
            }
            for i in 0..n {
                s.push_str(&format!("    acc = acc + f{i}()\n"));
            }
            s.push_str("    return acc\n}\n");
            s
        }
        "varR" => {
            let mut s = "class N { id: i32 }\nfun main(): i32 {\n    var acc = 0\n".to_string();
            for i in 0..10 {
                s.push_str(&format!("    val k{i} = {i}\n    val f{i} = move (k{i}) {{ -> k{i} }}\n"));
            }
            for i in 0..n {
                s.push_str(&format!("    if (acc >= 0) {{\n        val n{i} = N({i})\n        acc = acc + n{i}.id + f0()\n"));
            }
            for _ in 0..n {
                s.push_str("    }\n");
            }
            for i in 0..10 {
                s.push_str(&format!("    acc = acc + f{i}()\n"));
            }
            s.push_str("    return acc\n}\n");
            s
        }
        "branch_chain" => {
            let mut s = "class N { id: i32 }\nfun main(): i32 {\n    var acc = 0\n".to_string();
            for i in 0..n {
                s.push_str(&format!(
                    "    val k{i} = {i}\n    val f{i} = move (k{i}) {{ -> k{i} }}\n    if (acc >= {i}) {{\n        val a{i} = N({i})\n        acc = acc + a{i}.id + f{i}()\n    }} else if (acc >= 0) {{\n        val b{i} = N({i})\n        acc = acc + b{i}.id\n    }} else {{\n        acc = acc + 1\n    }}\n"
                ));
            }
            s.push_str("    return acc\n}\n");
            s
        }
        "nested_loops" => {
            let s = "class N { id: i32 }\nfun main(): i32 {\n    var acc = 0\n    var i = 0\n    while (i < 3) {\n        var j = 0\n        val k = i\n        val f = move (k) { -> k }\n        while (j < 3) {\n            val n = N(j)\n            acc = acc + n.id + f()\n            j = j + 1\n        }\n        i = i + 1\n    }\n    return acc\n}\n".to_string();
            let _ = n;
            s
        }
        _ => unreachable!("{shape}"),
    }
}

/// Runs one `(VARIANT, SHAPE, N)` case in its own process for clean per-case `VmHWM` and counters (#625).
#[test]
#[ignore = "driven by env vars VARIANT=A|B|C|D SHAPE=... N=..."]
fn solve_worklist_bench_one() {
    use super::certify::{order_guard, solve_stats, solve_stats_reset, QueueOrder};
    let variant = std::env::var("VARIANT").unwrap_or_else(|_| "A".into());
    let shape = std::env::var("SHAPE").unwrap_or_else(|_| "both".into());
    let n: usize = std::env::var("N").unwrap_or_else(|_| "20".into()).parse().unwrap();
    let order = match variant.as_str() {
        "A" => QueueOrder::Fifo,
        "B" => QueueOrder::FifoDedup,
        "C" => QueueOrder::Rpo,
        "D" => QueueOrder::RpoDedup,
        other => panic!("unknown VARIANT={other}"),
    };
    let src = worklist_shape_source(&shape, n);
    let mut c = crate::frontend::check(&src);
    if !c.is_ok() {
        eprintln!("WLBENCH\t{variant}\t{shape}\t{n}\tBLOCKED\tfrontend:{:?}", c.diagnostics.first());
        return;
    }
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let mono = match crate::mono::monomorphize(&hir, &mut c.tcx, &report) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("WLBENCH\t{variant}\t{shape}\t{n}\tBLOCKED\tmono:{e:?}");
            return;
        }
    };
    let bodies = match crate::mir::build::build_program(&mono, &c.tcx) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("WLBENCH\t{variant}\t{shape}\t{n}\tBLOCKED\tbuild:{e:?}");
            return;
        }
    };
    let _g = order_guard(order);
    solve_stats_reset();
    super::envs::ENV_REGION_EXIT_RUNS.with(|x| x.set(0));
    super::envs::ENV_REGION_SCANS.with(|x| x.set(0));
    let t0 = std::time::Instant::now();
    let _sums = Summaries::of(&bodies, &c.tcx);
    let dt_ms = t0.elapsed().as_secs_f64() * 1e3;
    let st = solve_stats();
    let ex_runs = super::envs::ENV_REGION_EXIT_RUNS.with(std::cell::Cell::get);
    let scans = super::envs::ENV_REGION_SCANS.with(std::cell::Cell::get);
    let rss_kb = vm_hwm_kb();
    eprintln!(
        "WLBENCH\t{variant}\t{shape}\t{n}\tOK\ttime_ms={dt_ms:.3}\tenq={}\treq_att={}\tdup_skip={}\tdeq={}\tmax_q={}\tjoins={}\tj_chg={}\teq_skip={}\tex_runs={ex_runs}\tscans={scans}\trss_kb={rss_kb}",
        st.enqueues,
        st.requeue_attempts,
        st.dup_skips,
        st.dequeues,
        st.max_queue_len,
        st.joins,
        st.joins_changed,
        st.edge_eq_skips,
    );
}

#[test]
fn solve_worklist_variants_agree_and_handle_edge_cases() {
    use super::certify::{order_guard, solve, solve_stats, solve_stats_reset, QueueOrder};
    use super::Report;
    use crate::mir::BlockId;
    use std::borrow::Cow;
    use std::collections::BTreeMap;

    let orders = [
        QueueOrder::Fifo,
        QueueOrder::FifoDedup,
        QueueOrder::Rpo,
        QueueOrder::RpoDedup,
        QueueOrder::Lifo,
        QueueOrder::Random(1),
        QueueOrder::Random(7),
        QueueOrder::Random(42),
    ];

    // 1. Synthetic CFG with self-loop (bb0 -> bb0), multi-predecessor join (bb2), back-edge (bb2 -> bb9),
    // non-sequential BlockIds (bb9, bb5), and unreachable bb4.
    let succs = |bi: usize| match bi {
        0 => vec![BlockId(0), BlockId(9), BlockId(5)],
        9 => vec![BlockId(2)],
        5 => vec![BlockId(2)],
        2 => vec![BlockId(9)],
        4 => vec![BlockId(2)], // unreachable
        _ => vec![],
    };
    let step = |bi: usize, st: &mut u32, _: &mut Report| {
        if bi == 0 && *st < 3 {
            *st |= 1 << 0; // self-loop triggers second visit of bb0
        }
        if bi == 9 {
            *st |= 1 << 1;
        }
        if bi == 5 {
            *st |= 1 << 2;
        }
        if bi == 2 {
            *st |= 1 << 3;
        }
    };
    fn edges<'a>(bi: usize, st: &'a u32) -> Vec<Option<Cow<'a, u32>>> {
        match bi {
            0 => vec![Some(Cow::Owned(*st | (1 << 4))), Some(Cow::Borrowed(st)), Some(Cow::Borrowed(st))],
            9 | 5 => vec![Some(Cow::Borrowed(st))],
            2 => vec![Some(Cow::Owned(*st | (1 << 5)))],
            _ => vec![],
        }
    }
    let join = |a: &u32, b: &u32| *a | *b;
    let mut base_sol = None;
    for order in orders {
        let _g = order_guard(order);
        solve_stats_reset();
        let sol = solve(0u32, &succs, &step, &edges, &join);
        assert!(sol.get(4).is_none(), "{order:?}: unreachable block must never be solved");
        let map: BTreeMap<usize, u32> = sol.iter().map(|(k, &v)| (k, v)).collect();
        // Self-loop must re-enqueue bb0 after popping and propagate bit 4 into bb0, bb9, bb5, and bb2.
        assert_eq!(map[&0] & (1 << 4), 1 << 4, "{order:?}: self-loop did not re-enqueue bb0");
        assert_eq!(map[&2] & (1 << 4), 1 << 4, "{order:?}: self-loop bit missing at join bb2");
        match &base_sol {
            None => base_sol = Some(map),
            Some(b) => assert_eq!(&map, b, "{order:?}: synthetic CFG fixpoint mismatch"),
        }
    }

    // 2. Full Bork programs across all 8 orders (`both`, `branch_chain`, `nested_loops`).
    for (shape, n) in [("both", 20usize), ("branch_chain", 15), ("nested_loops", 1)] {
        let (tcx, bodies) = build(&worklist_shape_source(shape, n));
        let mut baseline = None;
        let mut fifo_deq = 0usize;
        for order in orders {
            let _g = order_guard(order);
            solve_stats_reset();
            let res = crate::mir::safepoint::verify_program(bodies.clone(), &tcx).map(|_| ()).map_err(|r| (r.function, r.errors));
            assert!(res.is_ok(), "{shape} {order:?}: {res:?}");
            let st = solve_stats();
            if order == QueueOrder::Fifo {
                fifo_deq = st.dequeues;
            }
            if matches!(order, QueueOrder::FifoDedup | QueueOrder::RpoDedup) {
                assert_eq!(st.enqueues + st.dup_skips, st.requeue_attempts, "{shape} {order:?}: {st:?}");
            }
            if shape == "both" && order == QueueOrder::Rpo {
                assert!(st.dequeues * 2 < fifo_deq, "{shape} Rpo did not halve dequeues: {} vs {fifo_deq}", st.dequeues);
            }
            if shape == "both" && order == QueueOrder::RpoDedup {
                // On acyclic `both`, RPO + dedup visits each reachable block once per pass with zero wasted joins.
                assert!(st.dequeues * 3 < fifo_deq, "{shape} RpoDedup did not cut dequeues by >3x: {} vs {fifo_deq}", st.dequeues);
                assert_eq!(st.joins, st.joins_changed, "{shape} RpoDedup wasted joins: {st:?}");
                assert!(st.dup_skips > 0, "{shape} RpoDedup must deduplicate merge blocks: {st:?}");
            }
            match &baseline {
                None => baseline = Some(res),
                Some(b) => assert_eq!(&res, b, "{shape} {order:?}"),
            }
        }
    }

    // 3. Permanent counter-based scaling bound for RPO + dedup on `both` (`N = 20, 60`).
    let _g = order_guard(QueueOrder::RpoDedup);
    for n in [20usize, 60] {
        let (tcx, bodies) = build(&worklist_shape_source("both", n));
        solve_stats_reset();
        let _sums = Summaries::of(&bodies, &tcx);
        let st = solve_stats();
        assert!(st.dequeues <= 8 * n + 20, "both {n}: non-linear dequeues {st:?}");
        assert_eq!(st.joins, st.joins_changed, "both {n}: wasted joins {st:?}");
        assert_eq!(st.joins, 2 * n, "both {n}: expected 2*n joins, got {st:?}");
    }
}
