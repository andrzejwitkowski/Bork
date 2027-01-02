//! #630, M2 and M3 of plan section 13: the pass alone against `derive_memory_plan` on the same planner bodies.
//! It reads private parts of the planner, so run it through `pass_cost.sh`, which puts it under `plan::together` for one run.

use super::super::{derive_memory_plan, settle};
use super::*;
use crate::mir::{reset_work, work};
use std::time::Instant;

const RUNS: usize = 9;

fn planner_bodies(source: &str) -> Option<(Vec<Body>, TyCtx)> {
    let mut c = crate::frontend::check(source);
    if !c.is_ok() {
        return None;
    }
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut c.tcx, &report).ok()?;
    let bodies = crate::mir::build::build_program_for_planner(&mono, &c.tcx).ok()?;
    Some((bodies, c.tcx))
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

fn captures() -> Vec<String> {
    let dir = std::path::PathBuf::from(std::env::var("E0").unwrap());
    std::fs::read_to_string(dir.join("captures.txt")).unwrap().lines().map(|n| std::fs::read_to_string(dir.join("programs").join(n).with_extension("bork")).unwrap()).collect()
}

const TEMPLATES: &str = "class N { id: i32 }\nfun leaf(a: Ref<N>, i: i32): Ref<N> { return a }\nfun hop(a: Ref<N>, i: i32): Ref<N> { return leaf(a, i) }\n\
fun conv(a: ArenaRef<N>, i: i32): Ref<N> {\n    if (i > 0) { return conv(a, i - 1) }\n    return a\n}\n\
fun main(): i32 {\n    val x = hop(None, 1)\n    val y = conv(None, 1)\n    return 0\n}\n";

/// `chain4000` and `self1000` of `../569/cost.rs`, on planner bodies.
fn graph(shape: &str, n: usize) -> (Vec<Body>, TyCtx) {
    let (t, tcx) = planner_bodies(TEMPLATES).expect("the templates build");
    let bodies = (0..n)
        .map(|k| {
            let (name, template, callee) = match shape {
                "chain" if k + 1 < n => (format!("f{k:05}"), "hop", Some(format!("f{:05}", k + 1))),
                "chain" => (format!("f{k:05}"), "leaf", None),
                _ => (format!("c{k:05}"), "conv", Some(format!("c{k:05}"))),
            };
            let mut b = t.iter().find(|b| b.name == template).unwrap().clone();
            for t in b.blocks.iter_mut().filter_map(|k| k.term.as_mut()) {
                if let TermKind::Call { callee: c, .. } = &mut t.kind {
                    *c = callee.clone().unwrap();
                }
            }
            b.name = name;
            b
        })
        .collect();
    (bodies, tcx)
}

fn median(mut t: Vec<f64>) -> f64 {
    t.sort_by(f64::total_cmp);
    t[t.len() / 2]
}

#[test]
fn pass_cost() {
    for input in ["corpus0", "shared41", "shared41-chain", "captures", "chain4000", "self1000"] {
        reset_work();
        let programs: Vec<(Vec<Body>, TyCtx)> = match input {
            "corpus0" => corpus().iter().filter_map(|s| planner_bodies(s)).collect(),
            "shared41" => vec![planner_bodies(&shared41(false)).unwrap()],
            "shared41-chain" => vec![planner_bodies(&shared41(true)).unwrap()],
            "captures" => captures().iter().filter_map(|s| planner_bodies(s)).collect(),
            "chain4000" => vec![graph("chain", 4000)],
            _ => vec![graph("self", 1000)],
        };
        let openings: usize = programs.iter().flat_map(|(b, _)| b).map(|b| b.openings.len()).sum();
        let settled: Vec<_> = programs.iter().map(|(b, t)| settle(b, t).0).collect();
        reset_work();
        for ((bodies, tcx), st) in programs.iter().zip(&settled) {
            together(bodies, tcx, st);
        }
        let counted = work().plan_together;
        let time = |f: &dyn Fn()| {
            median((0..RUNS).map(|_| { let start = Instant::now(); f(); start.elapsed().as_secs_f64() * 1000.0 }).collect())
        };
        let plan = time(&|| programs.iter().for_each(|(b, t)| { std::hint::black_box(derive_memory_plan(b, t)); }));
        let pass = time(&|| programs.iter().zip(&settled).for_each(|((b, t), st)| { std::hint::black_box(together(b, t, st)); }));
        println!("PASS\t{input}\tplan_ms={plan:.4}\ttogether_ms={pass:.5}\t{:.2}%\tplan_together={counted}\topenings={openings}", 100.0 * pass / plan);
    }
}
