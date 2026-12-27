//! The work of the analysis, counted (#569, section 9 of the plan): needs `common.patch`. Copy into `tests/`, then
//! `OUT=<file> SIZES=100,1000 cargo test --release --test counters -- --nocapture`. `COUNT shape N edges-in-the-body visits joins requeues clones grows steps ms peak-MB`: the
//! verification of `main` alone, after the contracts. That is two analyses of the body, one for the leases and one for the safepoints. The bounds of the frozen expectations are asserted by `counters.py`.

use bork::mir::{build::build_program, e0, safepoint::verify_executable_with, Summaries};

fn source(shape: &str, n: usize) -> (String, usize) {
    let lines = |f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    let head = "class N { id: i32 }\nfun use(a: Ref<N>): i32 { return if val x = a { x.id } else { 0 } }\nfun pick(b: bool): i32 { return if (b) { 1 } else { 0 } }\nfun other(i: i32): i32 { return i + 1 }\nfun main(): i32 {\n    var s = 0\n";
    // The state of a block has all the variables, and a call ends a block: ten thousand of both do not fit into the memory (#537). The closures are what counts here.
    let one = n > 1000;
    let vars = lines(&|i| format!("    var v{i}: Ref<N> = None\n"));
    let (body, edges) = match shape {
        "independent" => (vars + &lines(&|i| format!("    val f{i} = {{ -> v{i} = N({i}) }}\n{}", if one { String::new() } else { format!("    f{i}()\n") })), 0),
        "chain" | "cycle" => {
            let copies = (0..n).filter(|i| i + 1 < n || shape == "cycle").map(|i| format!("    val f{i} = {{ -> v{i} = v{} }}\n", (i + 1) % n)).collect::<String>();
            // The targets come one at a time at the far end.
            let feed = (0..10).map(|k| format!("    val m{k}: Ref<N> = N({k})\n    v{} = m{k}\n    f0()\n", n - 1)).collect::<String>();
            (vars + &copies + &feed, if shape == "cycle" { n } else { n - 1 })
        }
        // The variable is looked at and no temporary is made of it, whose facts every later block would carry.
        "readers" => ("    var v: Ref<N> = None\n    val f = { -> v = N(1) }\n    f()\n".to_string() + &lines(&|_| "    s = pick(v == None)\n".into()), 0),
        "calls" => ("    var v: Ref<N> = None\n    val f = { -> v = N(1) }\n    f()\n".to_string() + &lines(&|_| "    s = other(s)\n".into()), 0),
        "no-handles" => (lines(&|i| format!("    var i{i} = 0\n")) + &lines(&|i| format!("    val f{i} = {{ -> i{i} = i{i} + 1 }}\n{}", if one { String::new() } else { format!("    f{i}()\n") })), 0),
        _ => unreachable!(),
    };
    (format!("{head}{body}    return s\n}}\n"), edges)
}

#[test]
fn counters() {
    let sizes: Vec<usize> = std::env::var("SIZES").unwrap().split(',').map(|n| n.parse().unwrap()).collect();
    let shapes = std::env::var("SHAPES").unwrap_or("independent,chain,cycle,readers,calls,no-handles".into());
    let jobs: Vec<(String, usize)> = sizes.iter().flat_map(|n| shapes.split(',').map(|s| (s.to_string(), *n))).collect();
    let lines: Vec<String> = std::thread::scope(|s| {
        let runs: Vec<_> = jobs.iter().map(|(shape, n)| s.spawn(move || {
            let (text, edges) = source(shape, *n);
            let t = std::time::Instant::now();
            let mut c = bork::frontend::check(&text);
            let front = t.elapsed();
            assert!(c.is_ok(), "{shape}: {:?}", c.diagnostics.first());
            let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
            let mono = bork::mono::monomorphize(&hir, &mut c.tcx, &report).unwrap();
            let plan = t.elapsed();
            let bodies = build_program(&mono, &c.tcx).unwrap();
            let sums = Summaries::of(&bodies, &c.tcx);
            eprintln!("{shape} {n}: front end {front:?}, with the plan {plan:?}, with the contracts {:?}", t.elapsed());
            e0::counters();
            let main = bodies.iter().find(|b| b.name == "main").unwrap();
            let t = std::time::Instant::now();
            let found = verify_executable_with(main, &c.tcx, &sums).len();
            let (k, ms) = (e0::counters(), t.elapsed().as_millis());
            format!("COUNT\t{shape}\t{n}\t{edges}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{ms}\t{found}", main.blocks.len(), k.visits, k.joins, k.requeues, k.clones, k.grows, k.edges)
        })).collect();
        runs.into_iter().map(|r| r.join().unwrap_or_else(|_| "COUNT\tpanic".into())).collect()
    });
    std::fs::write(std::env::var("OUT").unwrap(), lines.join("\n") + "\n").unwrap();
}
