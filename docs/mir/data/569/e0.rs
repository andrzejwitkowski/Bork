//! What one version of the compiler says about a list of programs, each as it is or with a planted planner mistake, and what the ones it accepts do when they run.
//! Copy into `tests/` of the version to ask, then
//! `E0=<docs/mir/data/569> CASES=<cases.tsv> OUT=<file> cargo test --release --features codegen --test e0`.
//! A line of CASES is: name, program, edits (`-`: none, several with `+`), the exit code it should have. A line of OUT, tab separated:
//!     CASE name program edits verdict want run finding..     verdict: accepted, refused, or frontend, mono, mir (where it stopped)
//!     ORIGIN name callee origin                              what the planner says about the result of every callee of the program
//! `run`: for what is accepted, the exit code without `-g`, then with it under `off`, `tracing` and `rc-hybrid` and the lease audit. `!` marks what the
//! runtime objects to. Edits of the plan are made before the executable MIR is built, all others in it:
//!     plan-drop:CLASS:K       no entry for the K-th allocation of CLASS (in the order of the source): it goes where the object that holds it is
//!     plan-scoped:CLASS:K     a dynamic arena scoped in the region that allocates
//!     no-origins              no result origins at all
//!     scope:BODY:CLASS:K      the free arena of the K-th CLASS that BODY allocates in one of its own is scoped where it is made
//!     scope?:BODY:CLASS:K     the same, if it is not scoped already
//!     free:BODY:CLASS:K       the other way round
//!     merge:BODY:C1:K1:C2:K2  the first object is allocated in the arena of the second, its own is not made
//!     home-current:BODY       what BODY allocates in the home of a variable goes into its own region, with its fields
//!     beside:BODY:C1:K1:C2:K2  the K1-th C1 of BODY, wherever it is, is allocated in the arena of its own that the K2-th C2 has
//!     owner:BODY:K            the K-th `ref_store` of BODY that is owned by `home(x)` is owned by `current`: the same arena if it stands in the region of `x`
//!     fresh:CALLEE            every call of CALLEE says `RetOrigin::Fresh`; unknown:CALLEE: `Unknown`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use bork::mir::plan::{ArenaClass, LifetimeDomain, MemoryPlan};
use bork::mir::{build::build_program, safepoint::verify_executable_with, AllocKind, ArenaTarget, Body, Local, RefOp, RetOrigin, StmtKind, Summaries, TermKind};

const ZERO: [&str; 7] = ["self_lease_attempts", "scoped_escape_attempts", "ledger_mismatch", "unmatched_release", "live_mismatch", "invariant_aborts", "unowned_handles"];

/// The arena of its own that `body` allocates its `k`-th `class` in.
fn arena_of(body: &Body, class: &str, k: usize) -> Local {
    let mut arenas = body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| match &s.kind {
        StmtKind::Alloc { kind: AllocKind::Object { class: c }, arena: ArenaTarget::Fresh(n), .. } if c == class => Some(Local(*n)),
        _ => None,
    });
    arenas.nth(k).unwrap_or_else(|| panic!("`{}` has no arena number {k} of a `{class}`", body.name))
}

fn place_arena(body: &mut Body, arena: Local, to: (ArenaTarget, bool)) {
    let mut found = 0;
    for s in body.blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
        if let StmtKind::ArenaCreateDynamic { dst, parent, scoped } = &mut s.kind {
            if *dst == arena {
                assert_ne!(*scoped, to.1, "the edit changes nothing");
                (*parent, *scoped) = to.clone();
                found += 1;
            }
        }
    }
    assert_eq!(found, 1, "{arena:?} is made once");
}

/// Every operand that names `from` names `to`; `from` is not made.
fn merge(body: &mut Body, from: Local, to: Local) {
    let name = |a: &mut ArenaTarget| if *a == ArenaTarget::Fresh(from.0) { *a = ArenaTarget::Fresh(to.0) };
    for b in &mut body.blocks {
        b.stmts.retain(|s| !matches!(&s.kind, StmtKind::ArenaCreateDynamic { dst, .. } if *dst == from) && !matches!(&s.kind, StmtKind::RegisterStrongRoot { arena, .. } if *arena == from));
        for s in &mut b.stmts {
            match &mut s.kind {
                StmtKind::Alloc { arena, .. } | StmtKind::CopyInto { arena, .. } | StmtKind::Promote { arena, .. } | StmtKind::ObservationRegister { arena, .. } | StmtKind::RegisterDrop { arena, .. } => name(arena),
                StmtKind::ArenaCreateDynamic { parent, .. } => name(parent),
                StmtKind::RegisterStrongRoot { owner, .. } => name(owner),
                StmtKind::Intrinsic { arena: Some(arena), .. } => name(arena),
                StmtKind::Ref(RefOp::Create { source, target, .. }) => {
                    name(source);
                    name(target);
                }
                StmtKind::Ref(RefOp::Store { owner, .. } | RefOp::Rehome { owner, .. }) => name(owner),
                _ => {}
            }
        }
        if let Some(TermKind::Call { hidden, .. }) = b.term.as_mut().map(|t| &mut t.kind) {
            hidden.iter_mut().for_each(name);
        }
    }
}

fn number(s: &str) -> usize {
    s.parse().unwrap_or_else(|_| panic!("not a number: {s}"))
}

fn edit_plan(plan: &mut MemoryPlan, edit: &[&str]) -> bool {
    let nth = |plan: &MemoryPlan, class: &str, k: &str| {
        let mut of: Vec<usize> = (0..plan.allocations.len()).filter(|i| plan.allocations[*i].class_name == class).collect();
        of.sort_by_key(|i| plan.allocations[*i].allocation_site.start);
        *of.get(number(k)).unwrap_or_else(|| panic!("no allocation {k} of `{class}`"))
    };
    match edit {
        ["plan-drop", class, k] => {
            let i = nth(plan, class, k);
            plan.allocations.remove(i);
        }
        ["plan-scoped", class, k] => {
            let i = nth(plan, class, k);
            (plan.allocations[i].class, plan.allocations[i].lifetime_domain) = (ArenaClass::Dynamic, LifetimeDomain::LexicalScope(0));
        }
        ["no-origins"] => plan.result_origins.clear(),
        _ => return false,
    }
    true
}

fn edit_mir(bodies: &mut [Body], edit: &[&str]) {
    let at = |bodies: &[Body], name: &str| bodies.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("no body `{name}`"));
    match edit {
        ["scope", b, class, k] | ["scope?", b, class, k] | ["free", b, class, k] => {
            let b = at(bodies, b);
            let arena = arena_of(&bodies[b], class, number(k));
            let scoped = bodies[b].blocks.iter().flat_map(|k| &k.stmts).any(|s| matches!(&s.kind, StmtKind::ArenaCreateDynamic { dst, scoped: true, .. } if *dst == arena));
            if edit[0] == "scope?" && scoped {
                return;
            }
            place_arena(&mut bodies[b], arena, if edit[0] != "free" { (ArenaTarget::Current, true) } else { (ArenaTarget::Root, false) });
        }
        ["merge", b, c1, k1, c2, k2] => {
            let b = at(bodies, b);
            let (from, to) = (arena_of(&bodies[b], c1, number(k1)), arena_of(&bodies[b], c2, number(k2)));
            merge(&mut bodies[b], from, to);
        }
        ["home-current", b] => {
            let b = at(bodies, b);
            for s in bodies[b].blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
                match &mut s.kind {
                    StmtKind::Alloc { arena: a @ ArenaTarget::Home(_), .. } | StmtKind::RegisterDrop { arena: a @ ArenaTarget::Home(_), .. } | StmtKind::Ref(RefOp::Store { owner: a @ ArenaTarget::Home(_), .. }) => *a = ArenaTarget::Current,
                    _ => {}
                }
            }
        }
        ["beside", b, c1, k1, c2, k2] => {
            let b = at(bodies, b);
            let to = arena_of(&bodies[b], c2, number(k2));
            let stmts = bodies[b].blocks.iter_mut().flat_map(|b| b.stmts.iter_mut());
            let mut of = stmts.filter_map(|s| match &mut s.kind {
                StmtKind::Alloc { dst, kind: AllocKind::Object { class }, arena } if class == c1 => Some((dst.local, arena)),
                _ => None,
            });
            let (object, arena) = of.nth(number(k1)).expect("an allocation of the class");
            *arena = ArenaTarget::Fresh(to.0);
            drop(of);
            // Its fields are stored with the owner the builder gave them: the arena of the object.
            for s in bodies[b].blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()) {
                match &mut s.kind {
                    StmtKind::Ref(RefOp::Store { slot: p, owner: a, .. }) | StmtKind::RegisterDrop { place: p, arena: a, .. } if p.local == object => *a = ArenaTarget::Fresh(to.0),
                    _ => {}
                }
            }
        }
        ["owner", b, k] => {
            let b = at(bodies, b);
            let mut stores = bodies[b].blocks.iter_mut().flat_map(|b| b.stmts.iter_mut()).filter_map(|s| match &mut s.kind {
                StmtKind::Ref(RefOp::Store { owner: owner @ ArenaTarget::Home(_), .. }) => Some(owner),
                _ => None,
            });
            *stores.nth(number(k)).expect("a store owned by the home of a variable") = ArenaTarget::Current;
        }
        [origin @ ("fresh" | "unknown"), name] => {
            let mut calls = 0;
            for t in bodies.iter_mut().flat_map(|b| b.blocks.iter_mut()).filter_map(|b| b.term.as_mut()) {
                if let TermKind::Call { callee, ret_origin, .. } = &mut t.kind {
                    if callee == name {
                        *ret_origin = if *origin == "fresh" { RetOrigin::Fresh } else { RetOrigin::Unknown };
                        calls += 1;
                    }
                }
            }
            assert!(calls > 0, "nobody calls `{name}`");
        }
        _ => panic!("unknown edit {edit:?}"),
    }
}

fn run(exe: &Path, policy: Option<&str>) -> String {
    let mut c = Command::new("timeout");
    c.arg("20").arg(exe).stdin(std::process::Stdio::null()).env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_LEASE_AUDIT").env_remove("BORK_ADAPTIVE_GC_EAGER");
    if let Some(p) = policy {
        c.env("BORK_ADAPTIVE_GC", p).env("BORK_ADAPTIVE_GC_EAGER", if p == "off" { "0" } else { "1" }).env("BORK_LEASE_AUDIT", "1");
    }
    let o = c.output().unwrap();
    let exit = o.status.code().map_or_else(|| format!("{}", o.status), |c| c.to_string());
    if policy.is_none() {
        return exit;
    }
    let err = String::from_utf8_lossy(&o.stderr).split_whitespace().map(|w| if w.starts_with("0x") { "0x.." } else { w.rsplit_once("/programs/").map_or(w, |p| p.1) }).filter(|w| !(w.starts_with('(') && w.ends_with(')') && w[1..w.len() - 1].bytes().all(|b| b.is_ascii_digit()))).collect::<Vec<_>>().join(" ");
    let field = |k: &str| err.split_whitespace().find_map(|w| w.strip_prefix(k)?.strip_prefix('=')?.parse::<u64>().ok());
    let clean = o.status.code().is_some_and(|c| c != 134) && ZERO.iter().all(|k| field(k) == Some(0));
    if clean { exit } else { format!("!{exit} {}", err.chars().take(160).collect::<String>()) }
}

fn one(dir: &Path, at: &Path, case: &[String]) -> Vec<String> {
    let [name, program, edits, want, ..] = case else { panic!("a case has 4 fields: {case:?}") };
    let file = dir.join("programs").join(program).with_extension("bork");
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let clean = |s: String| s.replace(['\t', '\n'], " ");
    let line = |verdict: &str, run: &str, found: Vec<String>| [vec![format!("CASE\t{name}\t{program}\t{edits}\t{verdict}\t{want}\t{run}")], found.into_iter().map(clean).collect()].concat().join("\t");
    let mut c = bork::frontend::check(&text);
    if !c.is_ok() {
        return vec![line("frontend", "-", c.diagnostics.iter().map(|d| d.message.clone()).collect())];
    }
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let mut mono = match bork::mono::monomorphize(&hir, &mut c.tcx, &report) {
        Ok(m) => m,
        Err(e) => return vec![line("mono", "-", vec![format!("{e:?}")])],
    };
    let mut origins: Vec<String> = mono.hir.functions.iter().map(|f| format!("ORIGIN\t{name}\t{}\t{:?}", f.name, mono.memory_plan.result_origins.get(&f.name).copied().unwrap_or_default())).collect();
    let edits: Vec<Vec<&str>> = edits.split('+').filter(|e| *e != "-").map(|e| e.split(':').collect()).collect();
    let rest: Vec<&Vec<&str>> = edits.iter().filter(|e| !edit_plan(&mut mono.memory_plan, e)).collect();
    let mut bodies = match build_program(&mono, &c.tcx) {
        Ok(b) => b,
        Err(e) => return vec![line("mir", "-", vec![format!("{e:?}")])],
    };
    rest.into_iter().for_each(|e| edit_mir(&mut bodies, e));
    let sums = Summaries::of(&bodies, &c.tcx);
    let found: Vec<String> = bodies.iter().flat_map(|b| verify_executable_with(b, &c.tcx, &sums).into_iter().map(move |e| format!("{}: {e}", b.name))).collect();
    if !found.is_empty() {
        origins.insert(0, line("refused", "-", found));
        return origins;
    }
    let build = |debug: bool| -> Result<PathBuf, String> {
        let (object, exe) = (at.with_extension(format!("{debug}.o")), at.with_extension(format!("{debug}.exe")));
        let context = inkwell::context::Context::create();
        let source = debug.then_some((text.as_str(), file.as_path()));
        let module = bork::codegen::llvm::emit_module_from(&context, &mono, &c.tcx, source, bodies.iter().cloned().map(Ok).collect()).map_err(|d| format!("{d:?}"))?;
        bork::codegen::llvm::write_object_with_debug(&module, &object, debug, &Default::default())?;
        let runtime = if debug { env!("BORK_RUNTIME_DEBUG_LIB") } else { env!("BORK_RUNTIME_LIB") };
        let o = Command::new("clang").arg("-o").arg(&exe).arg(&object).arg(runtime).args(["-lgcc_s", "-lutil", "-lrt", "-lpthread", "-lm", "-ldl"]).output().unwrap();
        if o.status.success() { Ok(exe) } else { Err(String::from_utf8_lossy(&o.stderr).into()) }
    };
    let runs = match (build(false), build(true)) {
        (Ok(plain), Ok(debug)) => [vec![run(&plain, None)], ["off", "tracing", "rc-hybrid"].iter().map(|p| run(&debug, Some(p))).collect()].concat().join(" / "),
        (a, b) => clean(format!("not-run {}", a.err().or(b.err()).unwrap_or_default())),
    };
    origins.insert(0, line("accepted", &runs, vec![]));
    origins
}

#[test]
fn e0() {
    let var = |k: &str| PathBuf::from(std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set")));
    let (dir, out) = (var("E0"), var("OUT"));
    let cases: Vec<Vec<String>> = std::fs::read_to_string(var("CASES")).unwrap().lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| l.split('\t').map(str::to_string).collect()).collect();
    let work = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (next, done) = (AtomicUsize::new(0), std::sync::Mutex::new(BTreeMap::new()));
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| while let Some((i, case)) = { let i = next.fetch_add(1, Ordering::Relaxed); cases.get(i).map(|c| (i, c)) } {
                let at = work.path().join(i.to_string());
                // A panic of the compiler, or an edit that does not fit, is an answer about this case and not the end of the run.
                let lines = std::panic::catch_unwind(|| one(&dir, &at, case)).unwrap_or_else(|p| {
                    let why = p.downcast_ref::<String>().cloned().or(p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                    vec![format!("CASE\t{}\t{}\t{}\tpanic\t{}\t-\t{}", case[0], case[1], case[2], case[3], why.replace(['\t', '\n'], " "))]
                });
                done.lock().unwrap().insert(i, lines);
            });
        }
    });
    let lines: Vec<String> = done.into_inner().unwrap().into_values().flatten().collect();
    std::fs::write(out, format!("{}\nEND\t{}\n", lines.join("\n"), cases.len())).unwrap();
}
