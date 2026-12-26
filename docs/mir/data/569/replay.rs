
// --- the replay (#569, `src/mir/lease/e0.rs` of common.patch): put this after e0.rs into one test file, then
// `E0=<docs/mir/data/569> SEARCH=<cases.json> CORPUS=<tree> OUT=<file> cargo test --release --features codegen --test replay -- frozen`. Tab separated:
//     INPUT name order verdict findings      LOG name order what it found      ORDER name order how it differs from the order of the compiler

use bork::mir::e0::{self as lease_e0, Broken, Order};

fn bodies_of(text: &str, edits: &str) -> Option<(bork::ty::TyCtx, Vec<Body>)> {
    let mut c = bork::frontend::check(text);
    if !c.is_ok() {
        return None;
    }
    let (hir, report) = (c.hir.take()?, c.report.take()?);
    let mut mono = bork::mono::monomorphize(&hir, &mut c.tcx, &report).ok()?;
    let edits: Vec<Vec<&str>> = edits.split('+').filter(|e| *e != "-").map(|e| e.split(':').collect()).collect();
    let rest: Vec<&Vec<&str>> = edits.iter().filter(|e| !edit_plan(&mut mono.memory_plan, e)).collect();
    let mut bodies = build_program(&mono, &c.tcx).ok()?;
    rest.into_iter().for_each(|e| edit_mir(&mut bodies, e));
    Some((c.tcx, bodies))
}

/// What the program is told, without the statement: that an obligation is broken and where, not at which moment of the block.
fn ask(tcx: &bork::ty::TyCtx, bodies: &[Body], order: Order, broken: Broken) -> (Vec<String>, Vec<String>, [Vec<String>; 2]) {
    lease_e0::set(order, broken, true);
    let sums = Summaries::of(bodies, tcx);
    let contracts = lease_e0::duties();
    let mut found: Vec<String> = bodies.iter().flat_map(|b| verify_executable_with(b, tcx, &sums).into_iter().map(move |e| format!("{}: {e}", b.name))).collect();
    // Which of several arenas a message names first depends on what else the state holds.
    found.iter_mut().for_each(|m| *m = m.split("Dyn(Local(").enumerate().map(|(i, p)| if i == 0 { p } else { p.trim_start_matches(|c: char| c.is_ascii_digit()) }).collect::<Vec<_>>().join("Dyn(Local("));
    let mut log = lease_e0::take();
    log.sort();
    log.dedup();
    (found, log, [lease_e0::duties(), contracts])
}

fn inputs() -> Vec<(String, String, String)> {
    let var = |k: &str| PathBuf::from(std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set")));
    let (dir, mut out) = (var("E0"), Vec::new());
    for f in ["cases-p.tsv", "cases-m.tsv", "cases-b.tsv"] {
        for l in std::fs::read_to_string(dir.join(f)).unwrap().lines().filter(|l| !l.starts_with('#')) {
            let l: Vec<&str> = l.split('\t').collect();
            out.push((format!("case:{}", l[0]), std::fs::read_to_string(dir.join("programs").join(l[1]).with_extension("bork")).unwrap(), l[2].to_string()));
        }
    }
    let search: Vec<(String, String)> = serde_json::from_str(&std::fs::read_to_string(var("SEARCH")).unwrap()).unwrap();
    for (n, s) in search {
        // A few programs have the arena of `n` scoped already.
        out.push((format!("search:{n}:edited"), s.clone(), "scope?:main:N:0".into()));
        out.push((format!("search:{n}"), s, "-".into()));
    }
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
            if e.is_dir() { walk(&e, out) } else if e.extension().is_some_and(|x| x == "bork") { out.push(e) }
        }
    }
    let (root, mut files) = (var("CORPUS"), Vec::new());
    for d in ["programs/build", "programs/check", "docs/mir/data/530/holes"] { walk(&root.join(d), &mut files); }
    files.sort();
    out.extend(files.into_iter().map(|f| (f.strip_prefix(&root).unwrap().display().to_string(), std::fs::read_to_string(&f).unwrap(), "-".to_string())));
    out
}

#[test]
fn frozen() {
    let inputs = inputs();
    let orders: Vec<Order> = [Order::Fifo, Order::Lifo].into_iter().chain((569..589).map(Order::Random)).collect();
    let (next, done) = (AtomicUsize::new(0), std::sync::Mutex::new(BTreeMap::new()));
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| while let Some((i, (name, text, edits))) = { let i = next.fetch_add(1, Ordering::Relaxed); inputs.get(i).map(|c| (i, c)) } {
                let lines = std::panic::catch_unwind(|| {
                    let Some((tcx, bodies)) = bodies_of(text, edits) else { return vec![] };
                    let (mut lines, mut first) = (Vec::new(), None);
                    for order in &orders {
                        let (found, log, duties) = ask(&tcx, &bodies, *order, Broken::No);
                        lines.extend(log.iter().map(|l| format!("LOG\t{name}\t{order:?}\t{l}")));
                        match &first {
                            None => {
                                lines.push(format!("INPUT\t{name}\t{order:?}\t{}\t{}", if found.is_empty() { "accepted" } else { "refused" }, found.join("; ").replace(['\t', '\n'], " ")));
                                first = Some((found, duties));
                            }
                            Some((f, d)) => {
                                if *f != found { lines.push(format!("ORDER\t{name}\t{order:?}\tfindings {f:?} -> {found:?}")) }
                                // The states of the verification that decides, and those of the analyses that made the contracts.
                                for (what, d, now) in [("final", &d[0], &duties[0]), ("contracts", &d[1], &duties[1])] {
                                    if let Some((a, b)) = d.iter().zip(now).find(|(a, b)| a != b) { lines.push(format!("ORDER\t{name}\t{order:?}\t{what}: {a} -> {b}")) } else if d.len() != now.len() { lines.push(format!("ORDER\t{name}\t{order:?}\t{what}: {} -> {}", d.len(), now.len())) }
                                }
                            }
                        }
                    }
                    lines
                }).unwrap_or_else(|p| vec![format!("PANIC\t{name}\t{}", p.downcast_ref::<String>().cloned().unwrap_or_default().replace(['\t', '\n'], " "))]);
                done.lock().unwrap().insert(i, lines);
            });
        }
    });
    let lines: Vec<String> = done.into_inner().unwrap().into_values().flatten().collect();
    std::fs::write(std::env::var("OUT").unwrap(), format!("{}\nEND\t{}\n", lines.join("\n"), inputs.len())).unwrap();
}

/// Every planted mistake against the programs of the matrix: caught by the replay, or by a verdict that is no longer the one without it.
/// `MISTAKE name caught by`. The mistakes in the rules of the facts are also put to the tests of `src/mir/lease/e0_tests.rs`.
#[test]
fn mistakes() {
    use Broken::*;
    let all = [Requeue, Stop(3), Reader, Edge, Seed, Carrier, Lexical, Scoped, Generation, Overflow, Poison, WriteSite, UnknownIsNever, NilIsNever, Reverse, HomeCreator, HomeClosure, Protection, Identity];
    let inputs: Vec<_> = inputs().into_iter().filter(|(n, ..)| n.starts_with("case:")).collect();
    let next = AtomicUsize::new(0);
    let caught = std::sync::Mutex::new(BTreeMap::<usize, Vec<String>>::new());
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| while let Some((name, text, edits)) = inputs.get(next.fetch_add(1, Ordering::Relaxed)) {
                let Some((tcx, bodies)) = bodies_of(text, edits) else { continue };
                let (right, log, _) = ask(&tcx, &bodies, Order::Fifo, No);
                for (i, m) in all.iter().enumerate() {
                    let Ok((found, wrong, _)) = std::panic::catch_unwind(|| ask(&tcx, &bodies, Order::Fifo, *m)) else {
                        caught.lock().unwrap().entry(i).or_default().push(format!("panic {name}"));
                        continue;
                    };
                    if wrong.iter().any(|l| !log.contains(l)) {
                        caught.lock().unwrap().entry(i).or_default().push(format!("replay {name}"));
                    }
                    if found.is_empty() != right.is_empty() {
                        caught.lock().unwrap().entry(i).or_default().push(format!("verdict {name} {}", if found.is_empty() { "accepted" } else { "refused" }));
                    }
                }
            });
        }
    });
    let caught = caught.into_inner().unwrap();
    let mut out = String::new();
    for (i, m) in all.iter().enumerate() {
        let mut by = caught.get(&i).cloned().unwrap_or_default();
        by.sort();
        let count = |k: &str| by.iter().filter(|b| b.starts_with(k)).count();
        out += &format!("MISTAKE\t{m:?}\treplay {}, verdict {}, panic {}\t{}\n", count("replay"), count("verdict"), count("panic"), by.iter().rev().take(2).cloned().collect::<Vec<_>>().join("; "));
    }
    std::fs::write(std::env::var("OUT").unwrap(), out).unwrap();
}
