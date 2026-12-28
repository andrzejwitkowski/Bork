//! What a `Rehome` makes of each kind of handle in a region that is newer than its target. The value of a block relies on it (`Rehome` with `keep`, #591): only a
//! `Strong` one has a lease to lose. In a file of its own: the debug runtime allows one thread per process.

use bork_runtime as _; // links the runtime symbols declared below
use std::ffi::c_void;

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
    fn bork_ref_rehome_out(output: *mut Handle, new_source: *mut c_void, reference: *const Handle);
    fn bork_ref_rehome_adaptive_out(output: *mut Handle, new_source: *mut c_void, reference: *const Handle);
    fn bork_ref_drop(reference: *mut Handle);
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
