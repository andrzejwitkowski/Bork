//! What happens if the program runs with the mistake? Copy into `tests/` next to flip.rs, then
//! `CORPUS=<tree> OUT=<file> cargo test --release --features codegen --test flip_run`.
//! Every edited program this version of the verifier *accepts* is compiled as it is and run against the debug runtime, which asserts I5' and Conf when a
//! handle is made, and audits every lease. This answer does not come from the verifier. It speaks only about what the run does, so it says how often the
//! edited arena was made. Tab separated: `RUN path body arena class result made detail`; result: `clean`, `VIOLATION`, `not-made` if a run did not reach the
//! edited arena, or `not-run` with the reason. `made`: how many scoped arenas more than the unedited program each run made, under `off`, `tracing` and
//! `rc-hybrid`; the edited one is the only that can be more.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use bork::mir::{build::build_program, safepoint::verify_executable_with, AllocKind, ArenaTarget, Body, StmtKind, Summaries};

/// Counts what the program asks of the runtime, on the way there.
const SHIM: &str = r#"
#include <stdio.h>
void *__real_bork_arena_create_dynamic(void *, unsigned char);
static unsigned long made;
void *__wrap_bork_arena_create_dynamic(void *p, unsigned char scoped) { made += scoped; return __real_bork_arena_create_dynamic(p, scoped); }
__attribute__((destructor)) static void report(void) { fprintf(stderr, "SCOPED %lu\n", made); }
"#;
const ZERO: [&str; 7] = ["self_lease_attempts", "scoped_escape_attempts", "ledger_mismatch", "unmatched_release", "live_mismatch", "invariant_aborts", "unowned_handles"];

fn walk(d: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(d).unwrap_or_else(|e| panic!("{}: {e}", d.display())).map(|e| e.unwrap().path()) {
        if e.is_dir() { walk(&e, out) } else if e.extension().is_some_and(|x| x == "bork") { out.push(e) }
    }
}

#[test]
fn flip_run() {
    let root = PathBuf::from(std::env::var("CORPUS").expect("CORPUS: the tree whose programs to read"));
    let mut files = Vec::new();
    for d in ["programs/build", "programs/check", "docs/mir/data/530/holes"] { walk(&root.join(d), &mut files); }
    files.sort();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let shim = dir.path().join("shim.o");
    std::fs::write(dir.path().join("shim.c"), SHIM).unwrap();
    assert!(Command::new("clang").arg("-c").arg(dir.path().join("shim.c")).arg("-o").arg(&shim).status().unwrap().success());
    let (next, done) = (AtomicUsize::new(0), std::sync::Mutex::new(std::collections::BTreeMap::new()));
    std::thread::scope(|s| {
        for w in 0..4 {
            let at = dir.path().join(w.to_string());
            let (files, next, done, root, shim) = (&files, &next, &done, &root, &shim);
            s.spawn(move || while let Some(f) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                let lines = one(f.strip_prefix(root).unwrap().to_str().unwrap(), f, &at, shim);
                done.lock().unwrap().insert(f, lines);
            });
        }
    });
    let lines: Vec<String> = done.into_inner().unwrap().into_values().flatten().collect();
    std::fs::write(std::env::var("OUT").expect("OUT: the file to write"), format!("{}\nEND\t{}\n", lines.join("\n"), lines.len())).unwrap();
}

/// What the run gives: exit code, output, and the leases left at the end (a cycle without a collector leaves some). And the scoped arenas it made.
type Ran = ((Option<i32>, Vec<u8>, Option<u64>), usize);

/// Under a collector; an error is what the runtime objects to.
fn run(exe: &Path, policy: &str, eager: &str) -> Result<Ran, String> {
    let o = Command::new("timeout").arg("20").arg(exe).env("BORK_ADAPTIVE_GC", policy).env("BORK_ADAPTIVE_GC_EAGER", eager).env("BORK_LEASE_AUDIT", "1").stdin(std::process::Stdio::null()).output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr).replace(['\t', '\n'], " ");
    let field = |k: &str| err.split_whitespace().find_map(|w| w.strip_prefix(k)?.strip_prefix('=')?.parse::<u64>().ok());
    let made = err.split("SCOPED ").nth(1).and_then(|r| r.split_whitespace().next()?.parse().ok());
    match made {
        Some(made) if ZERO.iter().all(|k| field(k) == Some(0)) => Ok(((o.status.code(), o.stdout, field("outstanding")), made)),
        _ => Err(format!("{policy}/{eager}: {} {}", o.status, err.chars().take(400).collect::<String>())),
    }
}

fn one(name: &str, f: &Path, at: &Path, shim: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(f).unwrap();
    let mut c = bork::frontend::check(&text);
    if !c.is_ok() { return vec![] }
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let Ok(mono) = bork::mono::monomorphize(&hir, &mut c.tcx, &report) else { return vec![] };
    let Ok(bodies) = build_program(&mono, &c.tcx) else { return vec![] };
    let build = |bodies: &[Body]| -> Result<PathBuf, String> {
        let (object, exe) = (at.with_extension("o"), at.with_extension("exe"));
        let context = inkwell::context::Context::create();
        let module = bork::codegen::llvm::emit_module_from(&context, &mono, &c.tcx, Some((&text, f)), bodies.iter().cloned().map(Ok).collect()).map_err(|d| format!("{d:?}"))?;
        bork::codegen::llvm::write_object_with_debug(&module, &object, true, &Default::default())?;
        let runtime = std::env::var("BORK_RUNTIME_DEBUG_LIB").expect("BORK_RUNTIME_DEBUG_LIB: the debug runtime");
        let o = Command::new("clang").arg("-Wl,--wrap=bork_arena_create_dynamic").arg("-o").arg(&exe).arg(&object).arg(shim).arg(runtime).args(["-lgcc_s", "-lutil", "-lrt", "-lpthread", "-lm", "-ldl"]).output().unwrap();
        if o.status.success() { Ok(exe) } else { Err(String::from_utf8_lossy(&o.stderr).into()) }
    };
    let modes = [("off", "0"), ("tracing", "1"), ("rc-hybrid", "1")];
    let mut unedited = None;
    let mut out = vec![];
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
            let sums = Summaries::of(&edited, &c.tcx);
            if edited.iter().any(|b| !verify_executable_with(b, &c.tcx, &sums).is_empty()) { continue }
            let want = unedited.get_or_insert_with(|| build(&bodies).and_then(|exe| modes.iter().map(|(p, e)| run(&exe, p, e)).collect::<Result<Vec<_>, _>>()));
            let clean = |s: String| s.replace(['\t', '\n'], " ");
            let (result, made, detail) = match want {
                Err(e) => ("not-run", "-".to_string(), format!("the unedited program: {}", clean(e.clone()))),
                Ok(want) => match build(&edited) {
                    Err(e) => ("not-run", "-".to_string(), clean(e)),
                    Ok(exe) => {
                        let got: Vec<_> = modes.iter().map(|(p, e)| run(&exe, p, e)).collect();
                        match got.iter().zip(want.iter()).find_map(|(g, w)| match g { Err(e) => Some(e.clone()), Ok(g) if g.0 != w.0 => Some(format!("another result: {:?}, not {:?}", g.0, w.0)), _ => None }) {
                            Some(e) => ("VIOLATION", "-".into(), clean(e)),
                            None => {
                                let made: Vec<usize> = got.iter().zip(want.iter()).map(|(g, w)| g.as_ref().unwrap().1 - w.1).collect();
                                (if made.contains(&0) { "not-made" } else { "clean" }, made.iter().map(usize::to_string).collect::<Vec<_>>().join("/"), "-".into())
                            }
                        }
                    }
                },
            };
            out.push(format!("RUN\t{name}\t{}\t_{}\t{}\t{result}\t{made}\t{}", body.name, a.0, class.unwrap_or("?".into()), detail.chars().take(500).collect::<String>()));
        }
    }
    out
}
