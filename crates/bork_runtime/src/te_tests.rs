//! RFC 0008 §7.1 TE+ (A4): what the registry traces equals what the ledger holds, per owner, as `(slot, target)` pairs.
//! The ledger is fed by the protocol events (store, move, relocate, adopt), never by the registry, so each negative
//! test below breaks exactly one side and must fail the checkpoint.

use std::ffi::c_void;

use crate::arena::debug::ledger::{counters, transfer};
use crate::arena::{
    bork_arena_alloc, bork_arena_create_dynamic, bork_arena_register_drop, bork_arena_register_glue, verify_trace_all, GlueKind,
};
use crate::refs::*;

const SLOT: usize = std::mem::size_of::<RefHandle>();

fn run(test: impl FnOnce() + Send + 'static) {
    if let Err(panic) = std::thread::spawn(test).join() {
        std::panic::resume_unwind(panic);
    }
}

fn dynamic() -> *mut c_void {
    unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) }
}

fn object(arena: *mut c_void) -> *mut c_void {
    unsafe { bork_arena_alloc(arena, 8, 8) }
}

/// `n` zeroed handle slots in `arena`.
unsafe fn slots(arena: *mut c_void, n: usize) -> *mut RefHandle {
    let p = bork_arena_alloc(arena, n * SLOT, 8).cast::<RefHandle>();
    std::ptr::write_bytes(p.cast::<u8>(), 0, n * SLOT);
    p
}

/// A counted handle to `target` stored in `slot`, owned by `owner` (the codegen `create` + `store_take` sequence).
unsafe fn store(owner: *mut c_void, slot: *mut RefHandle, target: *mut c_void) {
    bork_ref_store_take(slot, owner, bork_ref_create(owner, target, object(target)));
}

unsafe fn register(owner: *mut c_void, slot: *mut RefHandle) {
    bork_arena_register_ref_drop(owner, slot);
}

fn clean() {
    let c = counters();
    assert_eq!((c.ledger_mismatch, c.unmatched_release), (0, 0), "{c:?}");
}

#[test]
fn live_back_cycle_is_checked_without_destroying_anything() {
    run(|| unsafe {
        let (a, b) = (dynamic(), dynamic()); // id(a) < id(b)
        let (sa, sb) = (slots(a, 1), slots(b, 1));
        store(a, sa, b); // a -Strong-> b
        register(a, sa);
        bork_ref_store_take_adaptive(sb, b, bork_ref_create_adaptive(b, a, object(a))); // b -Back-> a
        register(b, sb);
        assert!(counters().adaptive_backward >= 1, "b -> a is a Back lease");
        // Remove the external initial roots: only the cycle keeps both arenas alive.
        crate::arena::bork_arena_release_strong(a);
        crate::arena::bork_arena_release_strong(b);
        assert_eq!((crate::arena::bork_arena_strong_count(a), crate::arena::bork_arena_strong_count(b)), (1, 1));
        verify_trace_all();
        crate::arena::verify_live_leases();
        clean();
    });
}

#[test]
fn several_owners_of_one_target_are_told_apart() {
    run(|| unsafe {
        use crate::arena::debug::ledger::stored_handles;
        let (a1, a2, t) = (dynamic(), dynamic(), dynamic());
        let (s1, s2) = (slots(a1, 1), slots(a2, 1));
        store(a1, s1, t);
        store(a2, s2, t);
        register(a1, s1);
        register(a2, s2);
        verify_trace_all();
        assert_eq!((stored_handles(a1.addr()), stored_handles(a2.addr())), (vec![(s1.addr(), t.addr())], vec![(s2.addr(), t.addr())]));
        // The second owner's handle goes first: exactly its lease leaves, the first owner's stays.
        bork_ref_drop(s2);
        assert_eq!((stored_handles(a1.addr()), stored_handles(a2.addr())), (vec![(s1.addr(), t.addr())], vec![]));
        verify_trace_all();
        bork_ref_drop(s1);
        assert_eq!(stored_handles(a1.addr()), vec![]);
        verify_trace_all();
        clean();
    });
}

#[test]
#[should_panic(expected = "TE+")]
fn a_lease_attributed_to_the_wrong_owner_fails() {
    run(|| unsafe {
        let (a1, a2, t) = (dynamic(), dynamic(), dynamic());
        let (s1, s2) = (slots(a1, 1), slots(a2, 1));
        store(a1, s1, t);
        store(a2, s2, t);
        register(a1, s1);
        register(a2, s2);
        transfer(a1.addr(), a2.addr()); // the ledger now says a2 holds both
        verify_trace_all();
    });
}

#[test]
fn a_move_unbinds_the_source_and_the_store_rebinds_it() {
    run(|| unsafe {
        let (a, b, t) = (dynamic(), dynamic(), dynamic());
        let (from, to, tmp) = (slots(a, 1), slots(b, 1), slots(a, 1));
        store(a, from, t);
        register(a, from);
        register(b, to);
        bork_ref_move_out(tmp, from); // `from` is `None` now; its lease is in flight
        verify_trace_all();
        bork_ref_store_take_ptr(to, b, tmp);
        verify_trace_all(); // the lease is `b`'s, stored in `to`
        clean();
    });
}

#[test]
fn buffer_relocation_moves_the_leases_with_the_handles() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        let (old, new) = (slots(a, 4), slots(a, 8));
        for i in 0..4 {
            store(a, old.add(i), t);
        }
        register_buf(a, old, 4);
        // `bufGrow`: bitwise copy, zero the source, relocate the leases.
        std::ptr::copy_nonoverlapping(old, new, 4);
        std::ptr::write_bytes(old.cast::<u8>(), 0, 4 * SLOT);
        crate::arena::debug::ledger::bork_debug_lease_relocate(new.cast(), old.cast(), 4 * SLOT);
        register_buf(a, new, 8);
        verify_trace_all();
        clean();
    });
}

#[test]
#[should_panic(expected = "TE+")]
fn buffer_relocation_without_the_ledger_hook_fails() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        let (old, new) = (slots(a, 2), slots(a, 4));
        store(a, old, t);
        register_buf(a, old, 2);
        std::ptr::copy_nonoverlapping(old, new, 2);
        std::ptr::write_bytes(old.cast::<u8>(), 0, 2 * SLOT);
        register_buf(a, new, 4);
        verify_trace_all();
    });
}

#[repr(C)]
struct Header {
    ptr: *mut RefHandle,
    cap: usize,
}

/// A `Buf<ArenaRef<T>>` header registered as `BufRefs`, as `bufAlloc` does.
unsafe fn register_buf(arena: *mut c_void, ptr: *mut RefHandle, cap: usize) {
    let header = bork_arena_alloc(arena, std::mem::size_of::<Header>(), 8).cast::<Header>();
    header.write(Header { ptr, cap });
    bork_arena_register_glue(arena, header.cast(), GlueKind::BufRefs as u32, Some(bork_buf_drop_refs), None);
}

#[test]
fn segmented_buffers_register_one_entry_per_segment() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        let (seg0, seg1) = (slots(a, 2), slots(a, 4));
        store(a, seg0, t);
        store(a, seg0.add(1), t);
        store(a, seg1.add(3), t);
        register_buf(a, seg0, 2);
        register_buf(a, seg1, 4);
        verify_trace_all();
        clean();
    });
}

/// An enum object: tag, then a handle payload only for tag 1.
#[repr(C)]
struct EnumObject {
    tag: u32,
    pad: u32,
    held: RefHandle,
}

unsafe extern "C" fn trace_enum(object: *mut c_void, sink: *mut c_void) {
    let o = object.cast::<EnumObject>();
    if (*o).tag == 1 {
        bork_trace_ref(sink, &raw const (*o).held);
    }
}

unsafe extern "C" fn drop_enum(object: *mut c_void) {
    let o = object.cast::<EnumObject>();
    if (*o).tag == 1 {
        bork_ref_drop(&raw mut (*o).held);
    }
}

unsafe fn enum_object(owner: *mut c_void, tag: u32, target: *mut c_void) -> *mut EnumObject {
    let o = bork_arena_alloc(owner, std::mem::size_of::<EnumObject>(), 8).cast::<EnumObject>();
    std::ptr::write_bytes(o.cast::<u8>(), 0, std::mem::size_of::<EnumObject>());
    (*o).tag = tag;
    if tag == 1 {
        store(owner, &raw mut (*o).held, target);
    }
    bork_arena_register_glue(owner, o.cast(), GlueKind::Enum as u32, Some(drop_enum), Some(trace_enum));
    o
}

#[test]
fn enum_entries_trace_only_the_live_variant() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        enum_object(a, 1, t); // the handle variant: one `(slot, target)`
        enum_object(a, 0, t); // the unit variant: nothing
        verify_trace_all();
        clean();
    });
}

#[test]
fn closure_captures_are_one_ref_slot_entry_each() {
    run(|| unsafe {
        let (a, t1, t2) = (dynamic(), dynamic(), dynamic());
        let env = slots(a, 2);
        store(a, env, t1);
        register(a, env);
        store(a, env.add(1), t2);
        register(a, env.add(1));
        verify_trace_all();
        clean();
    });
}

#[test]
#[should_panic(expected = "TE+")]
fn a_duplicate_edge_fails() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        let s = slots(a, 1);
        store(a, s, t);
        register(a, s);
        register(a, s); // the same slot twice: it would be released twice
        verify_trace_all();
    });
}

#[test]
#[should_panic(expected = "TE+")]
fn a_missing_edge_fails() {
    run(|| unsafe {
        let (a, other, t) = (dynamic(), dynamic(), dynamic());
        let (s, lost) = (slots(a, 1), slots(other, 1));
        store(a, s, t);
        register(a, s);
        store(other, lost, t); // a counted handle in a slot no entry covers
        verify_trace_all();
    });
}

unsafe extern "C" fn noop(_: *mut c_void) {}

#[test]
#[should_panic(expected = "TE+")]
fn an_opaque_entry_cannot_hide_a_counted_lease() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        let s = slots(a, 1);
        store(a, s, t);
        bork_arena_register_drop(a, s.cast(), Some(noop)); // Opaque: traces nothing, the ledger still holds the lease
        verify_trace_all();
    });
}

#[test]
fn trace_is_read_only() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        let s = slots(a, 1);
        store(a, s, t);
        register(a, s);
        let before = crate::arena::bork_arena_strong_count(t);
        verify_trace_all();
        verify_trace_all();
        assert_eq!(crate::arena::bork_arena_strong_count(t), before);
        assert_eq!((*s).control, t); // the slot is untouched
    });
}

#[test]
fn a_directly_registered_slot_needs_no_codegen_hook() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        let s = slots(a, 1);
        s.write(bork_ref_create(a, t, object(t))); // a local handle moved bitwise into its slot
        register(a, s);
        verify_trace_all();
        clean();
    });
}

#[test]
fn a_buf_refs_entry_releases_with_the_runtime_drop_whatever_was_passed() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        let buf = slots(a, 1);
        store(a, buf, t);
        let header = bork_arena_alloc(a, std::mem::size_of::<Header>(), 8).cast::<Header>();
        header.write(Header { ptr: buf, cap: 1 });
        crate::arena::register_glue(a, header.cast(), GlueKind::BufRefs, noop, None);
        assert_eq!(crate::arena::bork_arena_strong_count(t), 2);
        crate::arena::bork_arena_release_strong(a); // runs the drops: the handle is released
        assert_eq!(crate::arena::bork_arena_strong_count(t), 1);
    });
}

unsafe extern "C" fn drop_nothing(_: *mut c_void) {}

#[test]
#[should_panic(expected = "still owns leases")]
fn correct_trace_with_incomplete_drop_glue_is_caught_after_run_drops() {
    run(|| unsafe {
        let (a, t) = (dynamic(), dynamic());
        enum_object(a, 1, t); // trace_enum is right, but the drop below releases nothing
        let o = enum_object(a, 0, t);
        let _ = o;
        // Replace the live variant's drop with one that leaks the handle: a second object, registered by hand.
        let leaky = bork_arena_alloc(a, std::mem::size_of::<EnumObject>(), 8).cast::<EnumObject>();
        std::ptr::write_bytes(leaky.cast::<u8>(), 0, std::mem::size_of::<EnumObject>());
        (*leaky).tag = 1;
        store(a, &raw mut (*leaky).held, t);
        crate::arena::register_glue(a, leaky.cast(), GlueKind::Enum, drop_nothing, Some(trace_enum));
        crate::arena::release_strong_internal(a); // runs the drops, then checks that `a` owns nothing
    });
}

#[test]
#[should_panic(expected = "dedicated registration")]
fn the_generic_abi_rejects_every_kind_but_buf_refs_and_enum() {
    for kind in [GlueKind::StrongRoot, GlueKind::RefSlot, GlueKind::Observation, GlueKind::VecRefs, GlueKind::Closure, GlueKind::Opaque] {
        let rejected = std::panic::catch_unwind(|| crate::arena::generic_glue_kind(kind as u32)).is_err();
        assert!(rejected, "{kind:?} must be rejected");
    }
    for kind in [GlueKind::BufRefs, GlueKind::Enum] {
        assert_eq!(crate::arena::generic_glue_kind(kind as u32), kind);
    }
    crate::arena::generic_glue_kind(GlueKind::StrongRoot as u32); // and the message names the dedicated entry points
}
