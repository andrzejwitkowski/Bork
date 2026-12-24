//! A planner mistake, simulated everywhere. Copy into `tests/` of the version to ask, then
//! `CORPUS=<tree whose programs to read> OUT=<file> cargo test --release --test flip`. Both versions read the programs of one tree.
//! For every free dynamic arena of every body the arena is made scoped in the region that creates it, one at a time, and the whole program is verified
//! again. Tab separated, in the order of the paths, which are relative to `CORPUS`:
//!     PROGRAM path status arenas          status: frontend, mono, mir (where it stopped), no-arena, arenas
//!     CASE path body arena class verdict finding..    body `-`, arena `unedited`: the program as it is
//!     END programs cases
//! flip.py checks and compares two of these.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use bork::mir::{build::build_program, safepoint::verify_executable_with, AllocKind, ArenaTarget, Body, StmtKind, Summaries};

fn walk(d: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(d).unwrap_or_else(|e| panic!("{}: {e}", d.display())).map(|e| e.unwrap().path()) {
        if e.is_dir() { walk(&e, out) } else if e.extension().is_some_and(|x| x == "bork") { out.push(e) }
    }
}

#[test]
fn flip() {
    let root = PathBuf::from(std::env::var("CORPUS").expect("CORPUS: the tree whose programs to read"));
    let mut files = Vec::new();
    for d in ["programs/build", "programs/check", "docs/mir/data/530/holes"] { walk(&root.join(d), &mut files); }
    let mut files: Vec<(String, PathBuf)> = files.into_iter().map(|f| (f.strip_prefix(&root).unwrap().to_str().unwrap().to_string(), f)).collect();
    files.sort();
    let (next, done) = (AtomicUsize::new(0), std::sync::Mutex::new(std::collections::BTreeMap::new()));
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| while let Some((name, f)) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                let lines = one(name, f);
                done.lock().unwrap().insert(name.clone(), lines);
            });
        }
    });
    let lines: Vec<String> = done.into_inner().unwrap().into_values().flatten().collect();
    let cases = lines.iter().filter(|l| l.starts_with("CASE")).count();
    std::fs::write(std::env::var("OUT").expect("OUT: the file to write"), format!("{}\nEND\t{}\t{cases}\n", lines.join("\n"), files.len())).unwrap();
}

fn one(name: &str, f: &Path) -> Vec<String> {
    let stopped = |at: &str| vec![format!("PROGRAM\t{name}\t{at}\t0")];
    let mut c = bork::frontend::check(&std::fs::read_to_string(f).unwrap());
    if !c.is_ok() { return stopped("frontend") }
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let Ok(mono) = bork::mono::monomorphize(&hir, &mut c.tcx, &report) else { return stopped("mono") };
    let Ok(bodies) = build_program(&mono, &c.tcx) else { return stopped("mir") };
    let verdict = |bodies: &[Body]| {
        let sums = Summaries::of(bodies, &c.tcx);
        let found: Vec<String> = bodies.iter().flat_map(|b| verify_executable_with(b, &c.tcx, &sums).into_iter().map(move |e| format!("{}: {e}", b.name).replace(['\t', '\n'], " "))).collect();
        [vec![if found.is_empty() { "accepted" } else { "refused" }.to_string()], found].concat().join("\t")
    };
    let mut cases = vec![format!("CASE\t{name}\t-\tunedited\t-\t{}", verdict(&bodies))];
    for (i, body) in bodies.iter().enumerate() {
        let stmts = || body.blocks.iter().flat_map(|b| &b.stmts);
        for a in stmts().filter_map(|s| if let StmtKind::ArenaCreateDynamic { dst, scoped: false, .. } = &s.kind { Some(*dst) } else { None }) {
            let class = stmts().find_map(|s| match &s.kind {
                StmtKind::Alloc { kind: AllocKind::Object { class }, arena: ArenaTarget::Fresh(n), .. } if *n == a.0 => Some(class.clone()),
                StmtKind::Alloc { kind: AllocKind::EnumSlot { enum_name, .. }, arena: ArenaTarget::Fresh(n), .. } if *n == a.0 => Some(enum_name.clone()),
                _ => None,
            });
            let mut edited = bodies.clone();
            for s in edited[i].blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
                if let StmtKind::ArenaCreateDynamic { dst, parent, scoped } = &mut s.kind { if *dst == a { (*parent, *scoped) = (ArenaTarget::Current, true); } }
            }
            cases.push(format!("CASE\t{name}\t{}\t_{}\t{}\t{}", body.name, a.0, class.unwrap_or("?".into()), verdict(&edited)));
        }
    }
    let arenas = cases.len() - 1;
    cases.insert(0, format!("PROGRAM\t{name}\t{}\t{arenas}", if arenas == 0 { "no-arena" } else { "arenas" }));
    cases
}
