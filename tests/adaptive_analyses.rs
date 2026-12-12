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

/// Gives every function body an unused `Ref<__Probe>` as its first statement. A `fun` keyword (anywhere in a line, so
/// `impl T for P { fun eq(..) { .. } }` too) arms the next `{`, also on a later line (multi-line parameter lists); a
/// brace-less trait item is disarmed by the next `fun` or `}`. `//` comments are not scanned.
fn taint(source: &str) -> String {
    let probe = "{\n    val __probe: Ref<__Probe> = None\n";
    let (mut out, mut armed) = (String::new(), false);
    for line in source.lines() {
        let (code, comment) = line.split_once("//").map_or((line, ""), |(c, rest)| (c, rest));
        let bytes = code.as_bytes();
        for (i, c) in code.char_indices() {
            let word_start = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if code[i..].starts_with("fun ") && word_start {
                armed = true;
            }
            match c {
                '{' if armed => {
                    out.push_str(probe);
                    armed = false;
                }
                '}' => {
                    armed = false;
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
        if !comment.is_empty() || line.contains("//") {
            out.push_str("//");
            out.push_str(comment);
        }
        out.push('\n');
    }
    out.push_str("class __Probe { x: i32 }\n");
    out
}

/// `(function bodies, bodies whose first statement is the probe)` of the PARSED program (no prelude, no type check, so it
/// applies to `check_fail` programs too): functions, class methods and impl methods.
fn probe_reach(program: &bork::Program) -> (usize, usize) {
    let all: Vec<&bork::Function> = program
        .functions
        .iter()
        .chain(program.classes.iter().flat_map(|c| &c.methods))
        .chain(program.impls.iter().flat_map(|i| &i.methods))
        .collect();
    let probed = all.iter().filter(|f| matches!(f.body.stmts.first(), Some(bork::Stmt::VarDecl { name, .. }) if name == "__probe")).count();
    (all.len(), probed)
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
    let (mut compared, mut diffs, mut bodies) = (0, Vec::new(), 0);
    for path in dirs.iter().flat_map(|d| corpus(d)) {
        let source = fs::read_to_string(&path).unwrap();
        let base = messages(&source, severity.clone());
        if base.is_empty() {
            continue;
        }
        let tainted = taint(&source);
        // Exact, per compared file: every function body of the parsed program carries the probe.
        if let Ok(parsed) = bork::parse(&tainted) {
            let (total, probed) = probe_reach(&parsed);
            assert_eq!(probed, total, "{}: the taint missed {} of {total} function bodies", path.display(), total - probed);
            bodies += total;
        } else {
            assert!(bork::parse(&source).is_err(), "{}: the taint broke parsing", path.display());
        }
        compared += 1;
        let after = messages(&tainted, severity.clone());
        if after != base {
            diffs.push(format!("{}:\n  plain   {base:?}\n  tainted {after:?}", path.display()));
        }
    }
    assert!(diffs.is_empty(), "diagnostics changed once every function mentions an adaptive Ref:\n{}", diffs.join("\n"));
    assert!(compared >= at_least, "only {compared} programs compared; the corpus moved");
    assert!(bodies >= compared, "only {bodies} function bodies tainted");
}

#[test]
fn error_diagnostics_of_check_fail_survive_an_adaptive_local_in_every_function() {
    assert_kept(&["check_fail"], Severity::Error, 40);
}

#[test]
fn ref_expiry_warnings_survive_an_adaptive_local_in_every_function() {
    assert_kept(&["check", "build", "check_fail"], Severity::Warning, 2);
}

/// The taint itself, on the shapes that defeat a line-based edit: one-line bodies, `impl .. { fun .. }` on one line,
/// multi-line parameter lists, brace-less trait items, class methods, and a comment holding `fun`.
#[test]
fn the_taint_reaches_every_function_shape() {
    let source = "trait Area { fun area(): f64\n fun scaled(k: f64): f64 }\nclass P { v: i32\n fun get(): i32 { return v } }\nimpl Area for P { fun area(): f64 { return 1.0 }\n fun scaled(k: f64): f64 { return k } }\nfun add(a: i32,\n    b: i32): i32 {\n    return a + b\n}\n// fun commented() {\nfun main(): i32 { return add(1, 2) }\n";
    let tainted = taint(source);
    let parsed = bork::parse(&tainted).unwrap_or_else(|e| panic!("{e:?}\n{tainted}"));
    assert_eq!(probe_reach(&parsed), (5, 5), "{tainted}");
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
