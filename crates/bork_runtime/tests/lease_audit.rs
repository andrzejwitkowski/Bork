#![cfg(feature = "debug-runtime")]

use std::{ffi::c_void, process::Command};
use bork_runtime as _; // links the runtime symbols declared below

extern "C" {
    fn bork_arena_release_strong(arena: *mut c_void);
    fn bork_arena_create_dynamic(parent: *mut c_void, scoped: u8) -> *mut c_void;
    fn bork_arena_root_strong_if_dynamic(owner: *mut c_void, target: *mut c_void);
}

/// RFC 0008 §11.2: with BORK_LEASE_AUDIT=1 the counters are printed when the thread's ledger is torn down.
#[test]
fn audit_prints_counters_on_teardown() {
    if std::env::var_os("BORK_LEASE_AUDIT_CHILD").is_some() {
        unsafe {
            let null = std::ptr::null_mut();
            let older = bork_arena_create_dynamic(null, 0);
            let free = bork_arena_create_dynamic(null, 0);
            let newer = bork_arena_create_dynamic(null, 0);
            bork_arena_root_strong_if_dynamic(older, free); // ordered
            bork_arena_root_strong_if_dynamic(newer, free); // hidden backward
            bork_arena_release_strong(newer);
            bork_arena_release_strong(older);
        }
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["audit_prints_counters_on_teardown", "--exact", "--nocapture", "--test-threads=1"])
        .env("BORK_LEASE_AUDIT", "1")
        .env("BORK_LEASE_AUDIT_CHILD", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "child failed:\n{stderr}");
    assert!(
        stderr.contains("BORK_LEASE_AUDIT ordered_leases=1 adaptive_backward_leases=0 hidden_backward_leases=1 external_leases=0 observation_pins=0 self_lease_attempts=0 scoped_escape_attempts=0 ledger_mismatch=0"),
        "{stderr}"
    );
}
