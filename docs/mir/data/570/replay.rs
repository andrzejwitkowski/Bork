
// --- the replay (#570): run.sh puts this behind e0.rs of #569, whose edits it uses. From `replay.rs` of #569, but an input that is left out is a row too.
//     INPUT name orders verdict findings   SKIP name stage   LOG name order what it found   ORDER name order how it differs from the order of the compiler
//     MANY name bodies in which a value has lost its ways                                   PANIC name why

use bork::mir::replay::{self as solver, Order};

fn bodies_of(text: &str, edits: &str) -> Result<(bork::ty::TyCtx, Vec<Body>), &'static str> {
    let mut c = bork::frontend::check(text);
    if !c.is_ok() {
        return Err("frontend");
    }
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let mut mono = bork::mono::monomorphize(&hir, &mut c.tcx, &report).map_err(|_| "mono")?;
    let edits: Vec<Vec<&str>> = edits.split('+').filter(|e| *e != "-").map(|e| e.split(':').collect()).collect();
    let rest: Vec<&Vec<&str>> = edits.iter().filter(|e| !edit_plan(&mut mono.memory_plan, e)).collect();
    let mut bodies = build_program(&mono, &c.tcx).map_err(|_| "mir")?;
    rest.into_iter().for_each(|e| edit_mir(&mut bodies, e));
    Ok((c.tcx, bodies))
}

fn inputs() -> Vec<(String, String, String)> {
    let var = |k: &str| PathBuf::from(std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set")));
    let (dir, mut out) = (var("E0"), Vec::new());
    // ONLY: the programs of SEARCH and nothing else.
    let only = std::env::var_os("ONLY").is_some();
    for f in ["cases-p.tsv", "cases-m.tsv", "cases-b.tsv"].into_iter().filter(|_| !only) {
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
    for d in ["programs/build", "programs/check", "docs/mir/data/530/holes"].into_iter().filter(|_| !only) { walk(&root.join(d), &mut files); }
    files.sort();
    out.extend(files.into_iter().map(|f| (f.strip_prefix(&root).unwrap().display().to_string(), std::fs::read_to_string(&f).unwrap(), "-".to_string())));
    out
}

/// What the program is told, without the statement and without the names of the arenas: another first one is the same refusal.
fn ask(tcx: &bork::ty::TyCtx, bodies: &[Body], order: Order) -> (Vec<String>, Vec<String>, [Vec<String>; 2], Vec<String>) {
    solver::set(order);
    solver::take();
    let sums = Summaries::of(bodies, tcx);
    let [mut log, contracts, mut many] = solver::take();
    let mut found: Vec<String> = bodies.iter().flat_map(|b| verify_executable_with(b, tcx, &sums).into_iter().map(move |e| format!("{}: {e}", b.name))).collect();
    found.iter_mut().for_each(|m| *m = m.split("Dyn(Local(").enumerate().map(|(i, p)| if i == 0 { p } else { p.trim_start_matches(|c: char| c.is_ascii_digit()) }).collect::<Vec<_>>().join("Dyn(Local(").replace(['\t', '\n'], " "));
    let [more, duties, lost] = solver::take();
    log.extend(more);
    log.sort();
    log.dedup();
    many.extend(lost);
    many.sort();
    many.dedup();
    (found, log, [duties, contracts], many)
}

fn answer(name: &str, text: &str, edits: &str, orders: &[Order]) -> Vec<String> {
    let (tcx, bodies) = match bodies_of(text, edits) {
        Ok(b) => b,
        Err(stage) => return vec![format!("SKIP\t{name}\t{stage}")],
    };
    let (mut lines, mut first, mut done) = (Vec::new(), None, 0);
    for order in orders {
        let (found, log, duties, many) = ask(&tcx, &bodies, *order);
        done += 1;
        lines.extend(log.iter().map(|l| format!("LOG\t{name}\t{order:?}\t{l}")));
        let Some((f, d)) = &first else {
            if !many.is_empty() { lines.push(format!("MANY\t{name}\t{}", many.join(" "))) }
            first = Some((found, duties));
            continue;
        };
        if *f != found { lines.push(format!("ORDER\t{name}\t{order:?}\tfindings {f:?} -> {found:?}")) }
        // The states of the verification that decides, and those of the analyses that made the contracts.
        for (what, d, now) in [("final", &d[0], &duties[0]), ("contracts", &d[1], &duties[1])] {
            if let Some((a, b)) = d.iter().zip(now).find(|(a, b)| a != b) { lines.push(format!("ORDER\t{name}\t{order:?}\t{what}: {a} -> {b}")) } else if d.len() != now.len() { lines.push(format!("ORDER\t{name}\t{order:?}\t{what}: {} -> {}", d.len(), now.len())) }
        }
    }
    let found = first.map(|f| f.0).unwrap_or_default();
    lines.push(format!("INPUT\t{name}\t{done}\t{}\t{}", if found.is_empty() { "accepted" } else { "refused" }, found.join("; ")));
    lines
}

#[test]
fn replay() {
    let inputs = inputs();
    let orders: Vec<Order> = [Order::Fifo, Order::Lifo].into_iter().chain((569..589).map(Order::Random)).collect();
    let (next, done) = (AtomicUsize::new(0), std::sync::Mutex::new(BTreeMap::new()));
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| while let Some((i, (name, text, edits))) = { let i = next.fetch_add(1, Ordering::Relaxed); inputs.get(i).map(|c| (i, c)) } {
                let lines = std::panic::catch_unwind(|| answer(name, text, edits, &orders)).unwrap_or_else(|p| {
                    let why = p.downcast_ref::<String>().cloned().or(p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                    vec![format!("PANIC\t{name}\t{}", why.replace(['\t', '\n'], " "))]
                });
                done.lock().unwrap().insert(i, lines);
            });
        }
    });
    let done = done.into_inner().unwrap();
    let (n, lines) = (done.len(), done.into_values().flatten().collect::<Vec<String>>());
    std::fs::write(std::env::var("OUT").unwrap(), format!("{}\nEND\t{n}\n", lines.join("\n"))).unwrap();
}
