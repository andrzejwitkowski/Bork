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
    fn bork_arena_push() -> *mut c_void;
    fn bork_arena_push_child(parent: *mut c_void) -> *mut c_void;
    fn bork_arena_pop(arena: *mut c_void);
    fn bork_arena_alloc(arena: *mut c_void, size: usize, align: usize) -> *mut c_void;
    fn bork_ref_create_out(output: *mut Handle, source: *mut c_void, target: *mut c_void, object: *mut c_void);
    fn bork_ref_create_adaptive_out(output: *mut Handle, source: *mut c_void, target: *mut c_void, object: *mut c_void);
    fn bork_ref_rehome_adaptive_out(output: *mut Handle, new_source: *mut c_void, reference: *const Handle);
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

/// The value of a block goes on to a region that is newer than its target (#591). Made anew, a `Strong` handle is `Weak` there and the lease is gone: that is why
/// it goes on as it is. One of another kind has no lease to lose, and `Back` is counted wherever it is made. `RefKind`: `None`, `Arena`, `Borrow`, `Strong`, `Weak`, `Back`.
#[test]
fn only_a_strong_handle_loses_its_lease_in_a_newer_region() {
    let kind = |h: &Handle| h[2] as u8;
    unsafe {
        let older = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let target = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let object = bork_arena_alloc(target, 8, 8);
        let newer = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let inside = bork_arena_push_child(target);
        let region = bork_arena_push();
        let made = |owner, adaptive: bool| {
            let mut h = NONE;
            if adaptive { bork_ref_create_adaptive_out(&mut h, owner, target, object) } else { bork_ref_create_out(&mut h, owner, target, object) }
            h
        };
        // The kind, its leases, and the kind and the leases of the one made from it.
        for (mut from, adaptive, was, becomes) in [
            (NONE, false, (0, 0), (0, 0)),
            (made(target, false), false, (1, 0), (4, 0)),
            (made(inside, false), false, (2, 0), (4, 0)),
            (made(older, false), false, (3, 1), (4, 0)),
            (made(newer, false), false, (4, 0), (4, 0)),
            (made(newer, true), true, (5, 1), (5, 1)),
        ] {
            let leases = |others: usize| bork_arena_strong_count(target) - 1 - others;
            // The other two counted handles of this table are there until their turn.
            let others = usize::from(kind(&from) < 3) + usize::from(kind(&from) < 5);
            assert_eq!((kind(&from), leases(others)), was);
            let mut to = NONE;
            if adaptive { bork_ref_rehome_adaptive_out(&mut to, region, &from) } else { bork_ref_rehome_out(&mut to, region, &from) }
            bork_ref_drop(&mut from);
            assert_eq!((kind(&to), leases(others)), becomes, "from {was:?}");
            bork_ref_drop(&mut to);
            assert_eq!(leases(others), 0, "from {was:?}");
        }
        bork_arena_pop(region);
        bork_arena_pop(inside);
        for arena in [newer, target, older] {
            bork_arena_release_strong(arena);
        }
    }
}
