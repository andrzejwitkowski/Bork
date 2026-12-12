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

/// Every function whose header ends in `{` gets an unused `Ref<__Probe>` local. Returns the program, the number of probes
/// inserted and the number of `fun` headers seen, so a test can require that the taint really reached the functions.
fn taint(source: &str) -> (String, usize, usize) {
    let (mut out, mut inserted, mut headers) = (String::new(), 0, 0);
    for line in source.lines() {
        let t = line.trim_start();
        // A header that opens a body: brace-less trait items declare no function body and are not counted.
        let header = (t.starts_with("fun ") || t.starts_with("private fun ") || t.starts_with("unsafe fun ")) && line.contains('{');
        headers += usize::from(header);
        // The first `{` of a function header opens its body (a header holds no other brace): one-line functions included.
        match line.split_once('{').filter(|_| header) {
            Some((head, rest)) => {
                out.push_str(&format!("{head}{{\n    val __probe: Ref<__Probe> = None\n{rest}\n"));
                inserted += 1;
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out.push_str("class __Probe { x: i32 }\n");
    (out, inserted, headers)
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
/// adaptive `Ref`; at least `at_least` programs are compared, and the taint reached at least 90% of the `fun` headers.
fn assert_kept(dirs: &[&str], severity: Severity, at_least: usize) {
    let (mut compared, mut diffs) = (0, Vec::new());
    let (mut inserted, mut headers) = (0, 0);
    for path in dirs.iter().flat_map(|d| corpus(d)) {
        let source = fs::read_to_string(&path).unwrap();
        let base = messages(&source, severity.clone());
        if base.is_empty() {
            continue;
        }
        let (tainted, i, h) = taint(&source);
        (inserted, headers) = (inserted + i, headers + h);
        compared += 1;
        let after = messages(&tainted, severity.clone());
        if after != base {
            diffs.push(format!("{}:\n  plain   {base:?}\n  tainted {after:?}", path.display()));
        }
    }
    assert!(diffs.is_empty(), "diagnostics changed once every function mentions an adaptive Ref:\n{}", diffs.join("\n"));
    assert!(compared >= at_least, "only {compared} programs compared; the corpus moved");
    assert!(inserted * 10 >= headers * 9, "the taint reached {inserted} of {headers} function headers");
}

#[test]
fn error_diagnostics_of_check_fail_survive_an_adaptive_local_in_every_function() {
    assert_kept(&["check_fail"], Severity::Error, 40);
}

#[test]
fn ref_expiry_warnings_survive_an_adaptive_local_in_every_function() {
    assert_kept(&["check", "build", "check_fail"], Severity::Warning, 2);
}

/// The taint itself: it inserts a probe in a function, and the probe is an adaptive `Ref` the checker accepts.
#[test]
fn the_taint_inserts_a_checked_adaptive_local() {
    let (tainted, inserted, headers) = taint("fun main(): i32 {\n    return 0\n}\n");
    assert_eq!((inserted, headers), (1, 1));
    assert!(tainted.contains("val __probe: Ref<__Probe> = None"));
    assert!(check(&tainted).is_ok(), "{:?}", check(&tainted).diagnostics);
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
