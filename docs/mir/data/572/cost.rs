//! The cost of the analyses (#572), from `../569/cost.rs`: besides `Summaries::of` with the verification, object lifetimes (`mir::escape`) and the
//! memory plan, each measured on its own. `measure.sh` copies this into `tests/` and runs it. One line per measurement: `COST input what median-ms`.

use bork::mir::{build::build_program, escape, plan::derive_memory_plan, safepoint::verify_executable_with, Body, Summaries, TermKind};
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

const TEMPLATES: &str = "class N { id: i32 }\nfun leaf(a: Ref<N>, i: i32): Ref<N> { return a }\nfun hop(a: Ref<N>, i: i32): Ref<N> { return leaf(a, i) }\n\
fun conv(a: ArenaRef<N>, i: i32): Ref<N> {\n    if (i > 0) { return conv(a, i - 1) }\n    return a\n}\n\
fun main(): i32 {\n    val x = hop(None, 1)\n    val y = conv(None, 1)\n    return 0\n}\n";

fn graph(shape: &str, n: usize) -> (TyCtx, Vec<Body>) {
    let (tcx, t) = mir(TEMPLATES);
    let bodies = (0..n).map(|k| {
        let (name, template, callee) = match shape {
            "chain" if k + 1 < n => (format!("f{k:05}"), "hop", Some(format!("f{:05}", k + 1))),
            "chain" => (format!("f{k:05}"), "leaf", None),
            _ => (format!("c{k:05}"), "conv", Some(format!("c{k:05}"))),
        };
        let mut b = t.iter().find(|b| b.name == template).unwrap().clone();
        for t in b.blocks.iter_mut().filter_map(|k| k.term.as_mut()) {
            if let TermKind::Call { callee: c, .. } = &mut t.kind { *c = callee.clone().unwrap(); }
        }
        b.name = name;
        b
    }).collect();
    (tcx, bodies)
}

/// 41 variables whose address a closure has and which it writes. `chain`: each closure copies the next variable, and the targets come one at a time at the
/// far end, so every set grows as often as it can.
fn shared41(chain: bool) -> String {
    let n = 41;
    let lines = |f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    let head = format!("class N {{ id: i32 }}\nfun use(a: Ref<N>): i32 {{ return if val x = a {{ x.id }} else {{ 0 }} }}\nfun main(): i32 {{\n{}", lines(&|i| format!("    var v{i}: Ref<N> = None\n")));
    if chain {
        format!("{head}{}{}    var s = 0\n    s = use(v0)\n    return s\n}}\n",
            (0..n - 1).map(|i| format!("    val f{i} = {{ -> v{i} = v{} }}\n", i + 1)).collect::<String>(),
            (0..10).map(|i| format!("    val n{i}: Ref<N> = N({i})\n    v{} = n{i}\n    f{i}()\n", n - 1)).collect::<String>())
    } else {
        format!("{head}{}    var s = 0\n{}    return s\n}}\n", lines(&|i| format!("    val f{i} = {{ -> v{i} = N({i}) }}\n    f{i}()\n")), lines(&|i| format!("    s = s + use(v{i})\n")))
    }
}

/// The programs of the matrix that every version accepts.
fn captures() -> Vec<String> {
    let dir = std::path::PathBuf::from(std::env::var("E0").unwrap());
    std::fs::read_to_string(dir.join("captures.txt")).unwrap().lines().map(|n| std::fs::read_to_string(dir.join("programs").join(n).with_extension("bork")).unwrap()).collect()
}

#[test]
fn cost() {
    let input = std::env::var("INPUT").unwrap();
    // Small inputs are analysed several times for one measurement.
    let (programs, times): (Vec<(TyCtx, Vec<Body>)>, usize) = match input.as_str() {
        "corpus0" => (corpus().iter().map(|s| mir(s)).collect(), 1),
        "chain4000" => (vec![graph("chain", 4000)], 1),
        "self1000" => (vec![graph("self", 1000)], 1),
        "shared41" => (vec![mir(&shared41(false))], 6),
        "shared41-chain" => (vec![mir(&shared41(true))], 6),
        "captures" => (captures().iter().map(|s| mir(s)).collect(), 12),
        _ => panic!("no input {input}"),
    };
    let what: [(&str, &dyn Fn()); 3] = [
        ("verify", &|| {
            for (tcx, bodies) in &programs {
                let sums = Summaries::of(bodies, tcx);
                for b in bodies { assert!(verify_executable_with(b, tcx, &sums).is_empty(), "{input}: {}", b.name); }
            }
        }),
        ("escape", &|| {
            for (tcx, bodies) in &programs {
                let stores = escape::stores_of(&bodies.iter().collect::<Vec<_>>(), tcx);
                for b in bodies { std::hint::black_box(escape::check(b, &stores, tcx)); }
            }
        }),
        ("plan", &|| {
            for (tcx, bodies) in &programs {
                std::hint::black_box(derive_memory_plan(bodies, tcx));
            }
        }),
    ];
    for (name, run) in what {
        if std::env::var("SKIP").is_ok_and(|skip| skip == name) {
            continue;
        }
        let runs = if name == "plan" { std::env::var("RUNS_PLAN").ok().and_then(|n| n.parse().ok()).unwrap_or(RUNS) } else { RUNS };
        let mut ms: Vec<f64> = (0..runs)
            .map(|_| {
                let t = Instant::now();
                (0..times).for_each(|_| run());
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        println!("COST\t{input}\t{name}\t{:.2}", ms[runs / 2]);
    }
}
