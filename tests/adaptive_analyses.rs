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

/// An unused `Ref<__Probe>` local at the top of every function whose `{` ends its header line.
fn taint(source: &str) -> String {
    let mut out = String::new();
    for line in source.lines() {
        out.push_str(line);
        out.push('\n');
        let t = line.trim_start();
        if (t.starts_with("fun ") || t.starts_with("private fun ") || t.starts_with("unsafe fun ")) && line.trim_end().ends_with('{') {
            out.push_str("    val __probe: Ref<__Probe> = None\n");
        }
    }
    out.push_str("class __Probe { x: i32 }\n");
    out
}

fn messages(source: &str, sev: Severity) -> Vec<String> {
    let result = check(source);
    let mut found: Vec<String> = result.diagnostics.iter().chain(&result.warnings).filter(|d| d.severity == sev).map(|d| d.message.clone()).collect();
    found.sort();
    found
}

fn assert_kept(dirs: &[&str], severity: Severity, at_least: usize) {
    let (mut compared, mut lost) = (0, Vec::new());
    for path in dirs.iter().flat_map(|d| corpus(d)) {
        let source = fs::read_to_string(&path).unwrap();
        let base = messages(&source, severity.clone());
        if base.is_empty() {
            continue;
        }
        let tainted = messages(&taint(&source), severity.clone());
        compared += 1;
        for m in &base {
            if !tainted.contains(m) {
                lost.push(format!("{}: `{m}`", path.display()));
            }
        }
    }
    assert!(lost.is_empty(), "diagnostics lost once every function mentions an adaptive Ref:\n{}", lost.join("\n"));
    assert!(compared >= at_least, "only {compared} programs compared; the corpus moved");
}

#[test]
fn error_diagnostics_of_check_fail_survive_an_adaptive_local_in_every_function() {
    assert_kept(&["check_fail"], Severity::Error, 40);
}

#[test]
fn ref_expiry_warnings_survive_an_adaptive_local_in_every_function() {
    assert_kept(&["check", "build", "check_fail"], Severity::Warning, 1);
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
