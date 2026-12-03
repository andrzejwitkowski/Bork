#![cfg(feature = "debug-runtime")]

use bork_runtime as _; // links the runtime symbols declared below
use std::{ffi::c_void, process::Command};

extern "C" {
    fn bork_arena_release_strong(arena: *mut c_void);
    fn bork_arena_create_dynamic(parent: *mut c_void, scoped: u8) -> *mut c_void;
    fn bork_arena_root_strong_if_dynamic(owner: *mut c_void, target: *mut c_void);
    fn bork_arena_register_strong_root(owner: *mut c_void, target: *mut c_void);
}

fn child(case: &str) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["audit_child", "--exact", "--nocapture", "--test-threads=1"])
        .env("BORK_LEASE_AUDIT", "1")
        .env("BORK_LEASE_AUDIT_CASE", case)
        .output()
        .unwrap()
}

/// Re-run by the tests below with `BORK_LEASE_AUDIT_CASE` set; a plain run does nothing.
#[test]
fn audit_child() {
    let Ok(case) = std::env::var("BORK_LEASE_AUDIT_CASE") else { return };
    unsafe {
        let null = std::ptr::null_mut();
        let older = bork_arena_create_dynamic(null, 0);
        let free = bork_arena_create_dynamic(null, 0);
        let newer = bork_arena_create_dynamic(null, 0);
        match case.as_str() {
            "clean" => {
                bork_arena_root_strong_if_dynamic(older, free); // ordered
                bork_arena_root_strong_if_dynamic(newer, free); // hidden backward
                bork_arena_release_strong(newer);
                bork_arena_release_strong(older);
                bork_arena_release_strong(free);
            }
            // I1: a StrongRoot lease from a newer dynamic owner to an older arena aborts the process.
            "i1" => bork_arena_register_strong_root(newer, older),
            _ => unreachable!(),
        }
    }
}

/// RFC 0008 §11.2: the counters are printed when the thread's ledger is torn down.
#[test]
fn audit_prints_counters_on_teardown() {
    let out = child("clean");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "child failed:\n{stderr}");
    assert!(
        stderr.contains("BORK_LEASE_AUDIT ordered_leases=1 adaptive_backward_leases=0 hidden_backward_leases=1 external_leases=0 observation_pins=0 self_lease_attempts=0 scoped_escape_attempts=0 ledger_mismatch=0 unmatched_release=0 live_mismatch=0 invariant_aborts=0 outstanding=0"),
        "{stderr}"
    );
}

/// I1/I5' still abort, but the audit harness must be able to see which invariant failed.
#[test]
fn i1_violation_is_visible_before_the_abort() {
    let out = child("i1");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "I1 must still abort:\n{stderr}");
    assert!(stderr.contains("BORK_LEASE_AUDIT violation I1"), "{stderr}");
}
