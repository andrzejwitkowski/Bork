//! #630, M1 and M4 of plan section 13: `monomorphize` + `build_program`. Copy into `tests/` of both versions, then
//! `E0=<docs/mir/data/569> INPUT=<name> cargo test --release --test m1 -- --nocapture`. One line: `M1 input median-ms peak-MB`.
//! The inputs are those of `../569/cost.rs` that have a HIR.

use bork::mir::build::build_program;
use std::time::Instant;

const RUNS: usize = 9;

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

#[test]
fn m1() {
    let input = std::env::var("INPUT").unwrap();
    let (sources, times) = match input.as_str() {
        "corpus0" => (corpus(), 1),
        "shared41" => (vec![shared41(false)], 20),
        "shared41-chain" => (vec![shared41(true)], 20),
        "captures" => (captures(), 10),
        other => panic!("no input {other}"),
    };
    let checked: Vec<_> = sources.iter().map(|s| bork::frontend::check(s)).filter(|c| c.is_ok()).collect();
    let mut rounds: Vec<f64> = (0..RUNS)
        .map(|_| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..times {
                for c in &checked {
                    let (hir, report, mut tcx) = (c.hir.as_ref().unwrap(), c.report.as_ref().unwrap(), c.tcx.clone());
                    let start = Instant::now();
                    let mono = bork::mono::monomorphize(hir, &mut tcx, report).unwrap();
                    let bodies = build_program(&mono, &tcx);
                    total += start.elapsed();
                    std::hint::black_box(bodies.is_ok());
                }
            }
            total.as_secs_f64() * 1000.0 / times as f64
        })
        .collect();
    rounds.sort_by(f64::total_cmp);
    let peak = std::fs::read_to_string("/proc/self/status").unwrap().lines().find_map(|l| l.strip_prefix("VmHWM:")?.split_whitespace().next()?.parse::<f64>().ok()).unwrap();
    println!("M1\t{input}\t{:.4}\t{:.1}\t{}", rounds[RUNS / 2], peak / 1024.0, checked.len());
}
