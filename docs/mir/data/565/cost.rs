//! #565: the planner's own time, on the same inputs for two versions of the compiler. Run in release, ignored by default:
//! `cargo test --release --features codegen --test closure_cost -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use bork::frontend::check;
use bork::mir::build::build_program_for_planner;
use bork::mir::plan::derive_memory_plan;

fn program(kind: &str, n: usize) -> String {
    let mut s = String::from("class N { id: i32 }\nclass M { id: i32\n    link: ArenaRef<N> }\nfun use(a: ArenaRef<N>): i32 { return if val x = a { x.id } else { 0 } }\n");
    for i in 0..n {
        s += &match kind {
            "plain" => format!("fun f{i}(k: i32): i32 {{\n    val n: ArenaRef<N> = N(k)\n    val m: ArenaRef<M> = M(k, n)\n    var r = use(n)\n    if val p = m {{ r = r + p.id }}\n    return r\n}}\n"),
            "read" => format!("fun f{i}(k: i32): i32 {{\n    var c = 0\n    if (k > 0) {{\n        val n: ArenaRef<N> = N(k)\n        val g = {{ -> c = c + use(n) }}\n        g()\n    }}\n    return c\n}}\n"),
            "write" => format!("fun f{i}(k: i32): i32 {{\n    var w: ArenaRef<N> = None\n    if (k > 0) {{\n        val n: ArenaRef<N> = N(k)\n        val g = {{ -> w = n }}\n        g()\n    }}\n    return use(w)\n}}\n"),
            "nest" => format!("fun f{i}(k: i32): i32 {{\n    var w: ArenaRef<N> = None\n    if (k > 0) {{\n        val n: ArenaRef<N> = N(k)\n        val a = {{ -> w = n }}\n        val b = {{ -> a() }}\n        val c = {{ -> b() }}\n        c()\n    }}\n    return use(w)\n}}\n"),
            "chain" => {
                let next = if i == 0 { "n".to_string() } else { format!("f{}(n)", i - 1) };
                format!("fun f{i}(n: ArenaRef<N>): ArenaRef<N> {{ return {next} }}\n")
            }
            _ => unreachable!(),
        };
    }
    if kind == "chain" {
        s += &format!("fun main(): i32 {{\n    val n: ArenaRef<N> = N(7)\n    return use(f{}(n))\n}}\n", n - 1);
    } else {
        s += "fun main(): i32 {\n    var s = 0\n";
        for i in 0..n {
            s += &format!("    s = s + f{i}({})\n", i % 5);
        }
        s += "    return s\n}\n";
    }
    s
}

/// The planner's time on `src`: the median of `runs`.
fn timed(src: &str, runs: usize) -> Option<Duration> {
    let mut checked = check(src);
    if !checked.is_ok() {
        return None;
    }
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = bork::mono::monomorphize_unchecked(&hir, &mut checked.tcx, &report).ok()?;
    let bodies = build_program_for_planner(&mono, &checked.tcx).ok()?;
    let mut times: Vec<Duration> = (0..runs)
        .map(|_| {
            let t = Instant::now();
            std::hint::black_box(derive_memory_plan(&bodies, &checked.tcx));
            t.elapsed()
        })
        .collect();
    times.sort();
    Some(times[runs / 2])
}

fn corpus(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            corpus(&p, out);
        } else if p.extension().is_some_and(|x| x == "bork") {
            out.push(p);
        }
    }
}

#[test]
#[ignore]
fn planner_cost() {
    let mut files = Vec::new();
    for suite in ["build", "check"] {
        corpus(&std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("programs").join(suite), &mut files);
    }
    files.sort();
    let sources: Vec<String> = files.iter().map(|f| std::fs::read_to_string(f).unwrap()).collect();
    if std::env::var_os("COST_ONLY").is_none() {
        let total: Duration = sources.iter().filter_map(|s| timed(s, 3)).sum();
        println!("COST corpus {} {:.3}", files.len(), total.as_secs_f64() * 1e3);
    }
    // `COST_ONLY=read` runs one kind (for a profile).
    let only = std::env::var("COST_ONLY").ok();
    for kind in ["plain", "read", "write", "nest", "chain"] {
        if only.as_deref().is_some_and(|o| o != kind) {
            continue;
        }
        for n in [100, 400, 1600] {
            if kind == "chain" && n == 1600 {
                continue;
            }
            let runs = if n == 1600 { 3 } else { 5 };
            println!("COST {kind} {n} {:.3}", timed(&program(kind, n), runs).expect("generated program").as_secs_f64() * 1e3);
        }
    }
}
