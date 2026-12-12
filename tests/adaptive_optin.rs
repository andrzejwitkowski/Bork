//! #443 opt-in executable path for adaptive `Ref<T>` (`BORK_EXPERIMENTAL_ADAPTIVE_REF=1`, removed with the public
//! activation). The variable lifts only the `AdaptiveRef` capability gate: the MIR verifiers still run on the result.
//! Conversions lower to `RefOp::Rehome` typed by the destination (RFC 0008 3.3), in planner and executable MIR alike.

use bork::frontend::check;
use bork::mir::build::{build_function_results_with, build_program_for_planner};
use bork::mir::print::print_body;
use std::path::{Path, PathBuf};
use std::process::Command;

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
fn default_build_rejects_adaptive_ref_and_opt_in_accepts_it() {
    let (mono, tcx) = mono_of(CONVERT);
    let default = build_function_results_with(&mono, &tcx, false).unwrap_err();
    assert!(format!("{default:?}").contains("AdaptiveRef"), "{default:?}");
    let results = build_function_results_with(&mono, &tcx, true).expect("opt-in builds");
    assert!(results.iter().all(Result::is_ok), "{:?}", results.iter().filter_map(|r| r.as_ref().err()).collect::<Vec<_>>());
}

#[test]
fn conversions_lower_to_rehome_typed_by_the_destination() {
    let (mono, tcx) = mono_of(CONVERT);
    let opt_in = texts(build_function_results_with(&mono, &tcx, true).unwrap().into_iter().map(Result::unwrap).collect(), &tcx);
    let planner = texts(build_program_for_planner(&mono, &tcx).unwrap(), &tcx);
    for mir in [&opt_in, &planner] {
        let widen = function_text(mir, "widen");
        assert!(widen.contains("ref_rehome_adaptive owner=current"), "ArenaRef -> Ref rehomes adaptively:\n{widen}");
        let narrow = function_text(mir, "narrow");
        assert!(narrow.contains("ref_rehome owner=current"), "Ref -> ArenaRef rehomes plainly:\n{narrow}");
        assert!(!narrow.contains("rehome_adaptive owner=current"), "{narrow}");
    }
    // Planner and executable builds agree on how many handles each function re-creates.
    let count = |mir: &[String], f: &str| function_text(mir, f).matches("ref_rehome").count();
    for f in ["widen", "narrow", "main"] {
        assert_eq!(count(&opt_in, f), count(&planner, f), "{f}");
    }
}

/// A returned, a field-derived and a generic-instance conversion keep the planner's placement: the field read is a
/// `ref_clone` of the field place (the unresolved-read rule of `promote_unknown`), and `Rehome` only sees its temporary.
#[test]
fn field_derived_conversion_reads_the_field_through_a_clone() {
    let src = "class Node { id: i32 }\nclass Holder { r: ArenaRef<Node> }\nfun fromField(h: Holder): Ref<Node> { val r: Ref<Node> = h.r\n return r }\nfun id<T>(x: T): T { return x }\nfun main() { val n = Node(1)\n val a: ArenaRef<Node> = n\n val h = Holder(a)\n val r = fromField(h)\n val g: Ref<Node> = id(a) }\n";
    let (mono, tcx) = mono_of(src);
    let mir = texts(build_function_results_with(&mono, &tcx, true).unwrap().into_iter().map(Result::unwrap).collect(), &tcx);
    let f = function_text(&mir, "fromField");
    assert!(f.contains("ref_clone copy _1.0"), "{f}");
    assert!(f.contains("ref_rehome_adaptive owner=current move"), "the rehome consumes its temporary:\n{f}");
    let plan: Vec<_> = mono.memory_plan.allocations.iter().filter(|a| a.class_name == "Node").collect();
    assert!(!plan.is_empty() && plan.iter().all(|a| a.lifetime_domain == bork::mir::plan::LifetimeDomain::Program), "{plan:?}");
}

fn bork() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bork"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bork-adaptive-optin");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// Builds with the opt-in (`debug` = `-g` runtime) and runs with the lease audit; returns exit code and stderr.
fn build_and_run(fixture: &str, debug: bool) -> (i32, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/adaptive_refs_pending").join(fixture);
    let bin = scratch(&format!("{fixture}{}", if debug { "-g" } else { "" }));
    let mut build = Command::new(bork());
    build.env("BORK_EXPERIMENTAL_ADAPTIVE_REF", "1").arg("build");
    if debug {
        build.arg("-g");
    }
    let out = build.arg("-o").arg(&bin).arg(&path).output().unwrap();
    assert!(out.status.success(), "{fixture}: build failed:\n{}", String::from_utf8_lossy(&out.stderr));
    let run = Command::new(&bin).env("BORK_LEASE_AUDIT", "1").output().unwrap();
    (run.status.code().unwrap_or(-1), String::from_utf8_lossy(&run.stderr).into_owned())
}

fn assert_ledger_clean(stderr: &str) {
    let report = stderr.lines().find(|l| l.starts_with("BORK_LEASE_AUDIT ordered_leases=")).unwrap_or_else(|| panic!("no audit report:\n{stderr}"));
    for field in ["ledger_mismatch=0", "unmatched_release=0", "live_mismatch=0", "invariant_aborts=0", "outstanding=0", "unowned_handles=0"] {
        assert!(report.contains(field), "{field} missing in {report}");
    }
}

/// Each fixture's expectation is its own row: exit code, and (debug runtime) a ledger-consistent audit, so a
/// converted handle's source temporary is released exactly once (a double or missing release breaks the ledger).
#[test]
fn opt_in_conversions_run_with_exactly_once_release() {
    for (fixture, exit) in [("conversion_matrix.bork", 28), ("conversion_none_and_escape.bork", 6)] {
        let (code, _) = build_and_run(fixture, false);
        assert_eq!(code, exit, "{fixture} (release)");
        let (code, stderr) = build_and_run(fixture, true);
        assert_eq!(code, exit, "{fixture} (debug)\n{stderr}");
        assert_ledger_clean(&stderr);
    }
}

#[test]
fn without_the_opt_in_the_binary_still_rejects_adaptive_ref() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/adaptive_refs_pending/conversion_matrix.bork");
    let out = Command::new(bork()).env_remove("BORK_EXPERIMENTAL_ADAPTIVE_REF").arg("build").arg("-o").arg(scratch("rejected")).arg(&path).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("adaptive `Ref<T>` is not supported"), "{}", String::from_utf8_lossy(&out.stderr));
}

/// Task 6 audit (#443): the lifetime analyses of `check` (`AdaptiveTaint`, `Mode::Lifetimes`) silently skip every function
/// that mentions an adaptive `Ref<T>`, so an escape error that the same function reports without it disappears, and the
/// opt-in build then accepts it (the debug runtime aborts with an invalid handle access). The opt-in does not cause this
/// (it only affects the executable build), but it is a soundness gap that must close before the public activation.
#[test]
#[ignore = "known gap: lifetime analyses skip functions touching Ref<T> (#386); blocks the public activation (Part 5)"]
fn escape_diagnostics_survive_an_adaptive_ref_in_the_same_function() {
    let base = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/check_fail/option/return_some_loop_local.bork")).unwrap();
    let plain = check(&base);
    assert!(plain.diagnostics.iter().any(|d| d.message.contains("declared inside a loop")), "{:?}", plain.diagnostics);
    let tainted = check(&base.replace("fun make(): A? {", "fun make(unused: Ref<P>): A? {").replace("show(make())", "show(make(None))"));
    assert!(tainted.diagnostics.iter().any(|d| d.message.contains("declared inside a loop")), "the escape error vanished: {:?}", tainted.diagnostics);
}
