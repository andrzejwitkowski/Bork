//! What the verification costs: copy into `tests/` of the tree to measure, then
//! `cargo test --release --test cost -- --nocapture`. INPUT names one input, so that the peak memory of the process is that of the input.
//! Prints, per input: bodies, then the medians in ms of the front end up to the MIR, of `Summaries::of`, and of the verification of every body.

use bork::mir::{build::build_program, safepoint::verify_executable_with, Body, Summaries, TermKind};
use bork::ty::TyCtx;
use std::time::Instant;

const RUNS: usize = 9;

fn mir(source: &str) -> (TyCtx, Vec<Body>) {
    let mut c = bork::frontend::check(source);
    assert!(c.is_ok(), "{:?}", c.diagnostics);
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut c.tcx, &report).unwrap();
    let bodies = build_program(&mono, &c.tcx).unwrap();
    (c.tcx, bodies)
}

/// Every sixth program of the corpus that all versions build.
fn corpus() -> Vec<String> {
    fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
            if e.is_dir() { walk(&e, out) } else if e.extension().is_some_and(|x| x == "bork") && !e.to_string_lossy().contains("unrelated_scoped") { out.push(e) }
        }
    }
    let mut files = Vec::new();
    walk(std::path::Path::new("programs/build"), &mut files);
    files.sort();
    files.into_iter().step_by(6).map(|f| std::fs::read_to_string(f).unwrap()).collect()
}

const TEMPLATES: &str = "class N { id: i32 }\nfun leaf(a: Ref<N>, i: i32): Ref<N> { return a }\nfun hop(a: Ref<N>, i: i32): Ref<N> { return leaf(a, i) }\nfun help(a: ArenaRef<N>, i: i32): i32 { return i }\n\
fun conv(a: ArenaRef<N>, i: i32): Ref<N> {\n    if (i > 0) { return conv(a, i - 1) }\n    return a\n}\n\
fun ask(a: ArenaRef<N>, i: i32): Ref<N> {\n    if (help(a, i) > 0) { return ask(a, i - 1) }\n    return a\n}\n\
fun main(): i32 {\n    val x = hop(None, 1)\n    val y = conv(None, 1)\n    val z = ask(None, 1)\n    return 0\n}\n";

/// `n` bodies made of the templates, so that the front end is not measured with them.
fn graph(shape: &str, n: usize) -> (TyCtx, Vec<Body>) {
    let (tcx, t) = mir(TEMPLATES);
    let nodes: Vec<(String, &str, Vec<String>)> = (0..n)
        .map(|k| match shape {
            "chain" if k + 1 < n => (format!("f{k:05}"), "hop", vec![format!("f{:05}", k + 1)]),
            "chain" => (format!("f{k:05}"), "leaf", vec![]),
            "self" => (format!("c{k:05}"), "conv", vec![format!("c{k:05}")]),
            "pairs" => (format!("c{k:05}"), "conv", vec![format!("c{:05}", k ^ 1)]),
            "after" if k < n / 2 => (format!("a{k:05}"), "help", vec![]),
            "after" => (format!("z{k:05}"), "ask", vec![format!("a{:05}", k - n / 2), format!("z{k:05}")]),
            _ => unreachable!(),
        })
        .collect();
    let bodies = nodes.into_iter().map(|(name, template, callees)| {
        let mut b = t.iter().find(|b| b.name == template).unwrap().clone();
        let mut to = callees.into_iter();
        for t in b.blocks.iter_mut().filter_map(|k| k.term.as_mut()) {
            if let TermKind::Call { callee, .. } = &mut t.kind { *callee = to.next().unwrap(); }
        }
        b.name = name;
        b
    });
    let bodies = bodies.collect();
    (tcx, bodies)
}

fn large(kind: &str, n: usize) -> String {
    let lines = |f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    match kind {
        "arithmetic" => format!("fun main(): i32 {{\n    var s = 0\n{}    return s\n}}\n", lines(&|_| "    s = s + 1\n".into())),
        "references" => format!("class N {{\n    id: i32\n    peer: Ref<N>\n}}\nfun f(a: Ref<N>, b: Ref<N>) {{\n    if val (x = a, y = b) {{\n{}    }}\n}}\nfun main(): i32 {{\n    f(None, None)\n    return 0\n}}\n", lines(&|_| "        x.peer = y.peer\n".into())),
        "types" => format!("{}class C {{\n{}}}\nfun g(c: &C): i32 {{ return c.f0.id }}\nfun f(c: &C): i32 {{\n    var s = 0\n{}    return s\n}}\nfun main(): i32 {{\n    val c = C({})\n    return f(&c)\n}}\n", lines(&|k| format!("class L{k} {{ id: i32 }}\n")), lines(&|k| format!("    f{k}: L{k}\n")), "    s = s + g(&c)\n".repeat(200), (0..n).map(|k| format!("L{k}(1)")).collect::<Vec<_>>().join(", ")),
        _ => unreachable!(),
    }
}

#[test]
fn cost() {
    let only = std::env::var("INPUT").ok();
    for (name, n) in [("corpus", 0), ("chain", 1000), ("chain", 4000), ("self", 1000), ("self", 4000), ("pairs", 4000), ("after", 1000), ("after", 4000), ("arithmetic", 2000), ("arithmetic", 8000), ("references", 300), ("references", 1200), ("types", 200), ("types", 800)] {
        let input = format!("{name}{n}");
        if only.as_ref().is_some_and(|o| *o != input) { continue }
        let sources = match name { "corpus" => corpus(), "arithmetic" | "references" | "types" => vec![large(name, n)], _ => vec![] };
        let (mut front, mut contracts, mut verify, mut count) = (vec![], vec![], vec![], 0);
        for _ in 0..RUNS {
            let t = Instant::now();
            let programs = if sources.is_empty() { vec![graph(name, n)] } else { sources.iter().map(|s| mir(s)).collect() };
            front.push(t.elapsed());
            count = programs.iter().map(|p| p.1.len()).sum::<usize>();
            let t = Instant::now();
            let sums: Vec<Summaries> = programs.iter().map(|(tcx, b)| Summaries::of(b, tcx)).collect();
            contracts.push(t.elapsed());
            let t = Instant::now();
            for ((tcx, bodies), s) in programs.iter().zip(&sums) { for b in bodies { assert!(verify_executable_with(b, tcx, s).is_empty(), "{input}: {}", b.name); } }
            verify.push(t.elapsed());
        }
        let ms = |v: &mut Vec<std::time::Duration>| { v.sort(); let f = |d: std::time::Duration| d.as_secs_f64() * 1e3; format!("{:.2} ({:.2}-{:.2})", f(v[RUNS / 2]), f(v[1]), f(v[RUNS - 2])) };
        let peak = std::fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("VmHWM")).unwrap().split_whitespace().nth(1).unwrap().parse::<f64>().unwrap() / 1024.0;
        println!("COST\t{input}\t{count}\t{}\t{}\t{}\t{}", ms(&mut front), ms(&mut contracts), ms(&mut verify), if only.is_some() { format!("{peak:.0}") } else { "-".into() });
    }
}
