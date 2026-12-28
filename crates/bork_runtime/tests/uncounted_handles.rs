//! What a handle without a lease (`Arena`, RFC 0008 5.2) can still do when its arena is gone. The verifier of the MIR relies on it (`looks_at_target` in `src/mir/lease.rs`, #591):
//! it lets the first kind through after the observation that kept the arena, and refuses the second.

use bork_runtime as _; // links the runtime symbols declared below
use std::{ffi::c_void, process::Command};

type Handle = [usize; 3];
const NONE: Handle = [0; 3];

extern "C" {
    fn bork_arena_create_dynamic(parent: *mut c_void, scoped: u8) -> *mut c_void;
    fn bork_arena_release_strong(arena: *mut c_void);
    fn bork_arena_strong_count(arena: *mut c_void) -> usize;
    fn bork_arena_alloc(arena: *mut c_void, size: usize, align: usize) -> *mut c_void;
    fn bork_ref_create_out(output: *mut Handle, source: *mut c_void, target: *mut c_void, object: *mut c_void);
    fn bork_ref_clone_same_owner_out(output: *mut Handle, reference: *const Handle);
    fn bork_ref_move_out(output: *mut Handle, reference: *mut Handle);
    fn bork_ref_is_none_ptr(reference: *const Handle) -> bool;
    fn bork_ref_equal_ptr(lhs: *const Handle, rhs: *const Handle) -> bool;
    fn bork_ref_drop(reference: *mut Handle);
    fn bork_ref_drop_value_ptr(reference: *const Handle);
    fn bork_ref_observe_out(output: *mut [usize; 2], reference: *const Handle);
    fn bork_ref_rehome_out(output: *mut Handle, new_source: *mut c_void, reference: *const Handle);
    fn bork_ref_store_take_ptr(destination: *mut Handle, owner: *mut c_void, incoming: *const Handle);
}

/// A handle of an arena to an object in it, after the arena.
unsafe fn left_over() -> Handle {
    let mut handle = NONE;
    unsafe {
        let arena = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        bork_ref_create_out(&mut handle, arena, arena, bork_arena_alloc(arena, 8, 8));
        assert_eq!(bork_arena_strong_count(arena), 1, "the handle holds no lease");
        bork_arena_release_strong(arena);
    }
    handle
}

#[test]
fn it_can_be_copied_moved_compared_and_dropped() {
    unsafe {
        let (mut a, b, mut copy, mut moved) = (left_over(), left_over(), NONE, NONE);
        bork_ref_clone_same_owner_out(&mut copy, &a);
        // The number of an arena is not given out again, so the answers are about the target it had.
        assert!(bork_ref_equal_ptr(&copy, &a) && !bork_ref_equal_ptr(&a, &b) && !bork_ref_equal_ptr(&a, &NONE));
        assert!(!bork_ref_is_none_ptr(&a));
        bork_ref_move_out(&mut moved, &mut a);
        assert!(bork_ref_is_none_ptr(&a) && bork_ref_equal_ptr(&moved, &copy));
        bork_ref_drop(&mut copy);
        bork_ref_drop_value_ptr(&moved);
        bork_ref_drop_value_ptr(&b);
    }
}

/// Re-run by the test below with `BORK_UNCOUNTED_CASE` set; a plain run does nothing.
#[test]
fn child() {
    let Ok(case) = std::env::var("BORK_UNCOUNTED_CASE") else { return };
    unsafe {
        let (handle, owner, mut out) = (left_over(), bork_arena_create_dynamic(std::ptr::null_mut(), 0), NONE);
        match case.as_str() {
            "nothing" => {}
            "observe" => bork_ref_observe_out(&mut [0; 2], &handle),
            "rehome" => bork_ref_rehome_out(&mut out, owner, &handle),
            "store" => bork_ref_store_take_ptr(&mut out, owner, &handle),
            "count" => drop(bork_arena_strong_count(handle[0] as *mut c_void)),
            other => panic!("unknown case {other}"),
        }
    }
}

#[test]
fn what_goes_on_to_the_target_aborts() {
    let run = |case: &str| {
        let out = Command::new(std::env::current_exe().unwrap()).args(["child", "--exact", "--nocapture", "--test-threads=1"]).env("BORK_UNCOUNTED_CASE", case).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    assert!(run("nothing").0);
    for case in ["observe", "rehome", "store", "count"] {
        let (ok, said) = run(case);
        assert!(!ok && !said.contains("unknown case"), "{case}: {said}");
        println!("{case}: {}", said.lines().find(|l| l.contains("panicked") || l.contains("arena") || l.contains("Alive")).unwrap_or(""));
    }
}
