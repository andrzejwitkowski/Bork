#![cfg(feature = "debug-runtime")]

use bork_runtime as _; // links the runtime symbols declared below
use std::{ffi::c_void, process::Command};

extern "C" {
    fn bork_arena_release_strong(arena: *mut c_void);
    fn bork_arena_create_dynamic(parent: *mut c_void, scoped: u8) -> *mut c_void;
    fn bork_arena_root_strong_if_dynamic(owner: *mut c_void, target: *mut c_void);
    fn bork_arena_register_strong_root(owner: *mut c_void, target: *mut c_void);
    fn bork_arena_push() -> *mut c_void;
    fn bork_arena_pop(arena: *mut c_void);
    fn bork_arena_strong_count(arena: *mut c_void) -> usize;
    fn bork_ref_create_adaptive_out(output: *mut [usize; 3], source: *mut c_void, target: *mut c_void, object: *mut c_void);
    fn bork_ref_create_out(output: *mut [usize; 3], source: *mut c_void, target: *mut c_void, object: *mut c_void);
    fn bork_ref_drop(reference: *mut [usize; 3]);
    fn bork_arena_alloc(arena: *mut c_void, size: usize, align: usize) -> *mut c_void;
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
            // #388: an adaptive handle from a newer dynamic owner is a counted `Back`, an adaptive backward edge.
            // An adaptive handle to a scoped arena: the audit must name I5' before the abort.
            "i5_adaptive" => {
                let parent = bork_arena_push();
                let scoped = bork_arena_create_dynamic(parent, 1);
                let mut handle = [0usize; 3];
                let mut object = 0u8;
                bork_ref_create_adaptive_out(&mut handle, parent, scoped, (&mut object as *mut u8).cast());
            }
            "back_dynamic" | "back_lexical" => {
                let mut object = 0u8;
                let mut handle = [0usize; 3];
                let owner = if case == "back_dynamic" { newer } else { bork_arena_push() };
                bork_ref_create_adaptive_out(&mut handle, owner, older, (&mut object as *mut u8).cast());
                bork_ref_drop(&mut handle);
                if case == "back_lexical" {
                    bork_arena_pop(owner);
                }
                for a in [newer, older, free] {
                    bork_arena_release_strong(a);
                }
            }
            // Conf: a handle of a free dynamic owner to a scoped arena is reported, and the lease is still created and counted.
            "conf_handle" => {
                let parent = bork_arena_push();
                let scoped = bork_arena_create_dynamic(parent, 1);
                let mut handle = [0usize; 3];
                bork_ref_create_out(&mut handle, older, scoped, bork_arena_alloc(scoped, 8, 8));
                assert_eq!(bork_arena_strong_count(scoped), 2);
                bork_ref_drop(&mut handle);
                for a in [scoped, newer, older, free] {
                    bork_arena_release_strong(a);
                }
                bork_arena_pop(parent);
            }
            _ => unreachable!(),
        }
    }
}

/// #388: `Back` from a dynamic owner feeds `adaptive_backward`; from a lexical owner it is an external lease, never a graph edge.
#[test]
fn back_handles_are_classified_by_the_owner() {
    for (case, line) in [
        ("back_dynamic", "ordered_leases=0 adaptive_backward_leases=1 hidden_backward_leases=0 external_leases=0"),
        ("back_lexical", "ordered_leases=0 adaptive_backward_leases=0 hidden_backward_leases=0 external_leases=1"),
    ] {
        let out = child(case);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{case} failed:\n{stderr}");
        assert!(stderr.contains(line), "{case}:\n{stderr}");
        assert!(stderr.contains("ledger_mismatch=0 unmatched_release=0 live_mismatch=0 invariant_aborts=0 outstanding=0 unowned_handles=0"), "{case}:\n{stderr}");
    }
}

/// RFC 0008 §11.2: the counters are printed when the thread's ledger is torn down.
#[test]
fn audit_prints_counters_on_teardown() {
    let out = child("clean");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "child failed:\n{stderr}");
    assert!(
        stderr.contains("BORK_LEASE_AUDIT ordered_leases=1 adaptive_backward_leases=0 hidden_backward_leases=1 external_leases=0 observation_pins=0 self_lease_attempts=0 scoped_escape_attempts=0 ledger_mismatch=0 unmatched_release=0 live_mismatch=0 invariant_aborts=0 outstanding=0 unowned_handles=0"),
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

/// #388: I5' on an adaptive handle still aborts, but the audit harness sees which invariant failed.
#[test]
fn adaptive_target_violation_is_visible_before_the_abort() {
    let out = child("i5_adaptive");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "I5' must still abort:\n{stderr}");
    assert!(stderr.contains("BORK_LEASE_AUDIT violation I5'"), "{stderr}");
}

/// RFC 0008 §11.2: under the audit an escape from a scope is counted instead of aborting, for a handle as for a root, and the ledger stays balanced.
#[test]
fn a_handle_that_escapes_its_scope_is_counted_and_balanced() {
    let out = child("conf_handle");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "the audit must not abort:\n{stderr}");
    assert!(
        stderr.contains("BORK_LEASE_AUDIT ordered_leases=1 adaptive_backward_leases=0 hidden_backward_leases=0 external_leases=0 observation_pins=0 self_lease_attempts=0 scoped_escape_attempts=1 ledger_mismatch=0 unmatched_release=0 live_mismatch=0 invariant_aborts=0 outstanding=0 unowned_handles=0"),
        "{stderr}"
    );
}
