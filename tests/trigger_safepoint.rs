//! Codegen integration tests for M9 progress and pressure triggers at generated safepoints (#394, RFC 0008 §12.1).
#![cfg(feature = "codegen")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn compile_fixture(src_path: &Path, dir: &Path, name: &str) -> PathBuf {
    let bin = dir.join(name);
    let out = Command::new(env!("CARGO_BIN_EXE_bork"))
        .args(["build", "-o"])
        .arg(&bin)
        .arg(src_path)
        .output()
        .expect("runs bork build");
    assert_eq!(out.status.code(), Some(0), "bork build failed:\n{}", String::from_utf8_lossy(&out.stderr));
    bin
}

fn run_bin(bin: &Path, mode: &str, k: &str, work: &str) -> (Option<i32>, String, String) {
    let out = Command::new(bin)
        .env_remove("BORK_ADAPTIVE_GC")
        .env_remove("BORK_ADAPTIVE_GC_EAGER")
        .env_remove("BORK_ADAPTIVE_GC_K")
        .env_remove("BORK_ADAPTIVE_GC_WORK")
        .env_remove("BORK_ADAPTIVE_GC_TIMING")
        .env_remove("BORK_ARENA_SNAPSHOT_ON")
        .env("BORK_ADAPTIVE_GC", mode)
        .env("BORK_ADAPTIVE_GC_EAGER", "0")
        .env("BORK_ADAPTIVE_GC_K", k)
        .env("BORK_ADAPTIVE_GC_WORK", work)
        .env("BORK_ARENA_STATS", "1")
        .output()
        .expect("runs binary");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn gc_field(stderr: &str, name: &str) -> u64 {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("bork gc stats:"))
        .unwrap_or_else(|| panic!("missing bork gc stats in:\n{stderr}"));
    line.split_whitespace()
        .filter_map(|kv| kv.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')))
        .next()
        .unwrap_or_else(|| panic!("missing `{name}` in: {line}"))
        .parse()
        .unwrap_or_else(|e| panic!("bad `{name}`: {e}: {line}"))
}

#[test]
fn weak_behind_loop_backedge_respects_k_across_all_policies() {
    let dir = scratch("trigger_weak_backedge");
    let src_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build/adaptive_refs/weak_behind_loop_backedge.bork");
    let bin = compile_fixture(&src_path, &dir, "weak_backedge");
    let max_work = u64::MAX.to_string();

    for mode in ["tracing", "rc", "rc-hybrid"] {
        // K=1: reclaimed on latch 1.
        let (code, stdout, stderr) = run_bin(&bin, mode, "1", &max_work);
        assert_eq!(code, Some(127), "{mode} K=1:\n{stderr}");
        assert_eq!(stdout, "10111\n1\n0\n7\n", "{mode} K=1:\n{stderr}");
        assert_eq!(gc_field(&stderr, "blocked"), 0, "{mode} K=1:\n{stderr}");
        assert!(gc_field(&stderr, "cause_active") >= 1, "{mode} K=1:\n{stderr}");
        assert_eq!(
            gc_field(&stderr, "collections"),
            gc_field(&stderr, "cause_forced")
                + gc_field(&stderr, "cause_eager")
                + gc_field(&stderr, "cause_active")
                + gc_field(&stderr, "cause_pressure")
                + gc_field(&stderr, "cause_pressure_empty"),
            "{mode} K=1 cause sum:\n{stderr}"
        );

        // K=3: fixture collects on latch 3 across all three policies.
        let (code, stdout, stderr) = run_bin(&bin, mode, "3", &max_work);
        assert_eq!(stdout, "10001\n1\n0\n7\n", "{mode} K=3:\n{stderr}");
        assert_eq!(code, Some(10001 & 0xff), "{mode} K=3 exit");
        assert_eq!(gc_field(&stderr, "blocked"), 0, "{mode} K=3:\n{stderr}");

        // K=1000000: deferred across the whole loop; cycle stays alive.
        let (code, stdout, stderr) = run_bin(&bin, mode, "1000000", &max_work);
        assert_eq!(code, Some(16), "{mode} K=1000000:\n{stderr}");
        assert_eq!(stdout, "10000\n0\n2\n2\n", "{mode} K=1000000:\n{stderr}");
        assert_eq!(gc_field(&stderr, "blocked"), 0, "{mode} K=1000000:\n{stderr}");
        assert_eq!(gc_field(&stderr, "collections"), 0, "{mode} K=1000000 must not collect:\n{stderr}");
    }
}

#[test]
fn pressure_before_progress_collects_at_generated_safepoints() {
    // Same cycle dropped before a loop, with K=1000000 and WORK=1: E1 decrement hits pressure before progress.
    let dir = scratch("trigger_pressure_before_progress");
    let src_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build/adaptive_refs/weak_behind_loop_backedge.bork");
    let bin = compile_fixture(&src_path, &dir, "pressure_backedge");

    for mode in ["tracing", "rc", "rc-hybrid"] {
        let (code, stdout, stderr) = run_bin(&bin, mode, "1000000", "1");
        assert_eq!(code, Some(127), "{mode} pressure:\n{stderr}");
        assert_eq!(stdout, "10111\n1\n0\n7\n", "{mode} pressure:\n{stderr}");
        assert_eq!(gc_field(&stderr, "blocked"), 0, "{mode} pressure:\n{stderr}");
        assert_eq!(gc_field(&stderr, "activations"), 0, "{mode} pressure must not activate active drain:\n{stderr}");
        assert!(gc_field(&stderr, "cause_pressure") >= 1, "{mode} pressure cause:\n{stderr}");
    }
}
