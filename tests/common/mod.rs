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


pub mod gate_fixtures;
