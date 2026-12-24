//! A planner mistake, simulated everywhere: copy into `tests/` of the tree to ask, then `cargo test --release --test flip -- --nocapture`.
//! For every free dynamic arena of every body of the corpus the arena is made scoped in the region that creates it, one at a time, and the whole
//! program is verified again. Prints `FLIP program body arena class verdict first-finding`. flip.py compares two versions.

use bork::mir::{build::build_program, safepoint::verify_executable_with, AllocKind, ArenaTarget, StmtKind, Summaries};

fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
        if e.is_dir() { walk(&e, out) } else if e.extension().is_some_and(|x| x == "bork") { out.push(e) }
    }
}

#[test]
fn flip() {
    let mut files = Vec::new();
    for d in ["programs/build", "programs/check"] { walk(std::path::Path::new(d), &mut files); }
    files.extend(std::env::var("MORE").ok().map(|d| { let mut m = vec![]; walk(std::path::Path::new(&d), &mut m); m }).into_iter().flatten());
    files.sort();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| while let Some(f) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) { one(f) });
        }
    });
}

fn one(f: &std::path::Path) {
    let mut c = bork::frontend::check(&std::fs::read_to_string(f).unwrap());
    if !c.is_ok() { return }
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let Ok(mono) = bork::mono::monomorphize(&hir, &mut c.tcx, &report) else { return };
    let Ok(bodies) = build_program(&mono, &c.tcx) else { return };
    let name = f.file_name().unwrap().to_string_lossy();
    for (i, body) in bodies.iter().enumerate() {
        for a in body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| if let StmtKind::ArenaCreateDynamic { dst, scoped: false, .. } = &s.kind { Some(*dst) } else { None }) {
            let class = body.blocks.iter().flat_map(|b| &b.stmts).find_map(|s| match &s.kind {
                StmtKind::Alloc { kind: AllocKind::Object { class }, arena: ArenaTarget::Fresh(n), .. } if *n == a.0 => Some(class.clone()),
                StmtKind::Alloc { kind: AllocKind::EnumSlot { enum_name, .. }, arena: ArenaTarget::Fresh(n), .. } if *n == a.0 => Some(enum_name.clone()),
                _ => None,
            });
            let mut edited = bodies.clone();
            for s in edited[i].blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
                if let StmtKind::ArenaCreateDynamic { dst, parent, scoped } = &mut s.kind { if *dst == a { (*parent, *scoped) = (ArenaTarget::Current, true); } }
            }
            let sums = Summaries::of(&edited, &c.tcx);
            let found: Vec<String> = edited.iter().flat_map(|b| verify_executable_with(b, &c.tcx, &sums).into_iter().map(move |e| format!("{}: {e}", b.name))).collect();
            println!("FLIP\t{name}\t{}\t_{}\t{}\t{}\t{}", body.name, a.0, class.unwrap_or_default(), if found.is_empty() { "accepted" } else { "refused" }, found.first().cloned().unwrap_or_default().replace('\t', " "));
        }
    }
}
