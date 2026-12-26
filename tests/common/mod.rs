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

/// Builds and runs `src` in release and, with `-g` and `BORK_LEASE_AUDIT=1`, under every collector policy: the exit code is `want_exit` and nothing leaks.
#[cfg(feature = "codegen")]
pub fn run_all_modes(name: &str, src: &str, want_exit: i32) {
    use std::{fs, path::PathBuf, process::Command};
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("qual_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("main.bork");
    fs::write(&input, src).unwrap();

    for (tag, debug, audit, gc_policy) in [
        ("release", false, false, None),
        ("debug_audit_off", true, true, Some("off")),
        ("debug_audit_tracing", true, true, Some("tracing")),
        ("debug_audit_rc", true, true, Some("rc")),
        ("debug_audit_rc_hybrid", true, true, Some("rc-hybrid")),
    ] {
        let bin = dir.join(format!("bin_{tag}"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bork"));
        cmd.arg("build").arg("-o").arg(&bin);
        if debug {
            cmd.arg("-g");
        }
        let out = cmd.arg(&input).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{name} ({tag}) build failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let mut run = Command::new(&bin);
        run.env_remove("BORK_LEASE_AUDIT").env_remove("BORK_ADAPTIVE_GC");
        if audit {
            run.env("BORK_LEASE_AUDIT", "1");
        }
        if let Some(p) = gc_policy {
            run.env("BORK_ADAPTIVE_GC", p);
        }
        let res = run.output().unwrap();
        assert_eq!(
            res.status.code(),
            Some(want_exit),
            "{name} ({tag}) exit mismatch:\nstderr: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        if audit {
            let stderr = String::from_utf8_lossy(&res.stderr);
            let report = parse_audit_report(&stderr)
                .unwrap_or_else(|e| panic!("{name} ({tag}) lease audit failed: {e}\n{stderr}"));
            assert_eq!(report["outstanding"], 0, "{name} ({tag}) leaked leases: {report:?}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

pub mod gate_fixtures;
