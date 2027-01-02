//! Shared by the test crates that run built programs: the strict parsers of the runtime's own reports.
#![allow(dead_code)]

pub const AUDIT_KEYS: [&str; 13] = [
    "ordered_leases", "adaptive_backward_leases", "hidden_backward_leases", "external_leases", "observation_pins",
    "self_lease_attempts", "scoped_escape_attempts", "ledger_mismatch", "unmatched_release", "live_mismatch",
    "invariant_aborts", "outstanding", "unowned_handles",
];

/// The one complete `BORK_LEASE_AUDIT` report of a run. A missing, partial or repeated report, or any
/// violation/mismatch line, is an error: an aborted program must not pass by omitting its report.
pub fn parse_audit_report(stderr: &str) -> Result<std::collections::BTreeMap<String, u64>, String> {
    if let Some(line) = stderr.lines().find(|l| l.starts_with("BORK_LEASE_AUDIT violation") || l.starts_with("BORK_LEASE_AUDIT mismatch") || l.starts_with("BORK_LEASE_AUDIT unmatched")) {
        return Err(format!("audit reported: {line}"));
    }
    let mut reports = stderr.lines().filter(|l| l.starts_with("BORK_LEASE_AUDIT ordered_leases="));
    let line = reports.next().ok_or("no audit report (the program aborted or never reached teardown)")?;
    if reports.next().is_some() {
        return Err("more than one audit report".into());
    }
    let mut counters = std::collections::BTreeMap::new();
    for kv in line.split_whitespace().skip(1) {
        let (k, v) = kv.split_once('=').ok_or(format!("malformed field `{kv}`"))?;
        let v = v.parse::<u64>().map_err(|e| format!("{k}: {e}"))?;
        if counters.insert(k.to_string(), v).is_some() {
            return Err(format!("duplicate counter `{k}`"));
        }
    }
    let keys: Vec<_> = counters.keys().map(String::as_str).collect();
    let mut want = AUDIT_KEYS.to_vec();
    want.sort_unstable();
    if keys != want {
        return Err(format!("incomplete report, fields {keys:?}"));
    }
    for key in ["self_lease_attempts", "scoped_escape_attempts", "ledger_mismatch", "unmatched_release", "live_mismatch", "invariant_aborts", "unowned_handles"] {
        if counters[key] != 0 {
            return Err(format!("{key}={}", counters[key]));
        }
    }
    Ok(counters)
}

/// The `bork gc stats` line of a collecting run, distinguished from its absence: a missing line is only
/// legitimate when the run never reached teardown (see `corpus_equivalence`); a present line missing or
/// garbling a field is malformed and fails.
#[derive(Debug, PartialEq)]
pub struct GcStats {
    pub polls: u64,
    pub blocked: u64,
    pub collections: u64,
    pub arenas_destroyed: u64,
    pub backward_seen: u64,
}
impl GcStats {
    pub fn is_zero_collector(&self) -> bool {
        self.polls == 0 && self.blocked == 0 && self.collections == 0 && self.arenas_destroyed == 0 && self.backward_seen == 0
    }
}
pub fn gc_stats(stderr: &str) -> Result<Option<GcStats>, String> {
    let mut lines = stderr.lines().filter(|l| l.starts_with("bork gc stats:"));
    let Some(line) = lines.next() else { return Ok(None) };
    if lines.next().is_some() {
        return Err("more than one gc stats line".into());
    }
    let field = |name: &str| -> Result<u64, String> {
        let mut values = line.split_whitespace().filter_map(|kv| kv.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')));
        let value = values.next().ok_or_else(|| format!("gc stats line is missing `{name}`: {line}"))?;
        if values.next().is_some() {
            return Err(format!("gc stats line repeats `{name}`: {line}"));
        }
        value
            .parse::<u64>()
            .map_err(|e| format!("gc stats `{name}`: {e}: {line}"))
    };
    Ok(Some(GcStats {
        polls: field("polls")?,
        blocked: field("blocked")?,
        collections: field("collections")?,
        arenas_destroyed: field("arenas_destroyed")?,
        backward_seen: field("backward_seen")?,
    }))
}

/// Checks frontend, monomorphizes, builds executable MIR, and verifies every MIR body.
pub fn check_and_verify_mir(name: &str, src: &str) {
    use bork::mir::{build::build_function_results, safepoint::verify_executable_with, Summaries};
    let mut res = bork::frontend::check(src);
    assert!(res.is_ok(), "{name}: check failed: {:?}", res.diagnostics);
    let hir = res.hir.take().expect("hir");
    let report = res.report.take().expect("report");
    let mono = bork::mono::monomorphize(&hir, &mut res.tcx, &report)
        .unwrap_or_else(|e| panic!("{name}: mono failed: {e:?}"));
    let bodies: Vec<_> = build_function_results(&mono, &res.tcx)
        .unwrap_or_else(|e| panic!("{name}: mir build setup failed: {e:?}"))
        .into_iter()
        .map(|r| r.unwrap_or_else(|e| panic!("{name}: mir build failed: {e:?}")))
        .collect();
    let sums = Summaries::of(bodies.iter(), &res.tcx);
    for b in &bodies {
        let errs = verify_executable_with(b, &res.tcx, &sums);
        assert!(errs.is_empty(), "{name}: MIR verify failed for `{}`: {errs:?}", b.name);
    }
}

/// Spawns `cmd` with piped stdout/stderr and kills it if it exceeds `timeout`.
pub fn run_with_timeout(cmd: &mut std::process::Command, timeout: std::time::Duration) -> Result<std::process::Output, String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("spawn failed: {e}"))?;
    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                return Err(format!("process timed out after {}s", timeout.as_secs_f32()));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                return Err(format!("wait failed: {e}"));
            }
        }
    };
    let stdout = out_reader.join().map_err(|_| "stdout reader panicked".to_string())?;
    let stderr = err_reader.join().map_err(|_| "stderr reader panicked".to_string())?;
    Ok(std::process::Output { status, stdout, stderr })
}

/// Checks that `actual` covers exactly `expected` with no duplicates or missing items.
pub fn verify_exact_set(label: &str, expected: &[String], actual: &[String]) -> Result<(), String> {
    let mut exp = expected.to_vec();
    let mut act = actual.to_vec();
    exp.sort();
    act.sort();
    let mut act_dedup = act.clone();
    act_dedup.dedup();
    if act_dedup.len() != act.len() {
        return Err(format!("{label}: duplicate entries detected"));
    }
    if exp != act {
        let missing: Vec<&String> = exp.iter().filter(|e| !act.contains(*e)).collect();
        let extra: Vec<&String> = act.iter().filter(|a| !exp.contains(*a)).collect();
        return Err(format!("{label}: mismatch (missing={missing:?}, extra={extra:?})"));
    }
    Ok(())
}

/// Unique scratch directory under `CARGO_TARGET_TMPDIR` across threads and processes.
pub fn unique_scratch_dir(prefix: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{prefix}_{}_{}_{}", std::process::id(), id, nanos));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The five runtime modes verified by [`run_all_modes`]: `(tag, debug, audit, gc_policy)`.
pub const ALL_MODES: [(&str, bool, bool, Option<&str>); 5] = [
    ("release", false, false, None),
    ("debug_audit_off", true, true, Some("off")),
    ("debug_audit_tracing", true, true, Some("tracing")),
    ("debug_audit_rc", true, true, Some("rc")),
    ("debug_audit_rc_hybrid", true, true, Some("rc-hybrid")),
];

/// Builds `src` twice (release and `-g` debug) and runs the 5 configurations of [`ALL_MODES`] in separate processes and working directories.
#[cfg(feature = "codegen")]
pub fn run_all_modes(name: &str, src: &str, want_exit: i32) {
    run_all_modes_printing(name, src, want_exit, None);
}

/// [`run_all_modes`] that also compares the standard output of every configuration, where `want_stdout` is given. Returns
/// the audit report of every audited mode.
#[cfg(feature = "codegen")]
pub fn run_all_modes_printing(name: &str, src: &str, want_exit: i32, want_stdout: Option<&str>) -> Vec<(&'static str, std::collections::BTreeMap<String, u64>)> {
    use std::os::unix::process::ExitStatusExt;
    use std::{fs, process::Command, time::Duration};

    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let dir = Cleanup(unique_scratch_dir(&format!("qual_{safe}")));
    let input = dir.0.join("main.bork");
    fs::write(&input, src).unwrap();

    let build_one = |debug: bool| {
        let label = if debug { "debug" } else { "release" };
        let bin = dir.0.join(format!("bin_{label}"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bork"));
        cmd.current_dir(&dir.0)
            .env_remove("BORK_LEASE_AUDIT")
            .env_remove("BORK_ADAPTIVE_GC")
            .env_remove("BORK_ADAPTIVE_GC_EAGER")
            .env_remove("BORK_ARENA_STATS")
            .arg("build")
            .arg("-o")
            .arg(&bin);
        if debug {
            cmd.arg("-g");
        }
        let out = run_with_timeout(cmd.arg(&input), Duration::from_secs(120))
            .unwrap_or_else(|e| panic!("{name} ({label}) build failed: {e}"));
        assert_eq!(
            out.status.code(),
            Some(0),
            "{name} ({label}) build failed (status={:?}, signal={:?}):\n{}",
            out.status.code(),
            out.status.signal(),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(bin.exists(), "{name} ({label}) build succeeded without producing {}", bin.display());
        bin
    };

    let release_bin = build_one(false);
    let debug_bin = build_one(true);
    run_built_modes(name, &dir.0, &release_bin, &debug_bin, want_exit, want_stdout)
}

/// The run half of [`run_all_modes_printing`], for binaries already built. Returns the audit report of every audited mode.
#[cfg(feature = "codegen")]
pub fn run_built_modes(
    name: &str,
    dir: &std::path::Path,
    release_bin: &std::path::Path,
    debug_bin: &std::path::Path,
    want_exit: i32,
    want_stdout: Option<&str>,
) -> Vec<(&'static str, std::collections::BTreeMap<String, u64>)> {
    use std::os::unix::process::ExitStatusExt;
    use std::{fs, process::Command, time::Duration};

    let mut reports = Vec::new();
    let mut ran_modes = Vec::with_capacity(ALL_MODES.len());

    for (tag, debug, audit, gc_policy) in ALL_MODES {
        let bin = if debug { debug_bin } else { release_bin };
        let cwd = dir.join(format!("cwd_{tag}"));
        fs::create_dir_all(&cwd).unwrap();
        let mut run = Command::new(bin);
        run.current_dir(&cwd)
            .env_remove("BORK_LEASE_AUDIT")
            .env_remove("BORK_ADAPTIVE_GC")
            .env_remove("BORK_ADAPTIVE_GC_EAGER")
            .env_remove("BORK_ARENA_STATS");
        if audit {
            run.env("BORK_LEASE_AUDIT", "1");
        }
        if let Some(p) = gc_policy {
            run.env("BORK_ADAPTIVE_GC", p);
        }
        let res = run_with_timeout(&mut run, Duration::from_secs(60))
            .unwrap_or_else(|e| panic!("{name} ({tag}) run failed: {e}"));
        assert_eq!(
            res.status.code(),
            Some(want_exit),
            "{name} ({tag}) exit mismatch (got={:?}, signal={:?}, want={want_exit}):\nstderr: {}",
            res.status.code(),
            res.status.signal(),
            String::from_utf8_lossy(&res.stderr)
        );
        if let Some(want) = want_stdout {
            assert_eq!(String::from_utf8_lossy(&res.stdout), want, "{name} ({tag}) output mismatch");
        }
        if audit {
            let stderr = String::from_utf8_lossy(&res.stderr);
            let report = parse_audit_report(&stderr)
                .unwrap_or_else(|e| panic!("{name} ({tag}) lease audit failed: {e}\n{stderr}"));
            assert_eq!(report["outstanding"], 0, "{name} ({tag}) leaked leases: {report:?}");
            reports.push((tag, report));
        }
        ran_modes.push(tag.to_string());
    }
    let expected: Vec<String> = ALL_MODES.iter().map(|(tag, ..)| (*tag).to_string()).collect();
    verify_exact_set(&format!("{name} modes"), &expected, &ran_modes).unwrap();
    reports
}

/// Maps `items` across up to `max_workers` threads while returning results in exact input order.
pub fn parallel_map_sorted<T: Sync, R: Send>(items: &[T], max_workers: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    if items.is_empty() {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).min(max_workers.max(1)).min(items.len());
    let next = AtomicUsize::new(0);
    let out = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(idx) else { break };
                    local.push((idx, f(item)));
                }
                out.lock().unwrap().extend(local);
            });
        }
    });
    let mut out = out.into_inner().unwrap();
    out.sort_by_key(|(idx, _)| *idx);
    out.into_iter().map(|(_, value)| value).collect()
}

pub mod gate_fixtures;
