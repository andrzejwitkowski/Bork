//! #443 / #450 executable adaptive `Ref<T>` matrix on the public path (no opt-in exists).
//! The full MIR verifiers (`verify_executable_with` at emission) still run on every build;
//! conversions lower to `RefOp::Rehome` typed by the destination (RFC 0008 3.3).
//! The tests that run built programs need the `codegen` feature (the `bork build` CLI) and live in `mod cli`.

use bork::frontend::check;
use bork::mir::build::{build_function_results, build_program_for_planner};
use bork::mir::plan::{ArenaClass, LifetimeDomain};
use bork::mir::print::print_body;

fn mono_of(source: &str) -> (bork::mono::Mono, bork::ty::TyCtx) {
    let mut result = check(source);
    assert!(result.is_ok(), "frontend rejected: {:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report).unwrap();
    (mono, result.tcx)
}

const CONVERT: &str = "class Node { id: i32 }\nfun widen(a: ArenaRef<Node>): Ref<Node> { val r: Ref<Node> = a\n return r }\nfun narrow(r: Ref<Node>): ArenaRef<Node> { val a: ArenaRef<Node> = r\n return a }\nfun main() { val n = Node(1)\n val a: ArenaRef<Node> = n\n val r = widen(a)\n val b = narrow(r) }\n";

fn function_text(mir: &[String], name: &str) -> String {
    mir.iter().find(|t| t.starts_with(&format!("fn {name} "))).unwrap_or_else(|| panic!("no fn {name}")).clone()
}

fn texts(bodies: Vec<bork::mir::Body>, tcx: &bork::ty::TyCtx) -> Vec<String> {
    bodies.iter().map(|b| print_body(b, tcx)).collect()
}

#[test]
fn default_build_accepts_adaptive_ref() {
    let (mono, tcx) = mono_of(CONVERT);
    let results = build_function_results(&mono, &tcx).expect("the default build lowers adaptive Ref<T>");
    assert!(results.iter().all(Result::is_ok), "{:?}", results.iter().filter_map(|r| r.as_ref().err()).collect::<Vec<_>>());
}

#[test]
fn conversions_lower_to_rehome_typed_by_the_destination() {
    let (mono, tcx) = mono_of(CONVERT);
    let executable = texts(build_function_results(&mono, &tcx).unwrap().into_iter().map(Result::unwrap).collect(), &tcx);
    let planner = texts(build_program_for_planner(&mono, &tcx).unwrap(), &tcx);
    for mir in [&executable, &planner] {
        let widen = function_text(mir, "widen");
        assert!(widen.contains("ref_rehome_adaptive owner=current"), "ArenaRef -> Ref rehomes adaptively:\n{widen}");
        let narrow = function_text(mir, "narrow");
        assert!(narrow.contains("ref_rehome owner=current"), "Ref -> ArenaRef rehomes plainly:\n{narrow}");
        assert!(!narrow.contains("rehome_adaptive owner=current"), "{narrow}");
    }
    // Planner and executable builds agree on how many handles each function re-creates.
    let count = |mir: &[String], f: &str| function_text(mir, f).matches("ref_rehome").count();
    for f in ["widen", "narrow", "main"] {
        assert_eq!(count(&executable, f), count(&planner, f), "{f}");
    }
}

/// Every conversion `Rehome` (source and destination are different handle types) consumes the temporary that the line
/// before it cloned from the source place: the planner's unresolved-read rule on `Clone` therefore sees the read, and the
/// `Rehome` never reads a place directly. Returns `(rehome line, previous line)` for each conversion in `function`.
fn conversion_rehomes(function: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = function.lines().map(str::trim).collect();
    let ty_of = |local: &str| lines.iter().find_map(|l| l.strip_prefix(&format!("let {local}: "))).map(|t| t.split(" [").next().unwrap().to_owned());
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some((dst, rest)) = line.split_once(" = ref_rehome") else { continue };
        let Some(src) = rest.split("move ").nth(1).map(|s| s.split_whitespace().next().unwrap().to_owned()) else { continue };
        let (Some(d), Some(s)) = (ty_of(dst), ty_of(&src)) else { continue };
        if d.starts_with("Ref<") != s.starts_with("Ref<") {
            found.push((line.to_string(), lines[i - 1].to_string()));
            assert!(lines[i - 1].starts_with(&format!("{src} = ref_clone copy ")), "conversion `{line}` does not follow a clone of its source: `{}`", lines[i - 1]);
        }
    }
    found
}

fn both_modes(source: &str) -> (Vec<String>, Vec<String>, bork::mono::Mono) {
    let (mono, tcx) = mono_of(source);
    let executable = texts(build_function_results(&mono, &tcx).unwrap().into_iter().map(Result::unwrap).collect(), &tcx);
    let planner = texts(build_program_for_planner(&mono, &tcx).unwrap(), &tcx);
    (executable, planner, mono)
}

/// #452: `?:` on `ArenaRef` operands (`weak_eq_witnesses`, expired Weak) and on adaptive `Ref` operands (`elvis_ref`) observes the handle with a
/// non-consuming `copy` `ref_is_none`; the expired Weak is never upgraded or converted to None first.
#[test]
fn elvis_observes_with_ref_is_none_on_arena_and_adaptive_refs() {
    for fixture in ["weak_eq_witnesses.bork", "elvis_ref.bork"] {
        let source = std::fs::read_to_string(format!("{}/programs/build/adaptive_refs/{fixture}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let (executable, planner, _) = both_modes(&source);
        for mir in [executable, planner] {
            let main = function_text(&mir, "main");
            let copies = main.lines().filter(|l| l.contains("ref_is_none") && l.contains("copy")).count();
            assert!(copies >= 4, "{fixture}: {copies} non-consuming ref_is_none\n{main}");
            assert!(!main.lines().any(|l| l.contains("ref_is_none") && l.contains("move")), "{fixture}\n{main}");
            assert!(!main.contains("ref_upgrade") && !main.contains("ref_weak"), "{fixture}\n{main}");
        }
    }
}

type Plan = Vec<(String, ArenaClass, LifetimeDomain)>;

fn plan_of(mono: &bork::mono::Mono) -> Plan {
    mono.memory_plan.allocations.iter().map(|a| (a.class_name.clone(), a.class, a.lifetime_domain)).collect()
}

/// One conversion path per program and one class per program, so a shared allocation cannot let one publication path hide
/// a regression of another. `program(kind)` is the same program with the converted handle typed `Ref` or `ArenaRef`.
/// Pins: `function` holds exactly `rehomes` conversion `Rehome`s, in the planner and in the executable build alike, each
/// after a `ref_clone` of its source; the class placement is exactly `expected`, and equals the `ArenaRef` twin's (a
/// conversion must not change where anything is allocated).
fn assert_path(program: &dyn Fn(&str) -> String, function: &str, rehomes: usize, expected: Plan) {
    let (executable, planner, mono) = both_modes(&program("Ref"));
    for (mode, mir) in [("executable", &executable), ("planner", &planner)] {
        let found = conversion_rehomes(&function_text(mir, function));
        assert_eq!(found.len(), rehomes, "{mode}: conversions in {function}: {found:?}");
    }
    assert_eq!(plan_of(&mono), expected);
    let (twin, _) = mono_of(&program("ArenaRef"));
    assert_eq!(plan_of(&twin), expected, "the ArenaRef twin is placed differently");
}

/// A scoped value converted and published into an outer slot.
#[test]
fn returned_conversion_placement() {
    let program = |k: &str| format!("class Ret {{ id: i32 }}\nfun widen(a: ArenaRef<Ret>): {k}<Ret> {{ val r: {k}<Ret> = a\n return r }}\nfun main() {{ var keep: {k}<Ret> = None\n {{ val n = Ret(1)\n val a: ArenaRef<Ret> = n\n keep = widen(a) }}\n }}\n");
    assert_path(&program, "widen", 1, vec![("Ret".into(), ArenaClass::Dynamic, LifetimeDomain::Program)]);
}

/// The holder is read through a clone of its field, so the unresolved-read rule of `promote_unknown` sees that read and
/// the holder (which only the field read touches) stays scoped. A regression that lets the `Rehome` read the field
/// directly would promote `Holder` to the program lifetime.
#[test]
fn field_derived_conversion_placement() {
    let program = |k: &str| format!("class Fld {{ id: i32 }}\nclass Holder {{ r: ArenaRef<Fld> }}\nfun fromField(h: Holder): {k}<Fld> {{ val r: {k}<Fld> = h.r\n return r }}\nfun main() {{ var keep: {k}<Fld> = None\n {{ val n = Fld(1)\n val a: ArenaRef<Fld> = n\n val h = Holder(a)\n keep = fromField(h) }}\n }}\n");
    let (executable, _, _) = both_modes(&program("Ref"));
    assert!(function_text(&executable, "fromField").contains("ref_clone copy _1.0"));
    assert_path(&program, "fromField", 1, vec![("Fld".into(), ArenaClass::Dynamic, LifetimeDomain::Program), ("Holder".into(), ArenaClass::Lexical, LifetimeDomain::LexicalScope(2))]);
}

/// An actual conversion inside a monomorphized generic function: `lift<Gen>` is its own instance with its own `Rehome`.
#[test]
fn generic_instance_conversion_placement() {
    let program = |k: &str| format!("class Gen {{ id: i32 }}\nfun lift<T>(a: ArenaRef<T>): {k}<T> {{ val r: {k}<T> = a\n return r }}\nfun main() {{ var keep: {k}<Gen> = None\n {{ val n = Gen(1)\n val a: ArenaRef<Gen> = n\n keep = lift(a) }}\n }}\n");
    let (executable, _, _) = both_modes(&program("Ref"));
    assert!(executable.iter().any(|t| t.starts_with("fn lift<Gen> ")), "no `lift<Gen>` instance in {:?}", executable.iter().map(|t| t.lines().next().unwrap()).collect::<Vec<_>>());
    assert_path(&program, "lift<Gen>", 1, vec![("Gen".into(), ArenaClass::Dynamic, LifetimeDomain::Program)]);
}

#[cfg(feature = "codegen")]
mod common;

/// Built programs on the public path: `bork build` (no opt-in exists), run on the release and the debug (`-g`) runtime,
/// each with the collector off and with `tracing` / `tracing` + EAGER. Every environment variable that changes behaviour
/// is set or removed explicitly.
#[cfg(feature = "codegen")]
mod cli {
    use super::common::{gc_stats, parse_audit_report, run_with_timeout, unique_scratch_dir};
    use std::collections::{BTreeSet, HashMap};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    fn bork() -> PathBuf {
        PathBuf::from(env!("CARGO_BIN_EXE_bork"))
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build/adaptive_refs").join(name)
    }

    fn run_root() -> &'static Path {
        static ROOT: OnceLock<PathBuf> = OnceLock::new();
        ROOT.get_or_init(|| unique_scratch_dir("bork-adaptive-refs")).as_path()
    }

    fn scratch(name: &str) -> PathBuf {
        // One directory per test invocation (test name + process id): parallel tests that build the same fixture never share a binary.
        let thread = std::thread::current();
        let dir = run_root().join(thread.name().unwrap_or("t").replace("::", "-"));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    struct CachedBuild {
        bin: PathBuf,
        ok: bool,
        code: Option<i32>,
        stderr: String,
        exists: bool,
    }

    /// Compiles each adaptive fixture once per `(debug, name)` in this test process.
    fn build_cached(name: &str, debug: bool) -> Arc<OnceLock<CachedBuild>> {
        static CACHE: OnceLock<Mutex<HashMap<(bool, String), Arc<OnceLock<CachedBuild>>>>> = OnceLock::new();
        let slot = {
            let mut map = CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
            map.entry((debug, name.to_string())).or_insert_with(|| Arc::new(OnceLock::new())).clone()
        };
        slot.get_or_init(|| {
            let dir = run_root().join(format!("{}_{}", if debug { "debug" } else { "release" }, name.trim_end_matches(".bork")));
            std::fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("program");
            let mut command = Command::new(bork());
            command
                .current_dir(&dir)
                .env_remove("BORK_ADAPTIVE_GC")
                .env_remove("BORK_ADAPTIVE_GC_EAGER")
                .env_remove("BORK_ARENA_STATS")
                .env_remove("BORK_LEASE_AUDIT")
                .arg("build");
            if debug {
                command.arg("-g");
            }
            match run_with_timeout(command.arg("-o").arg(&bin).arg(fixture(name)), Duration::from_secs(120)) {
                Ok(out) => CachedBuild {
                    exists: bin.exists(),
                    ok: out.status.success() && bin.exists(),
                    code: out.status.code(),
                    stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
                    bin,
                },
                Err(err) => CachedBuild { bin, ok: false, code: None, stderr: err, exists: false },
            }
        });
        slot
    }

    struct Run {
        code: Option<i32>,
        stdout: String,
        stderr: String,
    }

    /// The collector configurations of RFC 0008 3.5: off, pending-driven tracing (polls collect once the gate has opened),
    /// and tracing with every safepoint collecting (`EAGER`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum Collector {
        Off,
        Pending,
        Eager,
    }

    /// Runs `bin` with the collector state, the audit and the stats given explicitly, never inherited.
    fn run(bin: &Path, debug: bool, collector: Collector) -> Run {
        let cwd = bin.parent().unwrap().join(format!("cwd_{}_{}", if debug { "d" } else { "r" }, match collector { Collector::Off => "off", Collector::Pending => "pending", Collector::Eager => "eager" }));
        std::fs::create_dir_all(&cwd).unwrap();
        let mut command = Command::new(bin);
        command.current_dir(&cwd).env("BORK_ARENA_STATS", "1");
        match collector {
            Collector::Off => command.env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_ADAPTIVE_GC_EAGER"),
            Collector::Pending => command.env("BORK_ADAPTIVE_GC", "tracing").env_remove("BORK_ADAPTIVE_GC_EAGER"),
            Collector::Eager => command.env("BORK_ADAPTIVE_GC", "tracing").env("BORK_ADAPTIVE_GC_EAGER", "1"),
        };
        if debug {
            command.env("BORK_LEASE_AUDIT", "1");
        } else {
            command.env_remove("BORK_LEASE_AUDIT");
        }
        let out = run_with_timeout(&mut command, Duration::from_secs(60)).unwrap();
        Run { code: out.status.code(), stdout: String::from_utf8_lossy(&out.stdout).into_owned(), stderr: String::from_utf8_lossy(&out.stderr).into_owned() }
    }

    /// One fixture's expectations. `expected` turns it into the outcome for one (runtime, collector) configuration; the
    /// lease classes are separate because the gate opens on either (`create_lease`, `attribute_lease`), so a row that only says "backward" cannot
    /// tell an adaptive lease from a hidden-root one.
    struct Row {
        fixture: &'static str,
        exit: i32,
        stdout: &'static str,
        /// The debug audit counts adaptive / hidden backward leases (the gate opens on either).
        adaptive: bool,
        hidden: bool,
        /// `Some(b)`: `ordered_leases > 0` is `b` (a forward counted edge, or its absence); `None` = not asserted.
        ordered: Option<bool>,
        /// Minimum `collections` / `arenas_destroyed` in (Pending, Eager); (0, 0) = no collection evidence required.
        min_collections: (u64, u64),
        min_destroyed: (u64, u64),
        /// A cycle is deliberately kept alive with the collector Off: `outstanding` must stay positive there (never an exact count,
        /// it is `leases.len()` and depends on arena grouping and temporaries). Drained elsewhere.
        retained_off: bool,
        /// Pending/Eager outcome when it differs from Off's `exit`/`stdout` (the collector reclaimed what Off retained).
        collected: Option<(i32, &'static str)>,
    }

    const fn row(fixture: &'static str, exit: i32, stdout: &'static str, adaptive: bool) -> Row {
        Row { fixture, exit, stdout, adaptive, hidden: false, ordered: None, min_collections: (0, 0), min_destroyed: (0, 0), retained_off: false, collected: None }
    }

    struct StatsExpect {
        gate_open: bool,
        min_collections: u64,
        min_destroyed: u64,
    }

    struct AuditExpect {
        adaptive: bool,
        hidden: bool,
        ordered: Option<bool>,
        /// `true`: `outstanding == 0`; `false`: `outstanding > 0`.
        drained: bool,
    }

    struct Expected {
        exit: i32,
        stdout: &'static str,
        stats: Option<StatsExpect>,
        audit: Option<AuditExpect>,
    }

    impl Row {
        fn expected(&self, debug: bool, mode: Collector) -> Expected {
            let (min_collections, min_destroyed) = match mode {
                Collector::Off => (0, 0),
                Collector::Pending => (self.min_collections.0, self.min_destroyed.0),
                Collector::Eager => (self.min_collections.1, self.min_destroyed.1),
            };
            let (exit, stdout) = match (mode, self.collected) {
                (Collector::Off, _) | (_, None) => (self.exit, self.stdout),
                (_, Some(collected)) => collected,
            };
            Expected {
                exit,
                stdout,
                stats: (mode != Collector::Off).then_some(StatsExpect { gate_open: self.adaptive || self.hidden, min_collections, min_destroyed }),
                audit: debug.then_some(AuditExpect { adaptive: self.adaptive, hidden: self.hidden, ordered: self.ordered, drained: !(self.retained_off && mode == Collector::Off) }),
            }
        }
    }

    /// Compares one run with its expectation; every mismatch names the counter.
    fn verify(want: &Expected, r: &Run) -> Result<(), String> {
        if (r.code, r.stdout.as_str()) != (Some(want.exit), want.stdout) {
            return Err(format!("exit/stdout {:?}/{:?}, expected {}/{:?}\n{}", r.code, r.stdout, want.exit, want.stdout, r.stderr));
        }
        match (&want.stats, gc_stats(&r.stderr)?) {
            (None, None) => {}
            (None, Some(s)) => return Err(format!("a disabled collector printed gc stats: {s:?}")),
            (Some(_), None) => return Err(format!("no gc stats line\n{}", r.stderr)),
            (Some(w), Some(s)) => {
                if s.backward_seen != u64::from(w.gate_open) {
                    return Err(format!("backward_seen: {s:?}"));
                }
                if !w.gate_open && !s.is_zero_collector() {
                    return Err(format!("the collector ran without a backward lease: {s:?}"));
                }
                if s.polls != s.collections {
                    return Err(format!("polls != collections (every executed poll of a successful run collects): {s:?}"));
                }
                if s.blocked != 0 {
                    return Err(format!("blocked != 0 (a collection was refused while a root was held): {s:?}"));
                }
                if s.collections < w.min_collections || s.arenas_destroyed < w.min_destroyed {
                    return Err(format!("collection evidence below {}/{}: {s:?}", w.min_collections, w.min_destroyed));
                }
            }
        }
        if let Some(w) = &want.audit {
            // The strict parser: one complete report, every violation counter 0 (ledger, release, live, aborts, unowned).
            let audit = parse_audit_report(&r.stderr).map_err(|e| format!("{e}\n{}", r.stderr))?;
            if (audit["adaptive_backward_leases"] > 0, audit["hidden_backward_leases"] > 0) != (w.adaptive, w.hidden) {
                return Err(format!("lease classes (adaptive, hidden) expected {:?}: {audit:?}", (w.adaptive, w.hidden)));
            }
            if let Some(ordered) = w.ordered {
                if (audit["ordered_leases"] > 0) != ordered {
                    return Err(format!("ordered_leases, positive expected {ordered}: {audit:?}"));
                }
            }
            if (audit["outstanding"] == 0) != w.drained {
                return Err(format!("outstanding, drained expected {}: {audit:?}", w.drained));
            }
        }
        Ok(())
    }

    const ROWS: &[Row] = &[
        row("conversion_matrix.bork", 28, "", false),
        row("conversion_none_and_returned_live.bork", 6, "", false),
        row("weak_live_to_ref.bork", 1, "1\n", true),
        row("weak_expired_to_none.bork", 0, "0\n0\n", false),
        row("back_to_plain_weak.bork", 1, "1\n1\n", true),
        row("elvis_ref.bork", 0, "1\n1\n7\n102\n7\n104\n", false),
        row("ref_to_arenaref_shortens_life.bork", 10, "1\n0\n", true),
        row("repeated_conversions.bork", 0, "600\n", false),
        // #526: the store alone converts the local; `Off` keeps the three cycles at the end.
        Row { retained_off: true, min_collections: (1, 1), min_destroyed: (6, 6), ..row("conversion_store.bork", 0, "2\n3\n3\n2\n3\n3\n4\n2\n0\n2\n4\n4\n4\n0\n3\n3\n2\n2\n", true) },
        // Task 2: paired adoption / plain control and the forward / structural / none no-gate controls.
        Row { retained_off: true, min_collections: (1, 1), ..row("s34a_holder_keeps_parent.bork", 1, "1\n", true) },
        row("s34c_plain_no_adoption.bork", 0, "0\n", false),
        row("none_ref.bork", 0, "0\n", false),
        Row { ordered: Some(true), ..row("forward_strong_ref.bork", 1, "1\n", false) },
        Row { ordered: Some(false), ..row("structural_ref.bork", 1, "1\n", false) },
        row("strong_to_ref_extends.bork", 10, "1\n0\n", true),
        row("not_lowered.bork", 0, "", false),
        // Task 3: Off retains the unreachable cycle, tracing reclaims it; the Weak witness sees the difference.
        Row { retained_off: true, collected: Some((0, "0\n")), min_collections: (1, 1), min_destroyed: (2, 2), ..row("s34b_unrooted_cycle.bork", 2, "2\n", true) },
        Row { retained_off: true, collected: Some((0, "1\n2\n3\n0\n0\n0\n")), min_collections: (1, 1), min_destroyed: (3, 3), ..row("rooted_cycle_abc.bork", 0, "1\n2\n3\n1\n2\n3\n", true) },
        Row { retained_off: true, collected: Some((127, "10111\n1\n0\n7\n")), min_collections: (1, 1), min_destroyed: (2, 2), ..row("weak_behind_loop_backedge.bork", 16, "10000\n0\n2\n2\n", true) },
        Row { retained_off: true, collected: Some((20, "2\n0\n")), min_collections: (1, 1), min_destroyed: (2, 2), ..row("weak_resurrected_then_released.bork", 22, "2\n2\n", true) },
        Row { retained_off: true, collected: Some((20, "2\n0\n")), min_collections: (1, 1), min_destroyed: (2, 2), ..row("weak_pin_protects_cycle.bork", 22, "2\n2\n", true) },
        Row { retained_off: true, collected: Some((0, "0\n1\n0\n0\n7\n2\n1\n1\n1\n7\n7\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("weak_eq_witnesses.bork", 0, "0\n0\n0\n0\n2\n2\n0\n0\n0\n2\n2\n", true) },
        Row { retained_off: true, min_collections: (1, 1), min_destroyed: (2, 2), ..row("weak_upgrade_in_guard_rooted.bork", 4, "4\n", true) },
        Row { retained_off: true, collected: Some((1, "1\n")), min_collections: (1, 1), min_destroyed: (2, 2), ..row("weak_upgrade_in_guard_unrooted.bork", 4, "4\n", true) },
        // Task 4: the only counted path runs through a container, an enum payload, a closure capture or a generic instance.
        Row { retained_off: true, collected: Some((228, "2\n0\n2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("vec_holds_ref_cycle.bork", 174, "2\n2\n2\n2\n", true) },
        Row { retained_off: true, collected: Some((228, "2\n0\n2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("segvec_holds_ref_cycle.bork", 174, "2\n2\n2\n2\n", true) },
        Row { retained_off: true, collected: Some((228, "2\n0\n2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("buf_holds_ref_cycle.bork", 174, "2\n2\n2\n2\n", true) },
        Row { retained_off: true, collected: Some((20, "2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("container_in_unreachable_graph.bork", 22, "2\n2\n", true) },
        Row { retained_off: true, collected: Some((220, "2\n2\n0\n")), min_collections: (1, 1), min_destroyed: (2, 2), ..row("enum_payload_ref_cycle.bork", 222, "2\n2\n2\n", true) },
        Row { retained_off: true, collected: Some((20, "2\n0\n")), min_collections: (1, 1), min_destroyed: (2, 2), ..row("closure_captures_ref_cycle.bork", 22, "2\n2\n", true) },
        Row { retained_off: true, collected: Some((20, "2\n0\n")), min_collections: (1, 1), min_destroyed: (2, 2), ..row("generic_ref_field.bork", 22, "2\n2\n", true) },
        // Task 5: promotion of an inner-scope value into a Ref slot (P1', verdict in the #443 plan), and independent observations.
        row("scoped_publication_attempt.bork", 77, "7\n7\n", false),
        // Task 5: two observation pins active at once, released independently.
        Row { retained_off: true, collected: Some((0, "2\n2\n2\n1\n1\n2\n1\n")), min_collections: (1, 1), min_destroyed: (6, 6), ..row("two_observations_independent.bork", 0, "2\n2\n2\n0\n0\n2\n0\n", true) },
        Row { retained_off: true, collected: Some((0, "2\n2\n2\n1\n1\n")), min_collections: (1, 1), min_destroyed: (2, 2), ..row("two_observations_same_cycle.bork", 0, "2\n2\n2\n0\n0\n", true) },
        // #481: growth of a Ref-holding container across a call boundary (relocating helper, callee-created container, forwarded container).
        Row { ordered: Some(true), retained_off: true, collected: Some((228, "2\n0\n2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("vec_grow_through_relocating_call.bork", 174, "2\n2\n2\n2\n", true) },
        Row { ordered: Some(true), retained_off: true, collected: Some((228, "2\n0\n2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("vec_grow_through_new_buffer_call.bork", 174, "2\n2\n2\n2\n", true) },
        Row { ordered: Some(true), retained_off: true, collected: Some((228, "2\n0\n2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("vec_grow_through_forwarding_call.bork", 174, "2\n2\n2\n2\n", true) },
        Row { ordered: Some(true), retained_off: true, collected: Some((228, "2\n0\n2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("segvec_grow_through_relocating_call.bork", 174, "2\n2\n2\n2\n", true) },
        Row { ordered: Some(true), retained_off: true, collected: Some((228, "2\n0\n2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("segvec_grow_through_new_buffer_call.bork", 174, "2\n2\n2\n2\n", true) },
        Row { ordered: Some(true), retained_off: true, collected: Some((228, "2\n0\n2\n0\n")), min_collections: (1, 1), min_destroyed: (4, 4), ..row("segvec_grow_through_forwarding_call.bork", 174, "2\n2\n2\n2\n", true) },
        // #499: containers of a live dynamic object grow and pop; the debug oracle re-traces the graph at every collection.
        // The oracle compares consecutive collections, so this row needs many of them.
        Row { retained_off: true, min_collections: (20, 50), ..row("epoch_containers_in_live_graph.bork", 66, "36\n6\n6\n", true) },
        // #530: a `Ref` read out of a field or a container beside an object in a scoped arena. Acyclic: drained in every configuration.
        row("inferred_parameter_passed_on.bork", 12, "", false),
        row("promote_of_a_reference.bork", 0, "12\n0\n12\n12\n12\n5\n", true),
        row("closure_type_argument_flows.bork", 0, "1\n6\n7\n11\n12\n15\n21\n5\n9\n3\n8\n14\n4\n", true),
        row("closure_of_a_callee_keeps_a_ref.bork", 10, "2\n4\n3\n1\n", true),
        row("unrelated_scoped_arena.bork", 21, "2\n3\n2\n3\n2\n3\n3\n2\n1\n", true),
        row("unrelated_scoped_arena_values.bork", 47, "2\n4\n2\n2\n2\n2\n2\n2\n2\n2\n3\n3\n3\n4\n2\n6\n2\n2\n", true),
    ];

    #[test]
    fn every_adaptive_fixture_has_one_row() {
        let mut on_disk: Vec<String> = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build/adaptive_refs"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".bork"))
            .collect();
        let mut rows: Vec<String> = ROWS.iter().map(|r| r.fixture.to_string()).collect();
        on_disk.sort();
        rows.sort();
        let mut unique = rows.clone();
        unique.dedup();
        assert_eq!(unique, rows, "duplicate row names");
        assert_eq!(on_disk, rows, "fixtures and rows differ");
        assert_eq!(ROWS.len(), 47, "the public adaptive corpus has 47 fixtures");
    }

    /// Every row in every configuration; ALL mismatches are collected (not just the first), so a mutation run shows exactly
    /// which rows detect it. 47 fixtures × 2 runtimes × 3 collector configurations = 282 unique configuration keys.
    #[test]
    fn adaptive_fixtures_match_their_rows_in_every_configuration() {
        let mut failures = Vec::new();
        let mut report = Vec::new();
        let mut seen: BTreeSet<(&'static str, bool, Collector)> = BTreeSet::new();
        for row in ROWS {
            for debug in [false, true] {
                let slot = build_cached(row.fixture, debug);
                let built = slot.get().unwrap();
                if !built.ok {
                    failures.push(format!("{} (debug={debug}): build failed (code={:?}, exists={}):\n{}", row.fixture, built.code, built.exists, built.stderr));
                    continue;
                }
                for collector in [Collector::Off, Collector::Pending, Collector::Eager] {
                    assert!(seen.insert((row.fixture, debug, collector)), "duplicate configuration key: {} debug={debug} {collector:?}", row.fixture);
                    let r = run(&built.bin, debug, collector);
                    let gc = r.stderr.lines().find(|l| l.starts_with("bork gc stats:")).map_or("-".to_string(), |l| l.trim_start_matches("bork gc stats: ").to_string());
                    let audit = r.stderr.lines().find(|l| l.starts_with("BORK_LEASE_AUDIT ordered_leases=")).map_or("-".to_string(), |l| l.trim_start_matches("BORK_LEASE_AUDIT ").to_string());
                    report.push(format!("| {} | {} | {:?} | {} | {} | {:?} | {} | {} |", row.fixture, if debug { "debug" } else { "release" }, collector, built.code.unwrap_or(-1), r.code.map_or("signal".to_string(), |c| c.to_string()), r.stdout, gc, audit));
                    if let Err(e) = verify(&row.expected(debug, collector), &r) {
                        failures.push(format!("ROW {} (debug={debug}, collector={collector:?}): {e}", row.fixture));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{} configuration(s) failed:\n{}", failures.len(), failures.join("\n"));
        assert_eq!(seen.len(), ROWS.len() * 2 * 3, "configuration key count");
        assert_eq!(seen.len(), 282, "the complete adaptive matrix is exactly 282 unique configurations");
        // Durable evidence of a fully successful matrix: only written when every configuration passed and
        // BORK_ADAPTIVE_MATRIX_REPORT names a file (BORK_ADAPTIVE_MATRIX_SHA records the tested revision).
        if let Some(path) = std::env::var_os("BORK_ADAPTIVE_MATRIX_REPORT") {
            let sha = std::env::var("BORK_ADAPTIVE_MATRIX_SHA").unwrap_or_else(|_| "unknown".into());
            let head = format!("# #450 matrix execution report ({} unique configurations)\n\nTested SHA: `{sha}`. Command: `BORK_ADAPTIVE_MATRIX_REPORT=<file> BORK_ADAPTIVE_MATRIX_SHA=<sha> cargo test -j1 --features codegen --test adaptive_refs adaptive_fixtures_match_their_rows_in_every_configuration -- --test-threads=1` (exit 0, every row below matched its expectation).\n\nColumns: build exit code, run exit code (`signal` = no exit code), stdout, `bork gc stats` (collecting modes; `-` = Off), `BORK_LEASE_AUDIT` report (debug runs; `-` = release).\n\n| fixture | run | collector | build exit | run exit | stdout | gc stats | lease audit |\n|---|---|---|---|---|---|---|---|\n", report.len());
            std::fs::write(path, format!("{head}{}\n", report.join("\n"))).unwrap();
        }
    }

    /// The program of issue #530, word for word, without the unrelated object, and with the object after the assignment. `ar.peer` is `None`
    /// here; the fixtures `unrelated_scoped_arena*.bork` store live references.
    #[test]
    fn the_program_of_issue_530_builds_and_runs() {
        let issue = "class Node {\n    peer: Ref<Node>\n}\nclass Other {\n    id: i32\n}\nfun main(): i32 {\n    val a: Ref<Node> = Node(None)\n    val b: Ref<Node> = Node(None)\n    val o: ArenaRef<Other> = Other(1)\n\
    if val ar = a {\n        if val br = b {\n            br.peer = ar.peer\n        }\n    }\n    return 0\n}\n";
        let other = "    val o: ArenaRef<Other> = Other(1)\n";
        for (name, source) in [
            ("issue-530", issue.to_string()),
            ("issue-530-without", issue.replace(other, "").replace("class Other {\n    id: i32\n}\n", "")),
            ("issue-530-after", issue.replace(other, "").replace("    return 0", &format!("{other}    return 0"))),
        ] {
            let path = scratch(&format!("{name}.bork"));
            std::fs::write(&path, &source).unwrap();
            assert_eq!(source.contains("Other"), name != "issue-530-without", "{source}");
            for debug in [false, true] {
                let bin = scratch(&format!("{name}{}", if debug { "-g" } else { "" }));
                let built = Command::new(bork()).arg("build").args(debug.then_some("-g")).arg("-o").arg(&bin).arg(&path).output().unwrap();
                assert!(built.status.success(), "{name} (debug={debug}):\n{}", String::from_utf8_lossy(&built.stderr));
                // Under the lease audit in the debug runtime: no violation, and no lease left.
                verify(&row("", 0, "", false).expected(debug, Collector::Off), &run(&bin, debug, Collector::Off)).unwrap_or_else(|e| panic!("{name} (debug={debug}): {e}"));
            }
        }
    }

    /// The class separation is live: the same gate bit with the adaptive and hidden counts swapped must fail, and so must
    /// a wrong drained expectation. (No fixture has a hidden lease yet; the swapped row is checked against the adaptive one.)
    /// The counter invariants are live: a stats line with `polls != collections`, or with `blocked > 0`, is rejected.
    #[test]
    fn inconsistent_gc_counters_are_rejected() {
        let ok = Expected { exit: 0, stdout: "", stats: Some(StatsExpect { gate_open: true, min_collections: 0, min_destroyed: 0 }), audit: None };
        let run_with = |stats: &str| Run { code: Some(0), stdout: String::new(), stderr: format!("bork gc stats: {stats}\n") };
        verify(&ok, &run_with("polls=3 blocked=0 collections=3 arenas_destroyed=0 backward_seen=1")).expect("consistent counters pass");
        let polls = verify(&ok, &run_with("polls=3 blocked=0 collections=2 arenas_destroyed=0 backward_seen=1")).unwrap_err();
        assert!(polls.contains("polls != collections"), "{polls}");
        let blocked = verify(&ok, &run_with("polls=3 blocked=1 collections=3 arenas_destroyed=0 backward_seen=1")).unwrap_err();
        assert!(blocked.contains("blocked != 0"), "{blocked}");
    }

    #[test]
    fn a_swapped_lease_class_is_detected() {
        let adaptive = ROWS.iter().find(|r| r.fixture == "weak_live_to_ref.bork").unwrap();
        let slot = build_cached(adaptive.fixture, true);
        let built = slot.get().unwrap();
        assert!(built.ok, "{}: {}", adaptive.fixture, built.stderr);
        let r = run(&built.bin, true, Collector::Pending);
        verify(&adaptive.expected(true, Collector::Pending), &r).unwrap();
        let swapped = Row { adaptive: false, hidden: true, ..row(adaptive.fixture, adaptive.exit, adaptive.stdout, false) };
        let err = verify(&swapped.expected(true, Collector::Pending), &r).unwrap_err();
        assert!(err.contains("lease classes") && err.contains("adaptive_backward_leases"), "{err}");
        let undrained = Row { retained_off: true, ..row(adaptive.fixture, adaptive.exit, adaptive.stdout, true) };
        assert!(verify(&undrained.expected(true, Collector::Off), &run(&built.bin, true, Collector::Off)).unwrap_err().contains("outstanding"));
    }

    /// The discriminating phase of `weak_live_to_ref`: the same program with a plain `ArenaRef` slot (no conversion, a Weak that
    /// expires with the block) reads None, so exit 1 above proves the converted handle really holds a counted lease.
    #[test]
    fn weak_live_to_ref_would_fail_with_a_plain_weak() {
        let source = std::fs::read_to_string(fixture("weak_live_to_ref.bork")).unwrap().replace("held: Ref<Node>", "held: ArenaRef<Node>");
        let path = scratch("weak_live_twin.bork");
        std::fs::write(&path, source).unwrap();
        let bin = scratch("weak_live_twin");
        let out = Command::new(bork()).arg("build").arg("-o").arg(&bin).arg(&path).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let r = run(&bin, false, Collector::Off);
        assert_eq!((r.code, r.stdout.as_str()), (Some(100), "100\n"), "{}", r.stderr);
    }

    /// Every adaptive fixture builds through the public CLI, with no environment variable and no gate bypass.
    #[test]
    fn every_fixture_builds_through_the_public_cli() {
        for row in ROWS {
            let slot = build_cached(row.fixture, false);
            let built = slot.get().unwrap();
            assert!(built.ok, "{}: public build failed (code={:?}, exists={}):\n{}", row.fixture, built.code, built.exists, built.stderr);
        }
    }

    /// The retired `not_lowered.bork` build-fail sample must not be reintroduced (other build-fail fixtures in that directory
    /// are legitimate and are not constrained by this test).
    #[test]
    fn retired_not_lowered_build_fail_sample_stays_removed() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build_fail/adaptive_refs/not_lowered.bork");
        assert!(!path.exists(), "{} must stay removed after #450", path.display());
    }

    /// Task 6: an invalid program stays rejected by `check` AND by the build, not by the build alone.
    #[test]
    fn an_escape_error_is_rejected_by_check_and_by_the_build() {
        let base = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/check_fail/option/return_some_loop_local.bork")).unwrap();
        let tainted = base.replace("fun make(): A? {", "fun make(unused: Ref<P>): A? {").replace("show(make())", "show(make(None))");
        let path = scratch("tainted_escape.bork");
        std::fs::write(&path, tainted).unwrap();
        let checked = Command::new(bork()).arg(&path).output().unwrap();
        assert!(!checked.status.success() && String::from_utf8_lossy(&checked.stderr).contains("declared inside a loop"), "{}", String::from_utf8_lossy(&checked.stderr));
        let built = Command::new(bork()).arg("build").arg("-o").arg(scratch("tainted_escape")).arg(&path).output().unwrap();
        assert!(!built.status.success() && String::from_utf8_lossy(&built.stderr).contains("declared inside a loop"), "{}", String::from_utf8_lossy(&built.stderr));
    }
}

/// #443 / #446: a function that mentions an adaptive `Ref<T>` keeps its escape diagnostics (it used to lose them).
#[test]
fn escape_diagnostics_survive_an_adaptive_ref_in_the_same_function() {
    let base = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/check_fail/option/return_some_loop_local.bork")).unwrap();
    let plain = check(&base);
    assert!(plain.diagnostics.iter().any(|d| d.message.contains("declared inside a loop")), "{:?}", plain.diagnostics);
    let tainted = check(&base.replace("fun make(): A? {", "fun make(unused: Ref<P>): A? {").replace("show(make())", "show(make(None))"));
    assert!(tainted.diagnostics.iter().any(|d| d.message.contains("declared inside a loop")), "the escape error vanished: {:?}", tainted.diagnostics);
}
