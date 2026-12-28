//! Walk `programs/` and run each `.bork` file according to its parent directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Suite {
    Build,
    Check,
    CheckFail,
    BuildFail,
}

#[derive(Debug, Default)]
struct Directives {
    exit: Option<i32>,
    stdout: Option<String>,
    diag: Vec<String>,
    /// `// at: LINE:COL`: an error is reported at exactly this position.
    at: Vec<String>,
    /// `// note-at: LINE:COL`: a note is reported at exactly this position.
    note_at: Vec<String>,
}

fn programs_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("programs")
}

fn suite_from_dir(dir: &Path) -> Option<Suite> {
    let name = dir.file_name()?.to_string_lossy();
    match name.as_ref() {
        "build" => Some(Suite::Build),
        "check" => Some(Suite::Check),
        "check_fail" => Some(Suite::CheckFail),
        "build_fail" => Some(Suite::BuildFail),
        _ => None,
    }
}

fn parse_directives(source: &str) -> Directives {
    let mut d = Directives::default();
    for line in source.lines().take(30) {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("//") else {
            continue;
        };
        let rest = rest.trim();
        if let Some(v) = rest.strip_prefix("exit:") {
            d.exit = Some(
                v.trim()
                    .parse()
                    .expect("malformed `// exit:` directive in programs corpus"),
            );
        } else if let Some(v) = rest.strip_prefix("stdout:") {
            let s = v.trim().replace("\\n", "\n");
            d.stdout = Some(s);
        } else if let Some(v) = rest.strip_prefix("diag:") {
            d.diag.push(v.trim().to_string());
        } else if let Some(v) = rest.strip_prefix("at:") {
            d.at.push(v.trim().to_string());
        } else if let Some(v) = rest.strip_prefix("note-at:") {
            d.note_at.push(v.trim().to_string());
        }
    }
    d
}

fn collect_suite_tree(suite_dir: &Path, suite: Suite, out: &mut Vec<(Suite, PathBuf)>) {
    for entry in fs::read_dir(suite_dir).unwrap().filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_suite_tree(&path, suite, out);
        } else if path.extension().is_some_and(|e| e == "bork") {
            out.push((suite, path));
        }
    }
}

fn collect_bork_files(dir: &Path, out: &mut Vec<(Suite, PathBuf)>) {
    for entry in fs::read_dir(dir).expect("read programs dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(suite) = suite_from_dir(&path) {
                collect_suite_tree(&path, suite, out);
            }
        }
    }
}

fn bork_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bork"))
}

/// Adaptive `Ref<T>` fixtures live in `programs/build/adaptive_refs/` and are covered cell-by-cell by the
/// dedicated matrix harness (`tests/adaptive_refs.rs`): they open the backward gate by design and their
/// exit/stdout depend on the collector configuration, so the legacy strict-equivalence assertions below
/// must not see them.
fn in_adaptive_dir(path: &Path) -> bool {
    path.strip_prefix(programs_root().join("build/adaptive_refs")).is_ok()
}

/// The legacy build corpus paths recorded at #450 activation (`tests/legacy_build_corpus.txt`). Update the snapshot
/// deliberately, with recorded evidence, when a legacy fixture is added or removed; the adaptive fixtures are excluded
/// here and validated by `tests/adaptive_refs.rs`.
fn recorded_legacy_paths() -> Vec<String> {
    include_str!("legacy_build_corpus.txt").lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// #450 corpus partition: legacy and adaptive sets are disjoint, their union is the complete public build corpus, and
/// the legacy set equals the recorded snapshot (the adaptive set has 47 fixtures, one row each in tests/adaptive_refs.rs).
#[test]
fn adaptive_fixtures_partition_the_build_corpus() {
    let mut files = Vec::new();
    collect_bork_files(&programs_root(), &mut files);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let rel = |path: &Path| path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
    let mut all: Vec<String> = files.iter().filter(|(suite, _)| *suite == Suite::Build).map(|(_, p)| rel(p)).collect();
    let mut legacy: Vec<String> = files.iter().filter(|(suite, p)| *suite == Suite::Build && !in_adaptive_dir(p)).map(|(_, p)| rel(p)).collect();
    let mut adaptive: Vec<String> = files.iter().filter(|(suite, p)| *suite == Suite::Build && in_adaptive_dir(p)).map(|(_, p)| rel(p)).collect();
    all.sort();
    legacy.sort();
    adaptive.sort();
    assert_eq!(adaptive.len(), 47, "programs/build/adaptive_refs must hold the 47 adaptive fixtures: {adaptive:?}");
    let overlap: Vec<&String> = legacy.iter().filter(|p| adaptive.contains(p)).collect();
    assert!(overlap.is_empty(), "legacy and adaptive fixture sets overlap: {overlap:?}");
    let mut union: Vec<String> = legacy.iter().chain(adaptive.iter()).cloned().collect();
    union.sort();
    assert_eq!(union, all, "legacy ∪ adaptive must cover the complete public build corpus");
    assert_eq!(legacy, recorded_legacy_paths(), "legacy build fixture set drifted; update tests/legacy_build_corpus.txt with recorded evidence");
    println!("build corpus partition: {} legacy + {} adaptive = {}", legacy.len(), adaptive.len(), all.len());
}

fn run_check(path: &Path) -> (i32, String) {
    let out = Command::new(bork_exe())
        .arg(path)
        .output()
        .expect("spawn bork");
    let code = out.status.code().unwrap_or(1);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (code, stderr)
}

#[test]
fn programs_corpus_check_and_check_fail() {
    let mut files = Vec::new();
    collect_bork_files(&programs_root(), &mut files);
    files.sort_by(|a, b| a.1.cmp(&b.1));

    common::parallel_map_sorted(&files, 4, |(suite, path)| match suite {
        Suite::Check => {
            let (code, stderr) = run_check(path);
            assert_eq!(code, 0, "{}: expected check success, stderr:\n{stderr}", path.display());
        }
        Suite::CheckFail => {
            let source = fs::read_to_string(path).unwrap();
            let expect = parse_directives(&source);
            let (code, stderr) = run_check(path);
            assert_ne!(code, 0, "{}: expected check failure", path.display());
            for needle in &expect.diag {
                assert!(stderr.contains(needle), "{}: stderr missing `{needle}`:\n{stderr}", path.display());
            }
            for (position, kind, wanted) in expect
                .at
                .iter()
                .map(|p| (p, "error", ":{}: error"))
                .chain(expect.note_at.iter().map(|p| (p, "note", ":{}: note")))
            {
                let needle = wanted.replace("{}", position);
                assert!(stderr.contains(&needle), "{}: no {kind} at {position} (looked for `{needle}`):\n{stderr}", path.display());
            }
        }
        Suite::Build | Suite::BuildFail => {}
    });
}

#[cfg(feature = "codegen")]
mod codegen {
    use super::*;
    use crate::common::{gc_stats, parse_audit_report, run_with_timeout, unique_scratch_dir, verify_exact_set};
    use std::collections::HashMap;
    use std::os::unix::process::ExitStatusExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    const BUILD_TIMEOUT: Duration = Duration::from_secs(120);
    const RUN_TIMEOUT: Duration = Duration::from_secs(60);

    static BUILD_VALID_COUNT: AtomicUsize = AtomicUsize::new(0);
    static BUILD_FAIL_COUNT: AtomicUsize = AtomicUsize::new(0);

    struct CachedBuild {
        bin: PathBuf,
        code: Option<i32>,
        signal: Option<i32>,
        stderr: String,
        timed_out: bool,
        exists: bool,
    }

    fn run_root() -> &'static Path {
        static ROOT: OnceLock<PathBuf> = OnceLock::new();
        ROOT.get_or_init(|| unique_scratch_dir("bork-programs")).as_path()
    }

    fn rel_from_programs(path: &Path) -> PathBuf {
        path.strip_prefix(programs_root()).expect("program path must lie under programs/").to_path_buf()
    }

    /// Unique per-`(debug, relative path)` directory so colliding `file_stem()`s (e.g. `vec/*` vs `segvec/*`) never overwrite each other.
    fn program_dir(root: &Path, debug: bool, rel: &Path) -> PathBuf {
        root.join(if debug { "debug" } else { "release" }).join(rel.with_extension(""))
    }

    fn run_cwd(root: &Path, debug: bool, rel: &Path, check: &str, mode: &str) -> PathBuf {
        program_dir(root, debug, rel).join(format!("cwd_{check}_{mode}"))
    }

    fn build_command(debug: bool) -> Command {
        let mut command = Command::new(bork_exe());
        command
            .env_remove("BORK_ADAPTIVE_GC")
            .env_remove("BORK_ADAPTIVE_GC_EAGER")
            .env_remove("BORK_ARENA_STATS")
            .env_remove("BORK_LEASE_AUDIT")
            .arg("build");
        if debug {
            command.arg("-g");
        }
        command.arg("-o");
        command
    }

    /// Compiles each `(debug, rel_path)` at most once inside this test binary process; never shared across commits or compiler configs.
    fn build_cached(debug: bool, suite: Suite, path: &Path) -> Arc<OnceLock<CachedBuild>> {
        static CACHE: OnceLock<Mutex<HashMap<(bool, PathBuf), Arc<OnceLock<CachedBuild>>>>> = OnceLock::new();
        let rel = rel_from_programs(path);
        let slot = {
            let mut map = CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
            map.entry((debug, rel.clone())).or_insert_with(|| Arc::new(OnceLock::new())).clone()
        };
        slot.get_or_init(|| {
            match suite {
                Suite::Build => {
                    BUILD_VALID_COUNT.fetch_add(1, Ordering::Relaxed);
                }
                Suite::BuildFail => {
                    BUILD_FAIL_COUNT.fetch_add(1, Ordering::Relaxed);
                }
                Suite::Check | Suite::CheckFail => unreachable!("only build suites compile"),
            }
            let dir = program_dir(run_root(), debug, &rel);
            fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("program");
            let _ = fs::remove_file(&bin);
            let mut cmd = build_command(debug);
            cmd.current_dir(&dir).arg(&bin).arg(path);
            match run_with_timeout(&mut cmd, BUILD_TIMEOUT) {
                Ok(out) => CachedBuild {
                    exists: bin.exists(),
                    bin,
                    code: out.status.code(),
                    signal: out.status.signal(),
                    stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
                    timed_out: false,
                },
                Err(err) => CachedBuild { bin, code: None, signal: None, stderr: err, timed_out: true, exists: false },
            }
        });
        slot
    }

    fn verify_build_ok(b: &CachedBuild, path: &Path) -> Result<(), String> {
        if b.timed_out {
            return Err(format!("{}: build timed out: {}", path.display(), b.stderr));
        }
        if b.code != Some(0) || b.signal.is_some() {
            return Err(format!("{}: build failed (code={:?}, signal={:?}):\n{}", path.display(), b.code, b.signal, b.stderr));
        }
        if !b.exists {
            return Err(format!("{}: build exited 0 but binary {} is missing:\n{}", path.display(), b.bin.display(), b.stderr));
        }
        Ok(())
    }

    fn verify_build_failed(b: &CachedBuild, path: &Path, diags: &[String]) -> Result<(), String> {
        if b.timed_out {
            return Err(format!("{}: expected build failure, got timeout: {}", path.display(), b.stderr));
        }
        if b.signal.is_some() {
            return Err(format!("{}: expected clean build failure, got signal {:?}:\n{}", path.display(), b.signal, b.stderr));
        }
        if b.code == Some(0) || b.code.is_none() {
            return Err(format!("{}: expected build failure (got code={:?})", path.display(), b.code));
        }
        if b.exists {
            return Err(format!("{}: binary should not exist", path.display()));
        }
        for needle in diags {
            if !b.stderr.contains(needle) {
                return Err(format!("{}: build stderr missing `{needle}`:\n{}", path.display(), b.stderr));
            }
        }
        Ok(())
    }

    fn assert_build_budget() {
        let legacy_limit = recorded_legacy_paths().len() * 2;
        let valid = BUILD_VALID_COUNT.load(Ordering::Relaxed);
        assert!(valid <= legacy_limit, "valid build count {valid} exceeded budget {legacy_limit}");
        let mut files = Vec::new();
        collect_bork_files(&programs_root(), &mut files);
        let build_fail_limit = files.iter().filter(|(s, _)| matches!(s, Suite::BuildFail)).count() * 2;
        let failed = BUILD_FAIL_COUNT.load(Ordering::Relaxed);
        assert!(failed <= build_fail_limit, "build_fail build count {failed} exceeded budget {build_fail_limit}");
    }

    /// Sets or removes BOTH collector variables, never inheriting them from the environment of the test run (#438):
    /// `collect` runs the program with `BORK_ADAPTIVE_GC=tracing` and `BORK_ADAPTIVE_GC_EAGER=1`.
    fn collector_env(command: &mut Command, collect: bool) -> &mut Command {
        if collect {
            command.env("BORK_ADAPTIVE_GC", "tracing").env("BORK_ADAPTIVE_GC_EAGER", "1")
        } else {
            command.env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_ADAPTIVE_GC_EAGER")
        }
    }

    fn run_program(bin: &Path, cwd: &Path, debug_audit: bool, mode: &str, arena_stats: bool) -> (Outcome, String) {
        fs::create_dir_all(cwd).unwrap();
        let mut command = Command::new(bin);
        command.current_dir(cwd);
        match mode {
            "off" => collector_env(&mut command, false),
            "eager" => collector_env(&mut command, true),
            "pending" => command.env("BORK_ADAPTIVE_GC", "tracing").env_remove("BORK_ADAPTIVE_GC_EAGER"),
            other => panic!("unknown collector mode {other}"),
        };
        if arena_stats {
            command.env("BORK_ARENA_STATS", "1");
        } else {
            command.env_remove("BORK_ARENA_STATS");
        }
        if debug_audit {
            command.env("BORK_LEASE_AUDIT", "1");
        } else {
            command.env_remove("BORK_LEASE_AUDIT");
        }
        let run = run_with_timeout(&mut command, RUN_TIMEOUT)
            .unwrap_or_else(|e| panic!("run {} ({mode}, audit={debug_audit}, stats={arena_stats}) failed: {e}", bin.display()));
        let outcome = Outcome {
            code: run.status.code(),
            signal: run.status.signal(),
            stdout: String::from_utf8_lossy(&run.stdout).into_owned(),
        };
        (outcome, String::from_utf8_lossy(&run.stderr).into_owned())
    }

    fn corpus_files() -> (Vec<(Suite, PathBuf)>, usize) {
        let mut files = Vec::new();
        collect_bork_files(&programs_root(), &mut files);
        let adaptive = files.iter().filter(|(_, p)| in_adaptive_dir(p)).count();
        assert!(adaptive > 0, "programs/build/adaptive_refs must exist and be non-empty");
        files.retain(|(_, p)| !in_adaptive_dir(p));
        files.sort_by(|a, b| a.1.cmp(&b.1));
        (files, adaptive)
    }

    fn rel_repo_path(path: &Path) -> String {
        path.strip_prefix(env!("CARGO_MANIFEST_DIR")).unwrap().to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn programs_corpus_build_and_build_fail() {
        run_build_corpus(false, false);
    }

    #[test]
    fn generic_vec_closure_check_fail_also_fails_build() {
        let scratch = tempfile::tempdir().expect("tempdir");
        for rel in [
            "programs/check_fail/vec/generic_push_closure.bork",
            "programs/check_fail/vec/generic_set_closure.bork",
            "programs/check_fail/vec/generic_index_assign_closure.bork",
            "programs/check_fail/vec/generic_segvec_push_closure.bork",
            "programs/check_fail/vec/generic_segvec_set_closure.bork",
        ] {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
            let source = fs::read_to_string(&path).unwrap();
            let expect = parse_directives(&source);
            let dir = scratch.path().join(rel.trim_end_matches(".bork"));
            fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("program");
            let check = run_with_timeout(Command::new(env!("CARGO_BIN_EXE_bork")).current_dir(&dir).arg(&path), BUILD_TIMEOUT)
                .expect("spawn bork check");
            let build = run_with_timeout(build_command(false).current_dir(&dir).arg(&bin).arg(&path), BUILD_TIMEOUT)
                .expect("spawn bork build");
            assert_eq!(check.status.code(), Some(1), "{rel}: expected check exit code 1, got {:?}", check.status);
            assert_eq!(build.status.code(), Some(1), "{rel}: expected build exit code 1, got {:?}", build.status);
            assert!(!bin.exists(), "{rel}: binary should not exist");
            assert_eq!(build.stderr, check.stderr, "{rel}: check and build diagnostics differ");
            let stderr = String::from_utf8_lossy(&build.stderr);
            for needle in &expect.diag {
                assert!(stderr.contains(needle), "{rel}: build stderr missing `{needle}`:\n{stderr}");
            }
        }
    }

    #[test]
    fn programs_corpus_debug_build_and_build_fail() {
        run_build_corpus(true, false);
    }

    /// #438: the same corpus, same exit codes and stdout, with collection configured (`tracing` + EAGER) on the release
    /// runtime. Honest scope: no corpus program creates a backward (adaptive) lease, so the gate never opens and no
    /// collection runs. This proves "configuring the collector changes nothing and aborts nothing", not collection and
    /// not language-level A5 validation; that waits for executable adaptive `Ref` (see the enabling issue).
    #[test]
    fn programs_corpus_build_tracing_eager() {
        run_build_corpus(false, true);
    }

    #[test]
    fn programs_corpus_debug_build_tracing_eager() {
        run_build_corpus(true, true);
    }

    /// `(program, counter, minimum)`: programs whose planner decisions (#387/#418: result-sink and parameter lease owners,
    /// call-site instances, hidden roots) are load-bearing for a counted lease. Minimums are far below what they do today.
    const LEASE_BEARING: &[(&str, &str, u64)] = &[
        ("call_lease_on_argument", "external_leases", 1),
        ("call_lease_on_argument", "observation_pins", 1),
        ("call_lease_on_fresh_result", "external_leases", 100),
        ("call_lease_on_fresh_result", "observation_pins", 1),
        ("call_lease_owned_by_other_arg", "external_leases", 1),
        ("call_lease_owned_by_other_arg", "observation_pins", 1),
        ("closure_field_ref_outer_block", "ordered_leases", 1),
        ("cache_manager_graph", "ordered_leases", 1),
        ("cache_manager_graph", "observation_pins", 1),
        ("return_method_result_ref", "external_leases", 100),
        ("return_method_result_ref", "observation_pins", 1),
        ("call_in_loop_returns_nested_and_object_enums", "external_leases", 1),
        ("option_conversions", "external_leases", 1),
    ];

    #[test]
    fn audit_report_cannot_be_skipped_by_aborting() {
        let full = "BORK_LEASE_AUDIT ordered_leases=1 adaptive_backward_leases=0 hidden_backward_leases=0 external_leases=0 observation_pins=0 self_lease_attempts=0 scoped_escape_attempts=0 ledger_mismatch=0 unmatched_release=0 live_mismatch=0 invariant_aborts=0 outstanding=0 unowned_handles=0\n";
        assert!(parse_audit_report(full).is_ok());
        assert!(parse_audit_report("").is_err(), "an aborted run with no report must fail");
        assert!(parse_audit_report("thread panicked at I1\n").is_err());
        assert!(parse_audit_report("BORK_LEASE_AUDIT violation I1\n").is_err());
        assert!(parse_audit_report("BORK_LEASE_AUDIT ordered_leases=1\n").is_err(), "partial report");
        assert!(parse_audit_report(&full.replace("ledger_mismatch=0", "ledger_mismatch=2")).is_err());
        assert!(parse_audit_report(&format!("{full}{full}")).is_err());
        // A nonzero counter must not be hidden by a later duplicate zero.
        let dup = full.replace("ledger_mismatch=0", "ledger_mismatch=2 ledger_mismatch=0");
        assert!(parse_audit_report(&dup).unwrap_err().contains("duplicate"), "{dup}");
    }

    /// RFC 0008 audit A8 / D3: runs the build corpus on the debug runtime with `BORK_LEASE_AUDIT=1`, with the same
    /// exit and stdout expectations as `programs_corpus_debug_build_and_build_fail`, and requires every run's report.
    /// Hidden backward leases are printed as input for decision D3, they do not fail the test.
    #[test]
    fn programs_corpus_lease_audit() {
        lease_audit_corpus(false);
    }

    /// #438: the audit with collection configured; every run must still print a complete report with the same rules.
    /// Same honest scope as `programs_corpus_build_tracing_eager`: the gate never opens on this corpus.
    #[test]
    fn programs_corpus_lease_audit_tracing_eager() {
        lease_audit_corpus(true);
    }

    fn lease_audit_corpus(collect: bool) {
        let (files, _adaptive) = corpus_files();
        let mode = if collect { "eager" } else { "off" };
        let build_files: Vec<&PathBuf> = files.iter().filter(|(suite, _)| matches!(suite, Suite::Build)).map(|(_, p)| p).collect();
        // Capped at 2 workers so parallel corpus tests inside this binary stay within ~4 vCPUs / GUARD_MEM.
        let results = crate::common::parallel_map_sorted(&build_files, 2, |path| {
            let source = fs::read_to_string(path).unwrap();
            let expect = parse_directives(&source);
            let slot = build_cached(true, Suite::Build, path);
            let built = slot.get().unwrap();
            verify_build_ok(built, path).unwrap_or_else(|e| panic!("{e}"));
            let cwd = run_cwd(run_root(), true, &rel_from_programs(path), "audit", mode);
            let (run, stderr) = run_program(&built.bin, &cwd, true, mode, false);
            let rel = rel_repo_path(path);
            let display = path.display().to_string();
            let want_exit = expect.exit.unwrap_or(0);
            // Same mapping as `run_build_corpus` for the expectation (a signal counts as exit 1), but the way the
            // run really ended is kept apart: a clean `exit(n)` and a signal are different outcomes.
            let ended = match (run.code, run.signal) {
                (Some(c), _) => format!("exit {c}"),
                (None, Some(sig)) => format!("signal {sig}"),
                (None, None) => "unknown".to_string(),
            };
            let code = run.code.unwrap_or(1);
            assert_eq!(code, want_exit, "{display}: exit {code}, want {want_exit}, stderr:\n{stderr}");
            if let Some(want_out) = &expect.stdout {
                assert_eq!(run.stdout, *want_out, "{display}: stdout mismatch");
            }
            // A program that is expected to abort never reaches teardown, so its report may be absent; every other
            // program must print a complete one. Violation and mismatch lines fail in both cases.
            let report = match parse_audit_report(&stderr) {
                Ok(report) => report,
                Err(e) if want_exit != 0 && e.starts_with("no audit report") => {
                    // The corpus aborts with `abort()`; any other signal (SIGSEGV, ...) is a crash, not an expected abort.
                    assert_eq!(
                        run.signal,
                        Some(6),
                        "{display}: expected-failure program must end with SIGABRT, ended with {ended}\nstderr:\n{stderr}",
                    );
                    return (rel, display.clone(), None, Some(format!("{display} (expected exit {want_exit}, ended with {ended})")), Vec::new());
                }
                Err(e) => panic!("{display}: {e}\nstderr:\n{stderr}"),
            };
            // The programs this planner work depends on must really acquire leases: a report of zero violations over
            // zero acquisitions proves nothing.
            let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
            let mut checked = Vec::new();
            for (_, key, min) in LEASE_BEARING.iter().filter(|(s, ..)| *s == stem) {
                assert!(report[*key] >= *min, "{display}: {key}={} < {min}: the audit no longer sees this program's leases ({report:?})", report[*key]);
                checked.push(stem.clone());
            }
            (rel, display, Some(report), None, checked)
        });
        let mut totals = std::collections::BTreeMap::<String, u64>::new();
        let mut audited = 0usize;
        let mut seen = Vec::new();
        let mut lease_checked = std::collections::BTreeSet::<String>::new();
        // Expected-failure programs that could not be audited, with how they ended.
        let mut unaudited = Vec::<String>::new();
        for (rel, display, report, un, checked) in results {
            seen.push(rel);
            if let Some(u) = un {
                unaudited.push(u);
                continue;
            }
            audited += 1;
            lease_checked.extend(checked);
            for (k, v) in report.unwrap() {
                if k == "hidden_backward_leases" && v > 0 {
                    println!("hidden backward: {display} = {v}");
                }
                *totals.entry(k).or_default() += v;
            }
        }
        verify_exact_set("lease audit corpus", &recorded_legacy_paths(), &seen).unwrap();
        assert_eq!(audited + unaudited.len(), recorded_legacy_paths().len(), "every legacy build program must be audited or explicitly expected-abort");
        println!("BORK_LEASE_AUDIT corpus totals: {totals:?}");
        println!("BORK_LEASE_AUDIT audited {audited} programs with a complete report; {} expected-failure programs could not be audited:", unaudited.len());
        println!("BORK_LEASE_AUDIT builds so far: valid={}, build_fail={}", BUILD_VALID_COUNT.load(Ordering::Relaxed), BUILD_FAIL_COUNT.load(Ordering::Relaxed));
        for program in &unaudited {
            println!("  unaudited: {program}");
        }
        assert!(audited > 0, "no program produced an audit report");
        let wanted: std::collections::BTreeSet<_> = LEASE_BEARING.iter().map(|(s, ..)| s.to_string()).collect();
        assert_eq!(lease_checked, wanted, "a lease-bearing program was renamed, removed or not audited");
        // Guards against a silently dead audit: the corpus does create leases and observation pins.
        for key in ["ordered_leases", "external_leases", "observation_pins"] {
            assert!(totals[key] > 0, "{key} is 0 on the corpus, the audit saw nothing: {totals:?}");
        }
        assert_build_budget();
    }

    /// How one run of a compiled program ended: everything the equivalence check compares.
    #[derive(Debug, PartialEq, Eq)]
    struct Outcome {
        code: Option<i32>,
        signal: Option<i32>,
        stdout: String,
    }

    /// `mode`: "off", "pending" (`tracing`, polls collect only once work is pending) or "eager" (`tracing` + EAGER). Both variables are
    /// always set or removed explicitly.
    fn run_outcome(bin: &Path, cwd: &Path, debug: bool, mode: &str) -> (Outcome, String) {
        run_program(bin, cwd, debug, mode, true)
    }

    #[test]
    fn gc_stats_distinguishes_missing_from_malformed() {
        let good = "bork gc stats: polls=3 blocked=1 collections=2 arenas_destroyed=5 backward_seen=1\n";
        let s = gc_stats(good).unwrap().unwrap();
        assert_eq!((s.polls, s.collections, s.backward_seen), (3, 2, 1));
        assert!(gc_stats("").unwrap().is_none(), "absent, not malformed");
        assert!(gc_stats("bork gc stats: polls=1 blocked=0 collections=0 arenas_destroyed=0\n").is_err(), "truncated line is malformed");
        assert!(gc_stats("bork gc stats: polls=x blocked=0 collections=0 arenas_destroyed=0 backward_seen=0\n").is_err());
        assert!(gc_stats(&format!("{good}{good}")).is_err(), "repeated line");
    }

    /// #438/#448: runs every Build program with collection off, pending-driven `tracing` and `tracing` + EAGER and compares the COMPLETE outcome:
    /// termination (exit code or signal), stdout and, on the debug runtime, the whole audit report. It also verifies the
    /// claim the matrix rests on: the backward gate never opens on this corpus. Evidence, per program:
    /// - debug: the audit report has `adaptive_backward_leases = 0` and `hidden_backward_leases = 0` (the only way to
    ///   open the gate is a counted lease from a newer owner to an older target);
    /// - both runtimes: the runtime's own `bork gc stats` line in the collecting run IS REQUIRED for every run that
    ///   reaches teardown, reports `backward_seen=0`, and shows zero collector activity. Missing stats are legitimate
    ///   ONLY when the run never reaches teardown (an expected SIGABRT, on which `report_stats` never runs, or the
    ///   debug corpus's own "no audit report" case); a present but malformed line always fails. A disabled collector
    ///   must print no gc stats line at all.
    /// A program that is expected to abort never reaches teardown: it must end with SIGABRT in BOTH configurations
    /// and is listed, not audited. If a corpus program ever does open the gate, this test fails and must be rewritten to
    /// say what is then exercised; it never accepts it silently.
    fn corpus_equivalence(debug: bool) {
        let (files, adaptive) = corpus_files();
        let build_files: Vec<&PathBuf> = files.iter().filter(|(suite, _)| matches!(suite, Suite::Build)).map(|(_, p)| p).collect();
        let results = crate::common::parallel_map_sorted(&build_files, 2, |path| {
            let rel = rel_from_programs(path);
            let slot = build_cached(debug, Suite::Build, path);
            let built = slot.get().unwrap();
            verify_build_ok(built, path).unwrap_or_else(|e| panic!("{e}"));
            let (off, off_err) = run_outcome(&built.bin, &run_cwd(run_root(), debug, &rel, "equiv", "off"), debug, "off");
            let off_stats = gc_stats(&off_err).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(off_stats.is_none(), "{}: a disabled collector printed gc stats", path.display());
            let stats_required = off.signal.is_none(); // SIGABRT runs never reach `report_stats`
            let mut audits = Vec::new();
            let mut stats_count = 0usize;
            for mode in ["pending", "eager"] {
                let (on, on_err) = run_outcome(&built.bin, &run_cwd(run_root(), debug, &rel, "equiv", mode), debug, mode);
                assert_eq!(off, on, "{}: termination or stdout differ between collection off and tracing ({mode})\noff stderr:\n{off_err}\non stderr:\n{on_err}", path.display());
                let on_stats = gc_stats(&on_err).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                match on_stats {
                    Some(stats) => {
                        assert!(
                            stats.is_zero_collector(),
                            "{}: the collector ran on a corpus program ({mode}): backward_seen={}, polls={}, collections={}, arenas_destroyed={}\n{on_err}",
                            path.display(), stats.backward_seen, stats.polls, stats.collections, stats.arenas_destroyed
                        );
                        stats_count += 1;
                    }
                    None => assert!(
                        !stats_required,
                        "{}: collecting run ({mode}) reached teardown without a gc stats line (expected-SIGABRT programs are the only exception)\n{on_err}",
                        path.display()
                    ),
                }
                audits.push((mode, on_err));
            }
            let mut aborted_here = None;
            if !debug {
                // Release runtime: no ledger, so no audit report. Expected aborts are still counted by signal.
                if off.signal.is_some() {
                    assert_eq!(off.signal, Some(6), "{}: a crash that is not SIGABRT: {off:?}", path.display());
                    aborted_here = Some(path.display().to_string());
                }
                return (rel_repo_path(path), stats_count, aborted_here);
            }
            for (mode, on_err) in &audits {
                match (parse_audit_report(&off_err), parse_audit_report(on_err)) {
                    (Ok(a), Ok(b)) => {
                        assert_eq!(a, b, "{}: audit reports differ (off vs {mode})", path.display());
                        for key in ["adaptive_backward_leases", "hidden_backward_leases"] {
                            assert_eq!(a[key], 0, "{}: {key} > 0: this program opens the backward gate, so the corpus no longer proves 'collection is never exercised'", path.display());
                        }
                    }
                    (Err(a), Err(b)) if a.starts_with("no audit report") && b.starts_with("no audit report") => {
                        assert_eq!(off.signal, Some(6), "{}: a program without a report must have aborted (SIGABRT), ended {off:?}", path.display());
                        aborted_here = Some(path.display().to_string());
                    }
                    (a, b) => panic!("{}: audit outcome differs between configurations: off {a:?} / {mode} {b:?}", path.display()),
                }
            }
            (rel_repo_path(path), stats_count, aborted_here)
        });
        let (mut compared, mut aborted, mut with_stats) = (0usize, Vec::<String>::new(), 0usize);
        let mut seen = Vec::new();
        for (repo_rel, stats_count, aborted_here) in results {
            seen.push(repo_rel);
            with_stats += stats_count;
            compared += 1;
            if let Some(a) = aborted_here {
                aborted.push(a);
            }
        }
        verify_exact_set("equivalence corpus", &recorded_legacy_paths(), &seen).unwrap();
        println!("corpus equivalence (debug={debug}): {compared} programs compared, {with_stats} printed collector stats, {} expected aborts ({adaptive} adaptive fixtures skipped: see tests/adaptive_refs.rs); builds valid={}, build_fail={}", aborted.len(), BUILD_VALID_COUNT.load(Ordering::Relaxed), BUILD_FAIL_COUNT.load(Ordering::Relaxed));
        assert!(compared > 0 && with_stats > 0, "nothing was compared or the collector never reported: the check is dead");
        assert_eq!(compared, recorded_legacy_paths().len(), "every recorded legacy build fixture must be compared");
        assert_build_budget();
    }

    #[test]
    fn programs_corpus_equivalence_between_off_pending_and_eager() {
        corpus_equivalence(false);
    }

    #[test]
    fn programs_corpus_debug_equivalence_between_off_pending_and_eager() {
        corpus_equivalence(true);
    }

    fn run_build_corpus(debug: bool, collect: bool) {
        let (files, _adaptive) = corpus_files();
        let mode = if collect { "eager" } else { "off" };
        let expected_fail = files.iter().filter(|(s, _)| matches!(s, Suite::BuildFail)).count();

        let results = crate::common::parallel_map_sorted(&files, 2, |(suite, path)| match suite {
            Suite::Build => {
                let source = fs::read_to_string(path).unwrap();
                let expect = parse_directives(&source);
                let slot = build_cached(debug, Suite::Build, path);
                let built = slot.get().unwrap();
                verify_build_ok(built, path).unwrap_or_else(|e| panic!("{e}"));
                let cwd = run_cwd(run_root(), debug, &rel_from_programs(path), "build", mode);
                let (run, run_stderr) = run_program(&built.bin, &cwd, false, mode, false);
                if run.signal.is_some() {
                    assert_eq!(run.signal, Some(6), "{}: unexpected crash signal {:?}, stderr:\n{run_stderr}", path.display(), run.signal);
                }
                let run_code = run.code.unwrap_or(1);
                let want_exit = expect.exit.unwrap_or(0);
                assert_eq!(
                    run_code,
                    want_exit,
                    "{}: exit {run_code} (signal={:?}), want {want_exit}, build stderr:\n{}\nrun stderr:\n{run_stderr}",
                    path.display(),
                    run.signal,
                    built.stderr
                );
                if let Some(want_out) = &expect.stdout {
                    assert_eq!(run.stdout, *want_out, "{}: stdout mismatch", path.display());
                }
                (Some(rel_repo_path(path)), 0usize)
            }
            Suite::BuildFail => {
                let source = fs::read_to_string(path).unwrap();
                let expect = parse_directives(&source);
                let slot = build_cached(debug, Suite::BuildFail, path);
                let built = slot.get().unwrap();
                verify_build_failed(built, path, &expect.diag).unwrap_or_else(|e| panic!("{e}"));
                (None, 1usize)
            }
            Suite::Check | Suite::CheckFail => (None, 0usize),
        });
        let mut seen_build = Vec::new();
        let mut seen_fail = 0usize;
        for (built_rel, fail_count) in results {
            if let Some(rel) = built_rel {
                seen_build.push(rel);
            }
            seen_fail += fail_count;
        }
        verify_exact_set("build corpus", &recorded_legacy_paths(), &seen_build).unwrap();
        assert!(expected_fail > 0 && seen_fail == expected_fail, "expected {expected_fail} build_fail programs, checked {seen_fail}");
        println!("build corpus (debug={debug}, mode={mode}): {} build + {seen_fail} build_fail; builds valid={}, build_fail={}", seen_build.len(), BUILD_VALID_COUNT.load(Ordering::Relaxed), BUILD_FAIL_COUNT.load(Ordering::Relaxed));
        assert_build_budget();
    }

    #[test]
    fn build_paths_do_not_collide_for_same_stem() {
        let root = Path::new("/tmp/fake-root");
        for (a, b) in [
            ("build/vec/methods.bork", "build/segvec/methods.bork"),
            ("build/arena_refs/return_when_arms.bork", "build/enums/return_when_arms.bork"),
        ] {
            let (ra, rb) = (Path::new(a), Path::new(b));
            assert_eq!(ra.file_stem(), rb.file_stem());
            assert_ne!(program_dir(root, false, ra), program_dir(root, false, rb));
            assert_ne!(program_dir(root, false, ra), program_dir(root, true, ra));
            assert_ne!(run_cwd(root, true, ra, "audit", "off"), run_cwd(root, true, rb, "audit", "off"));
            assert_ne!(run_cwd(root, true, ra, "audit", "off"), run_cwd(root, true, ra, "audit", "eager"));
            assert_ne!(run_cwd(root, true, ra, "audit", "off"), run_cwd(root, true, ra, "equiv", "off"));
        }
    }

    #[test]
    fn harness_rejects_build_errors_timeouts_and_skipped_entries() {
        let p = Path::new("programs/build/x.bork");
        let ok = CachedBuild { bin: PathBuf::from("x"), code: Some(0), signal: None, stderr: String::new(), timed_out: false, exists: true };
        assert!(verify_build_ok(&ok, p).is_ok());
        assert!(verify_build_ok(&CachedBuild { code: Some(1), ..ok }, p).is_err());
        let missing = CachedBuild { bin: PathBuf::from("x"), code: Some(0), signal: None, stderr: String::new(), timed_out: false, exists: false };
        assert!(verify_build_ok(&missing, p).is_err());
        let signaled = CachedBuild { bin: PathBuf::from("x"), code: None, signal: Some(11), stderr: String::new(), timed_out: false, exists: true };
        assert!(verify_build_ok(&signaled, p).is_err());
        let timeout = CachedBuild { bin: PathBuf::from("x"), code: None, signal: None, stderr: "timeout".into(), timed_out: true, exists: false };
        assert!(verify_build_ok(&timeout, p).is_err());
        assert!(verify_build_failed(&timeout, p, &[]).is_err());
        let fail_ok = CachedBuild { bin: PathBuf::from("x"), code: Some(1), signal: None, stderr: "boom".into(), timed_out: false, exists: false };
        assert!(verify_build_failed(&fail_ok, p, &["boom".into()]).is_ok());
        assert!(verify_build_failed(&fail_ok, p, &["other".into()]).is_err());
        let fail_zero = CachedBuild { bin: PathBuf::from("x"), code: Some(0), signal: None, stderr: "boom".into(), timed_out: false, exists: false };
        assert!(verify_build_failed(&fail_zero, p, &["boom".into()]).is_err());
        let fail_bin = CachedBuild { bin: PathBuf::from("x"), code: Some(1), signal: None, stderr: "boom".into(), timed_out: false, exists: true };
        assert!(verify_build_failed(&fail_bin, p, &["boom".into()]).is_err());
        let fail_sig = CachedBuild { bin: PathBuf::from("x"), code: None, signal: Some(11), stderr: "boom".into(), timed_out: false, exists: false };
        assert!(verify_build_failed(&fail_sig, p, &["boom".into()]).is_err());

        let exp = vec!["a".to_string(), "b".to_string()];
        assert!(verify_exact_set("t", &exp, &["b".into(), "a".into()]).is_ok());
        assert!(verify_exact_set("t", &exp, &["a".into()]).is_err(), "missing program/mode");
        assert!(verify_exact_set("t", &exp, &["a".into(), "a".into()]).is_err(), "duplicate program/mode");
        assert!(verify_exact_set("t", &exp, &["a".into(), "b".into(), "c".into()]).is_err(), "extra entry");

        let modes: Vec<String> = crate::common::ALL_MODES.iter().map(|(t, ..)| (*t).to_string()).collect();
        assert_eq!(modes.len(), 5);
        assert!(verify_exact_set("modes", &modes, &modes[..4]).is_err(), "skipped runtime mode must fail");

        let mut hang = Command::new("sh");
        hang.args(["-c", "sleep 5"]);
        let err = run_with_timeout(&mut hang, Duration::from_millis(100)).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
    }
}
