//! #443 / #446: the lifetime analyses of `check` (escape, borrows, ref_expiry, interprocedural stores) see functions that
//! mention an adaptive `Ref<T>`. They used to skip them (`AdaptiveTaint`), which hid escape errors, and the opt-in build then
//! emitted programs that abort at run time.
//!
//! Differential over the corpus: every function of a program gets an unused adaptive local, and every diagnostic the plain
//! program reports (errors for `check_fail`, warnings elsewhere) must still be reported.

use bork::diag::Severity;
use bork::frontend::check;
use std::fs;
use std::path::{Path, PathBuf};

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "bork") {
            out.push(path);
        }
    }
}

fn corpus(sub: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect(&Path::new(env!("CARGO_MANIFEST_DIR")).join("programs").join(sub), &mut files);
    files.sort();
    files
}

/// Every function header whose line holds its `{` gets an unused `Ref<__Probe>` local (one-line functions included).
/// How far this really reaches is measured on the checked program, not on this text: see `the_taint_reaches_the_functions`.
fn taint(source: &str) -> String {
    let mut out = String::new();
    for line in source.lines() {
        let t = line.trim_start();
        let header = t.starts_with("fun ") || t.starts_with("private fun ") || t.starts_with("unsafe fun ");
        // The first `{` of a function header opens its body (a header holds no other brace).
        match line.split_once('{').filter(|_| header) {
            Some((head, rest)) => out.push_str(&format!("{head}{{\n    val __probe: Ref<__Probe> = None\n{rest}\n")),
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out.push_str("class __Probe { x: i32 }\n");
    out
}

/// `(user functions, user functions that mention an adaptive Ref)` of a program that checks clean, from its HIR. A user
/// function is one whose simple name is declared with `fun` in `source` (prelude functions such as `Vec.push` are HIR
/// functions too and must not dilute the measurement).
fn taint_reach(source: &str) -> (usize, usize) {
    let mut result = check(source);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let hir = result.hir.take().unwrap();
    let tcx = result.tcx;
    let declared: std::collections::HashSet<&str> = source
        .lines()
        .filter_map(|l| l.trim_start().split_once("fun ").filter(|(pre, _)| pre.is_empty() || pre.trim() == "private" || pre.trim() == "unsafe").map(|(_, rest)| rest))
        .filter_map(|rest| rest.split(|c: char| !(c.is_alphanumeric() || c == '_')).next())
        .collect();
    let simple = |name: &str| name.rsplit('.').next().unwrap().split('<').next().unwrap().to_owned();
    let user: Vec<_> = hir.functions.iter().filter(|f| f.env_params.is_none() && declared.contains(simple(&f.name).as_str())).collect();
    let touched = user
        .iter()
        .filter(|f| {
            let mut body = f.body.clone();
            let mut found = false;
            bork::hir::resolve_types(&mut body, &mut |ty| {
                found |= tcx.is_adap_ref(ty);
                ty
            });
            found
        })
        .count();
    (user.len(), touched)
}

/// The program checks clean AND its neutral (lifetime-analysis) MIR builds for every function, so the analyses the
/// assertions below rely on really ran on it (`ref_expiry_warnings` returns no warnings when either step fails).
fn assert_analysed(source: &str) {
    let mut result = check(source);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report).expect("monomorphizes");
    for r in bork::mir::build::build_function_results_neutral(&mono, &result.tcx).expect("neutral MIR builds") {
        r.expect("every function builds in the lifetime mode");
    }
}

/// Diagnostics of `severity` as a sorted list WITH duplicates: how many times each is reported matters.
fn messages(source: &str, sev: Severity) -> Vec<String> {
    let result = check(source);
    let mut found: Vec<String> = result.diagnostics.iter().chain(&result.warnings).filter(|d| d.severity == sev).map(|d| d.message.clone()).collect();
    found.sort();
    found
}

/// Every program that reports a diagnostic of `severity` reports exactly the same multiset once every function mentions an
/// adaptive `Ref`; at least `at_least` programs are compared.
fn assert_kept(dirs: &[&str], severity: Severity, at_least: usize) {
    let (mut compared, mut diffs) = (0, Vec::new());
    for path in dirs.iter().flat_map(|d| corpus(d)) {
        let source = fs::read_to_string(&path).unwrap();
        let base = messages(&source, severity.clone());
        if base.is_empty() {
            continue;
        }
        let tainted = taint(&source);
        compared += 1;
        let after = messages(&tainted, severity.clone());
        if after != base {
            diffs.push(format!("{}:\n  plain   {base:?}\n  tainted {after:?}", path.display()));
        }
    }
    assert!(diffs.is_empty(), "diagnostics changed once every function mentions an adaptive Ref:\n{}", diffs.join("\n"));
    assert!(compared >= at_least, "only {compared} programs compared; the corpus moved");
}

#[test]
fn error_diagnostics_of_check_fail_survive_an_adaptive_local_in_every_function() {
    assert_kept(&["check_fail"], Severity::Error, 40);
}

#[test]
fn ref_expiry_warnings_survive_an_adaptive_local_in_every_function() {
    assert_kept(&["check", "build", "check_fail"], Severity::Warning, 2);
}

/// The taint reaches the functions, measured on the checked HIR (not on text) of every `build` and `check` program that
/// still checks clean once tainted (`check_fail` programs have no HIR). At least 90% of the user functions must mention
/// the adaptive probe, and the measurement itself is exercised on a program where it must be 100%.
#[test]
fn the_taint_reaches_the_functions() {
    assert_eq!(taint_reach(&taint("fun a(): i32 { return 1 }\nfun main(): i32 {\n    return a()\n}\n")), (2, 2));
    let (mut total, mut touched, mut programs) = (0, 0, 0);
    for path in ["build", "check"].into_iter().flat_map(corpus) {
        let tainted = taint(&fs::read_to_string(&path).unwrap());
        if !check(&tainted).is_ok() {
            continue;
        }
        let (t, k) = taint_reach(&tainted);
        (total, touched, programs) = (total + t, touched + k, programs + 1);
    }
    assert!(programs >= 100, "only {programs} programs measured");
    assert!(touched * 10 >= total * 9, "the taint reached {touched} of {total} user functions");
}

/// Neutral and lifetime builds lower every adaptive program of the adaptive corpora: a silent `Err(_)` in `check` would
/// otherwise skip the analyses again.
#[test]
fn adaptive_programs_build_in_the_lifetime_modes() {
    let mut built = 0;
    for path in ["check/adaptive_refs", "adaptive_refs_pending"].into_iter().flat_map(corpus) {
        let mut result = check(&fs::read_to_string(&path).unwrap());
        assert!(result.is_ok(), "{}: {:?}", path.display(), result.diagnostics);
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mono = bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report).unwrap();
        let results = bork::mir::build::build_function_results_neutral(&mono, &result.tcx).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
        for r in results {
            r.unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
        }
        built += 1;
    }
    assert!(built >= 3, "{built}");
}

/// `ref_expiry` predicts an expired field only for a plain `ArenaRef` store. The same program with an adaptive `Ref` field
/// holds a counted lease, so it must not warn (PR #445 review); the `ArenaRef` original still warns.
#[test]
fn ref_expiry_warns_for_arena_ref_fields_only() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build/arena_refs/ref_field_assigned_from_inner_scope.bork");
    let plain = fs::read_to_string(path).unwrap();
    let expired = |m: &String| m.contains("is freed at the end of its block");
    assert!(messages(&plain, Severity::Warning).iter().any(expired), "the ArenaRef program must keep its warning");
    let adaptive = plain.replace("ArenaRef<Node>", "Ref<Node>");
    assert_analysed(&plain);
    assert_analysed(&adaptive);
    let found = messages(&adaptive, Severity::Warning);
    assert!(!found.iter().any(expired), "a counted adaptive field does not expire: {found:?}");
}

/// The closure-capture twin: a `move` closure capturing a plain `ArenaRef`, stored in a field of an outer object, is warned
/// about; the same program with an adaptive `Ref` capture holds a counted lease and is not.
#[test]
fn ref_expiry_warns_for_arena_ref_closure_captures_only() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build/closures/closure_field_ref_outer_block.bork");
    let plain = fs::read_to_string(path).unwrap();
    let expired = |m: &String| m.contains("is freed at the end of its block");
    assert_eq!(messages(&plain, Severity::Warning).iter().filter(|m| expired(m)).count(), 1, "the ArenaRef program must keep its single warning");
    let adaptive = plain.replace("ArenaRef<Node>", "Ref<Node>");
    assert_analysed(&plain);
    assert_analysed(&adaptive);
    let found = messages(&adaptive, Severity::Warning);
    assert!(!found.iter().any(expired), "an adaptive capture does not expire: {found:?}");
}
