//! #481: executable evidence that lease bookkeeping survives buffer growth across a call boundary, for raw `Buf` / `SegBuf`
//! storage of live adaptive `Ref`s. Fixtures (tests/fixtures/adaptive_storage_calls) use `unsafe`, so they go through
//! `check_allowing_unsafe` and the production `build_with_options` (executable MIR, verifier, LLVM, linking), never the public CLI.
#![cfg(feature = "codegen")]
mod common;
use common::{gc_stats, parse_audit_report};
use std::path::{Path, PathBuf};
use std::process::Command;

const FIXTURES: &[&str] = &[
    "relocating_buf", "relocating_segbuf", "fresh_in_buf", "fresh_in_segbuf",
    "forwarded_buf", "forwarded_segbuf", "bound_buf", "bound_segbuf",
    "fresh_in_active_buf", "fresh_in_active_segbuf",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Collector {
    Off,
    Pending,
    Eager,
}

fn source(name: &str) -> (PathBuf, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adaptive_storage_calls").join(format!("{name}.bork"));
    let text = std::fs::read_to_string(&path).unwrap();
    (path, text)
}

fn build_debug(name: &str) -> PathBuf {
    use bork::codegen::{build_with_options, BuildOptions, SourceContext};
    let (path, text) = source(name);
    let checked = bork::frontend::check_allowing_unsafe(&text);
    assert!(checked.is_ok(), "{name}: frontend rejected: {:?}", checked.diagnostics);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bork-adaptive-storage-calls").join(format!("{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("prog");
    build_with_options(&checked, &bin, BuildOptions { debug: true, ..Default::default() }, Some(SourceContext { path: &path, text: &text })).unwrap_or_else(|e| panic!("{name}: build failed: {e:?}"));
    bin
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(bin: &Path, collector: Collector) -> Run {
    let mut c = Command::new(bin);
    c.env("BORK_ARENA_STATS", "1").env("BORK_LEASE_AUDIT", "1");
    match collector {
        Collector::Off => c.env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_ADAPTIVE_GC_EAGER"),
        Collector::Pending => c.env("BORK_ADAPTIVE_GC", "tracing").env_remove("BORK_ADAPTIVE_GC_EAGER"),
        Collector::Eager => c.env("BORK_ADAPTIVE_GC", "tracing").env("BORK_ADAPTIVE_GC_EAGER", "1"),
    };
    let o = c.output().unwrap();
    Run { code: o.status.code(), stdout: String::from_utf8_lossy(&o.stdout).into_owned(), stderr: String::from_utf8_lossy(&o.stderr).into_owned() }
}

/// 10 fixtures x 3 collectors = 30 unique configurations, all on the debug runtime (the audit needs it).
#[test]
fn raw_storage_growth_keeps_leases_in_every_configuration() {
    let mut failures = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut report = Vec::new();
    for name in FIXTURES {
        let bin = build_debug(name);
        for collector in [Collector::Off, Collector::Pending, Collector::Eager] {
            assert!(seen.insert((*name, collector)), "duplicate configuration {name} {collector:?}");
            let r = run(&bin, collector);
            let off = collector == Collector::Off;
            let (exit, out) = if off { (174, "2\n2\n2\n2\n") } else { (228, "2\n0\n2\n0\n") };
            let mut bad = Vec::new();
            if r.code != Some(exit) || r.stdout != out {
                bad.push(format!("exit/stdout {:?}/{:?}, expected {exit}/{out:?}", r.code, r.stdout));
            }
            match parse_audit_report(&r.stderr) {
                Err(e) => bad.push(format!("audit: {e}")),
                Ok(a) => {
                    if a["ordered_leases"] == 0 || a["adaptive_backward_leases"] == 0 {
                        bad.push(format!("no adaptive/ordered leases: {a:?}"));
                    }
                    if a["hidden_backward_leases"] != 0 {
                        bad.push(format!("hidden backward leases: {a:?}"));
                    }
                    if (a["outstanding"] > 0) != off {
                        bad.push(format!("outstanding {} with collector {collector:?}", a["outstanding"]));
                    }
                    report.push(format!("| {name} | {collector:?} | {:?} | {:?} | {a:?} |", r.code, r.stdout));
                }
            }
            match (gc_stats(&r.stderr), off) {
                (Ok(None), true) => {}
                (Ok(Some(g)), true) if g.is_zero_collector() => {}
                (Ok(Some(g)), false) => {
                    if g.collections < 1 || g.arenas_destroyed < 4 || g.blocked != 0 || g.polls != g.collections || g.backward_seen != 1 {
                        bad.push(format!("gc stats: {g:?}"));
                    }
                }
                (other, _) => bad.push(format!("gc stats unexpected for {collector:?}: {other:?}")),
            }
            if !bad.is_empty() {
                failures.push(format!("{name} {collector:?}: {}\n{}", bad.join("; "), r.stderr));
            }
        }
    }
    assert_eq!(seen.len(), 30);
    assert!(failures.is_empty(), "{} configuration(s) failed:\n{}", failures.len(), failures.join("\n"));
    if let Some(path) = std::env::var_os("BORK_ADAPTIVE_STORAGE_REPORT") {
        let sha = std::env::var("BORK_ADAPTIVE_MATRIX_SHA").unwrap_or_else(|_| "unknown".into());
        std::fs::write(path, format!("# #481 internal matrix (revision {sha})\n\n| fixture | collector | exit | stdout | audit |\n|---|---|---|---|---|\n{}\n", report.join("\n"))).unwrap();
    }
}

/// #485 paired control: the same programs with the first node's lexical block left open across the overwrite. The root pins
/// the node in every collector (a2 = 2), which is why the pre-#485 fixtures never showed a2 = 0. 2 fixtures x 3 collectors = 6 runs,
/// kept apart from the 30-configuration matrix.
#[test]
fn open_region_control_pins_the_first_node_in_every_collector() {
    let mut failures = Vec::new();
    for name in ["fresh_in_active_buf_open", "fresh_in_active_segbuf_open"] {
        let bin = build_debug(name);
        for collector in [Collector::Off, Collector::Pending, Collector::Eager] {
            let r = run(&bin, collector);
            let mut bad = Vec::new();
            // a2 = 2 everywhere; b3 = 0 under a collector (B's block closed before the last read), 2 with the collector off.
            let (exit, out) = if collector == Collector::Off { (174, "2\n2\n2\n2\n") } else { (172, "2\n2\n2\n0\n") };
            if r.code != Some(exit) || r.stdout != out {
                bad.push(format!("exit/stdout {:?}/{:?}, expected {exit}/{out:?}", r.code, r.stdout));
            }
            match parse_audit_report(&r.stderr) {
                Err(e) => bad.push(format!("audit: {e}")),
                Ok(a) => {
                    if a["ordered_leases"] == 0 || a["adaptive_backward_leases"] == 0 || a["hidden_backward_leases"] != 0 {
                        bad.push(format!("lease counters: {a:?}"));
                    }
                    if (a["outstanding"] > 0) != (collector == Collector::Off) {
                        bad.push(format!("outstanding {} with collector {collector:?}", a["outstanding"]));
                    }
                    println!("| {name} | {collector:?} | {:?} | {:?} | {a:?} |", r.code, r.stdout);
                }
            }
            if !bad.is_empty() {
                failures.push(format!("{name} {collector:?}: {}\n{}", bad.join("; "), r.stderr));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
