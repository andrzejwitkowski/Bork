//! What the MIR events of `src/mir/event.rs` claim about a slot, on the runtime itself (#572): a store links the new handle, writes the slot, then
//! releases what the slot held; a drop empties the slot before it releases. An arena that dies in the release runs its drops, and they see the slot.

use bork_runtime as _; // links the runtime symbols declared below
use std::{ffi::c_void, ptr::null_mut};

type Handle = [usize; 3];
const NONE: Handle = [0; 3];

extern "C" {
    fn bork_arena_create_dynamic(parent: *mut c_void, scoped: u8) -> *mut c_void;
    fn bork_arena_release_strong(arena: *mut c_void);
    fn bork_arena_strong_count(arena: *mut c_void) -> usize;
    fn bork_arena_alloc(arena: *mut c_void, size: usize, align: usize) -> *mut c_void;
    fn bork_arena_register_drop(arena: *mut c_void, value: *mut c_void, drop_fn: Option<unsafe extern "C" fn(*mut c_void)>);
    fn bork_ref_create_out(output: *mut Handle, source: *mut c_void, target: *mut c_void, object: *mut c_void);
    fn bork_ref_store_take_ptr(destination: *mut Handle, owner: *mut c_void, incoming: *const Handle);
    fn bork_ref_drop(reference: *mut Handle);
}

/// What the drop of the released arena saw.
struct Seen {
    slot: *const Handle,
    linked: *mut c_void,
    object: usize,
    count: usize,
    ran: bool,
}

unsafe extern "C" fn look(value: *mut c_void) {
    unsafe {
        let seen = &mut *value.cast::<Seen>();
        (seen.object, seen.ran) = ((*seen.slot)[1], true);
        if !seen.linked.is_null() {
            seen.count = bork_arena_strong_count(seen.linked);
        }
    }
}

/// A slot that holds the last lease of an arena whose drop looks at the slot.
unsafe fn last_lease(owner: *mut c_void, slot: *mut Handle, seen: *mut Seen) {
    unsafe {
        let old = bork_arena_create_dynamic(null_mut(), 0);
        let object = bork_arena_alloc(old, 8, 8);
        bork_arena_register_drop(old, seen.cast(), Some(look));
        bork_ref_create_out(slot, owner, old, object);
        bork_arena_release_strong(old);
    }
}

/// One test: the debug runtime takes one thread of execution.
#[test]
fn a_slot_is_written_or_emptied_before_its_old_content_is_released() {
    a_store();
    a_drop();
}

fn a_store() {
    unsafe {
        let (owner, new) = (bork_arena_create_dynamic(null_mut(), 0), bork_arena_create_dynamic(null_mut(), 0));
        let object = bork_arena_alloc(new, 8, 8);
        let (mut slot, mut incoming) = (NONE, NONE);
        let mut seen = Seen { slot: &raw const slot, linked: new, object: 0, count: 0, ran: false };
        last_lease(owner, &raw mut slot, &raw mut seen);
        bork_ref_create_out(&mut incoming, owner, new, object);
        let before = bork_arena_strong_count(new);
        bork_ref_store_take_ptr(&raw mut slot, owner, &incoming);
        assert!(seen.ran, "the store released the last lease");
        assert_eq!(seen.object, object as usize, "the slot was written before the release");
        assert_eq!(seen.count, before + 1, "the new handle was linked before the release, the incoming one not yet released");
        assert_eq!(bork_arena_strong_count(new), before, "the incoming handle is released too");
        bork_ref_drop(&raw mut slot);
        bork_arena_release_strong(new);
        bork_arena_release_strong(owner);
    }
}

fn a_drop() {
    unsafe {
        let owner = bork_arena_create_dynamic(null_mut(), 0);
        let mut slot = NONE;
        let mut seen = Seen { slot: &raw const slot, linked: null_mut(), object: 1, count: 0, ran: false };
        last_lease(owner, &raw mut slot, &raw mut seen);
        bork_ref_drop(&raw mut slot);
        assert!(seen.ran, "the drop released the last lease");
        assert_eq!(seen.object, 0, "the slot reads `None` while the arena dies");
        bork_arena_release_strong(owner);
    }
}
