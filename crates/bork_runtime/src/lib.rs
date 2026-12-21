#![allow(clippy::missing_safety_doc)]

mod arena;
mod refs;
#[cfg_attr(not(feature = "debug-runtime"), allow(dead_code))] // the release consumer is the collector (M6b)
mod trace;
mod text;
#[cfg(all(test, feature = "debug-runtime"))]
mod te_tests;

/// `RefHandle` ABI as `(size, align, [control, object, kind] offsets)`; compared against the
/// LLVM `Ref` struct in `bork` (RFC 0002 INV-9).
pub const REF_HANDLE_LAYOUT: (usize, usize, [usize; 3]) = {
    use refs::RefHandle;
    use std::mem::{align_of, offset_of, size_of};
    (
        size_of::<RefHandle>(),
        align_of::<RefHandle>(),
        [
            offset_of!(RefHandle, control),
            offset_of!(RefHandle, object),
            offset_of!(RefHandle, kind),
        ],
    )
};

use std::io::{self, Write};
use std::slice;

#[no_mangle]
pub extern "C" fn bork_print_i64(value: i64) {
    let mut stdout = io::stdout().lock();
    let _ = write!(stdout, "{value}");
    let _ = stdout.flush();
}

#[no_mangle]
pub unsafe extern "C" fn bork_print_str(ptr: *const u8, len: usize) {
    // SAFETY: The caller supplies `len` readable bytes at `ptr`.
    unsafe { write_bytes(ptr, len, false) };
}

#[no_mangle]
pub extern "C" fn bork_println_i64(value: i64) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{value}");
    let _ = stdout.flush();
    drop(stdout);
    arena::maybe_snapshot(value);
}

#[no_mangle]
pub unsafe extern "C" fn bork_println_str(ptr: *const u8, len: usize) {
    // SAFETY: The caller supplies `len` readable bytes at `ptr`.
    unsafe { write_bytes(ptr, len, true) };
}

unsafe fn write_bytes(ptr: *const u8, len: usize, newline: bool) {
    #[cfg(feature = "debug-runtime")]
    arena::debug::diag::check(ptr as usize, len, false);
    let mut stdout = io::stdout().lock();
    if len == 0 {
        if newline {
            let _ = writeln!(stdout);
        }
        let _ = stdout.flush();
        return;
    }
    assert!(!ptr.is_null(), "string pointer must not be null");
    // SAFETY: The caller guarantees that `ptr` references `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    let _ = stdout.write_all(bytes);
    if newline {
        let _ = stdout.write_all(b"\n");
    }
    let _ = stdout.flush();
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;

    use super::arena::*;
    use super::refs::*;

    unsafe extern "C" fn drop_ref_slot(value: *mut c_void) {
        unsafe { bork_ref_drop(value.cast()) };
    }

    #[test]
    fn alloc_advances_and_respects_alignment() {
        let arena = bork_arena_push();
        // SAFETY: `arena` is live until the matching pop below.
        let (first, second) =
            unsafe { (bork_arena_alloc(arena, 3, 1), bork_arena_alloc(arena, 8, 8)) };
        assert_ne!(first, second);
        assert_eq!(second as usize % 8, 0);
        // SAFETY: This is the only pop of the live handle.
        unsafe { bork_arena_pop(arena) };
    }

    #[test]
    fn reset_reclaims_allocations() {
        let arena = bork_arena_push();
        // SAFETY: `arena` is live and accessed sequentially.
        let (before, after) = unsafe {
            let before = bork_arena_alloc(arena, 64, 8);
            let arena = bork_arena_reset(arena);
            let after = bork_arena_alloc(arena, 64, 8);
            bork_arena_pop(arena);
            (before, after)
        };
        assert_eq!(before, after);
    }

    #[test]
    fn arena_ids_are_monotonic_and_follow_the_parent_tree() {
        let root = bork_arena_root();
        let parent = unsafe { bork_arena_push_child(root) };
        let child = unsafe { bork_arena_push_child(parent) };
        assert!(unsafe { bork_arena_id(root) } < unsafe { bork_arena_id(parent) });
        assert!(unsafe { bork_arena_id(parent) } < unsafe { bork_arena_id(child) });
        assert_eq!(unsafe { bork_arena_depth(child) }, unsafe {
            bork_arena_depth(parent)
        } + 1);
        unsafe {
            bork_arena_pop(child);
            bork_arena_pop(parent);
        }
    }

    #[test]
    fn arena_handles_are_non_dereferenced_id_tokens() {
        let root = bork_arena_root();
        let arena = unsafe { bork_arena_create_dynamic(root, 0) };
        assert_eq!(root.addr(), unsafe { bork_arena_id(root) } as usize);
        assert_eq!(arena.addr(), unsafe { bork_arena_id(arena) } as usize);
        unsafe {
            bork_arena_release_strong(arena);
        }
    }

    #[test]
    #[should_panic(expected = "unknown arena handle")]
    fn released_metadata_rejects_stale_arena_tokens() {
        let root = bork_arena_root();
        let arena = unsafe { bork_arena_create_dynamic(root, 0) };
        unsafe {
            bork_arena_retain_weak(arena);
            bork_arena_release_strong(arena);
            bork_arena_release_weak(arena);
        }
        state_of(arena);
    }

    #[test]
    fn recycled_payload_and_reset_get_fresh_generation_ids() {
        let first = bork_arena_push();
        let first_id = unsafe { bork_arena_id(first) };
        let first_payload = unsafe { bork_arena_alloc(first, 8, 8) };
        unsafe { bork_arena_pop(first) };

        let second = bork_arena_push();
        let second_id = unsafe { bork_arena_id(second) };
        let second_payload = unsafe { bork_arena_alloc(second, 8, 8) };
        assert!(first_id < second_id);
        assert_eq!(first_payload, second_payload, "test expects pool reuse");

        let reset = unsafe { bork_arena_reset(second) };
        assert!(second_id < unsafe { bork_arena_id(reset) });
        unsafe { bork_arena_pop(reset) };
    }

    #[test]
    fn classifier_and_arena_level_rc_cover_strong_weak_and_pinning() {
        let root = bork_arena_root();
        let older = unsafe { bork_arena_create_dynamic(root, 0) };
        let newer = unsafe { bork_arena_create_dynamic(root, 0) };
        assert_eq!(
            unsafe { bork_arena_classify(root, older) },
            RefKind::Strong
        );
        assert_eq!(
            unsafe { bork_arena_classify(newer, older) },
            RefKind::Weak
        );

        unsafe { bork_arena_retain_weak(older) };
        assert!(unsafe { bork_arena_weak_upgrade(older) });
        assert_eq!(unsafe { bork_arena_strong_count(older) }, 2);
        #[cfg(feature = "debug-runtime")]
        assert_ledger_clean(); // the raw upgrade is ledgered: cardinality 2 == strong_count 2
        unsafe { bork_arena_release_strong(older) };
        assert_eq!(unsafe { bork_arena_state(older) }, ArenaState::Alive);
        unsafe { bork_arena_release_strong(older) };
        assert_eq!(unsafe { bork_arena_state(older) }, ArenaState::Dead);
        assert!(!unsafe { bork_arena_weak_upgrade(older) });
        unsafe {
            bork_arena_release_weak(older);
            bork_arena_release_strong(newer);
        }
        #[cfg(feature = "debug-runtime")]
        assert_ledger_clean(); // a failed upgrade records nothing; every release matched
    }

    #[test]
    fn ref_move_has_no_rc_and_overwrite_releases_the_old_value() {
        let root = bork_arena_root();
        let target = unsafe { bork_arena_create_dynamic(root, 0) };
        let object = unsafe { bork_arena_alloc(target, 8, 8) };
        let mut original = unsafe { bork_ref_create(root, target, object) };
        assert_eq!(original.kind, RefKind::Strong);
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 2);

        let mut moved = unsafe { bork_ref_move(&mut original) };
        assert_eq!(original.kind, RefKind::None);
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 2);

        unsafe { bork_ref_store(&mut moved, root, RefHandle::none()) };
        assert_eq!(moved.kind, RefKind::None);
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 1);
        unsafe { bork_arena_release_strong(target) };
    }

    #[test]
    fn expired_weak_observes_as_none_and_live_observation_pins_payload() {
        let root = bork_arena_root();
        let target = unsafe { bork_arena_create_dynamic(root, 0) };
        let newer_source = unsafe { bork_arena_create_dynamic(root, 0) };
        let object = unsafe { bork_arena_alloc(target, 8, 8) };
        let mut weak = unsafe { bork_ref_create(newer_source, target, object) };
        assert_eq!(weak.kind, RefKind::Weak);

        let observation = unsafe { bork_ref_observe(weak) };
        assert_eq!(observation.object, object);
        unsafe { bork_arena_release_strong(target) };
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Alive);
        unsafe { bork_ref_release_observation(observation) };
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Dead);

        let expired = unsafe { bork_ref_observe(weak) };
        assert!(expired.object.is_null());
        assert!(unsafe { bork_ref_equal(weak, RefHandle::none()) });
        unsafe {
            bork_ref_drop(&mut weak);
            bork_arena_release_strong(newer_source);
        }
    }

    /// #468 D1: a clone of an EXPIRED Weak keeps its class, takes a counted weak lease on the dead arena, cannot observe the
    /// dead target, and releases cleanly. The expiry is established first (the observation of the original is null).
    #[test]
    fn cloning_an_expired_weak_keeps_the_kind_and_a_balanced_weak_count() {
        let root = bork_arena_root();
        let target = unsafe { bork_arena_create_dynamic(root, 0) };
        let newer_source = unsafe { bork_arena_create_dynamic(root, 0) };
        let object = unsafe { bork_arena_alloc(target, 8, 8) };
        let mut weak = unsafe { bork_ref_create(newer_source, target, object) };
        assert_eq!(weak.kind, RefKind::Weak);
        // The Weak counts on the target, never as a strong lease.
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 1);
        let weak0 = unsafe { bork_arena_weak_count(target) };
        // Expire: the last strong reference goes, the arena dies, the handle stays.
        unsafe { bork_arena_release_strong(target) };
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Dead);
        assert!(unsafe { bork_ref_observe(weak) }.object.is_null(), "the original is expired");
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 0);

        let mut copy = unsafe { bork_ref_clone_same_owner(weak) };
        assert_eq!(copy.kind, RefKind::Weak, "clone_same_owner keeps the class of its source");
        assert_eq!((copy.control, copy.object), (weak.control, weak.object));
        assert_eq!(unsafe { bork_arena_weak_count(target) }, weak0 + 1, "one counted weak lease");
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 0, "no strong lease on a dead arena");
        assert!(unsafe { bork_ref_observe(copy) }.object.is_null(), "the dead target cannot be observed through the copy");
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Dead);

        unsafe { bork_ref_drop(&mut copy) };
        assert_eq!(unsafe { bork_arena_weak_count(target) }, weak0, "the copy's release restores the count");
        unsafe {
            bork_ref_drop(&mut weak);
            bork_arena_release_strong(newer_source);
        }
    }

    #[test]
    fn observation_pin_survives_temporary_ref_drop() {
        let root = bork_arena_root();
        let target = unsafe { bork_arena_create_dynamic(root, 0) };
        let object = unsafe { bork_arena_alloc(target, 8, 8) };
        let handle = unsafe { bork_ref_create(root, target, object) };
        unsafe { bork_arena_retain_weak(target) };
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 2);

        let observation = unsafe { bork_ref_observe(handle) };
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 3);
        unsafe { bork_ref_drop_value(handle) };
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 2);

        unsafe { bork_arena_release_strong(target) };
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Alive);
        unsafe { bork_ref_release_observation(observation) };
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Dead);
        unsafe { bork_arena_release_weak(target) };
        #[cfg(feature = "debug-runtime")]
        assert_ledger_clean();
    }

    #[test]
    fn weak_observation_pin_survives_temporary_ref_drop() {
        let root = bork_arena_root();
        let target = unsafe { bork_arena_create_dynamic(root, 0) };
        let source = unsafe { bork_arena_create_dynamic(root, 0) };
        let object = unsafe { bork_arena_alloc(target, 8, 8) };
        let weak = unsafe { bork_ref_create(source, target, object) };
        unsafe { bork_arena_retain_weak(target) };
        assert_eq!(weak.kind, RefKind::Weak);

        let observation = unsafe { bork_ref_observe(weak) };
        assert_eq!(unsafe { bork_arena_strong_count(target) }, 2);
        unsafe { bork_ref_drop_value(weak) };
        unsafe { bork_arena_release_strong(target) };
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Alive);
        unsafe { bork_ref_release_observation(observation) };
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Dead);
        unsafe {
            bork_arena_release_weak(target);
            bork_arena_release_strong(source);
        }
    }

    #[test]
    fn arena_destruction_drops_managed_fields_before_recycling_payload() {
        let root = bork_arena_root();
        let owner = unsafe { bork_arena_create_dynamic(root, 0) };
        let target = unsafe { bork_arena_create_dynamic(root, 0) };
        unsafe {
            bork_arena_retain_weak(owner);
            bork_arena_retain_weak(target);
        }
        let object = unsafe { bork_arena_alloc(target, 8, 8) };
        let slot = unsafe { bork_arena_alloc(owner, size_of::<RefHandle>(), align_of::<RefHandle>()) }
            .cast::<RefHandle>();
        unsafe {
            slot.write(bork_ref_create(owner, target, object));
            bork_arena_register_drop(owner, slot.cast(), Some(drop_ref_slot));
            bork_arena_release_strong(target);
        }
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Alive);

        unsafe { bork_arena_release_strong(owner) };
        assert_eq!(unsafe { bork_arena_state(owner) }, ArenaState::Dead);
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Dead);
        unsafe {
            bork_arena_release_weak(owner);
            bork_arena_release_weak(target);
        }
    }

    #[test]
    fn cache_graph_drops_dynamic_arenas_but_keeps_domain_root() {
        let domain = bork_arena_root();
        let cache = unsafe { bork_arena_create_dynamic(domain, 0) };
        let root_node = unsafe { bork_arena_create_dynamic(domain, 0) };
        let child_node = unsafe { bork_arena_create_dynamic(domain, 0) };
        for arena in [cache, root_node, child_node] {
            unsafe { bork_arena_retain_weak(arena) };
        }

        unsafe fn register_ref(
            owner: *mut c_void,
            target: *mut c_void,
            object: *mut c_void,
        ) -> RefKind {
            let slot = bork_arena_alloc(owner, size_of::<RefHandle>(), align_of::<RefHandle>())
                .cast::<RefHandle>();
            let reference = bork_ref_create(owner, target, object);
            let kind = reference.kind;
            slot.write(reference);
            bork_arena_register_drop(owner, slot.cast(), Some(drop_ref_slot));
            kind
        }

        let root_object = unsafe { bork_arena_alloc(root_node, 1, 1) };
        let child_object = unsafe { bork_arena_alloc(child_node, 1, 1) };
        let cache_object = unsafe { bork_arena_alloc(cache, 1, 1) };
        let cache_ref = unsafe { bork_ref_create(domain, cache, cache_object) };
        assert_eq!(cache_ref.kind, RefKind::Strong);
        unsafe {
            // Cache owns strong root/hot edges; root owns a strong child edge.
            assert_eq!(
                register_ref(cache, root_node, root_object),
                RefKind::Strong
            );
            assert_eq!(
                register_ref(cache, child_node, child_object),
                RefKind::Strong
            );
            assert_eq!(
                register_ref(root_node, child_node, child_object),
                RefKind::Strong
            );
            // The child-to-parent back edge is weak because child_node is newer.
            assert_eq!(
                register_ref(child_node, root_node, root_object),
                RefKind::Weak
            );
        }

        unsafe {
            bork_ref_drop_value(cache_ref);
            bork_arena_release_strong(cache);
            bork_arena_release_strong(root_node);
            bork_arena_release_strong(child_node);
        }
        assert_eq!(unsafe { bork_arena_state(cache) }, ArenaState::Dead);
        assert_eq!(unsafe { bork_arena_state(root_node) }, ArenaState::Dead);
        assert_eq!(unsafe { bork_arena_state(child_node) }, ArenaState::Dead);
        assert_eq!(unsafe { bork_arena_state(domain) }, ArenaState::Alive);

        unsafe {
            bork_arena_release_weak(cache);
            bork_arena_release_weak(root_node);
            bork_arena_release_weak(child_node);
        }
        assert_eq!(control_count(), 1, "only the domain root may remain");
    }

    #[test]
    fn ref_handle_matches_the_stable_c_layout() {
        assert_eq!(size_of::<RefHandle>(), 24);
        assert_eq!(align_of::<RefHandle>(), 8);
        assert_eq!(size_of::<RefKind>(), 1);
    }

    #[test]
    fn self_store_keeps_the_last_owner_alive() {
        let root = bork_arena_root();
        let target = unsafe { bork_arena_create_dynamic(root, 0) };
        let object = unsafe { bork_arena_alloc(target, 8, 8) };
        let mut slot = unsafe { bork_ref_create(root, target, object) };
        let before = unsafe { bork_arena_strong_count(target) };
        let incoming = slot;
        unsafe { bork_ref_store(&mut slot, root, incoming) };
        assert_eq!(unsafe { bork_arena_strong_count(target) }, before);
        assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Alive);
        assert!(!unsafe { bork_ref_is_none(slot) });
        unsafe {
            bork_ref_drop(&mut slot);
            bork_arena_release_strong(target);
        }
    }

    #[test]
    fn same_arena_ref_is_arena_kind_without_extra_rc() {
        let root = bork_arena_root();
        let arena = unsafe { bork_arena_create_dynamic(root, 0) };
        unsafe { bork_arena_retain_weak(arena) };
        let before = unsafe { bork_arena_strong_count(arena) };
        let object = unsafe { bork_arena_alloc(arena, 8, 8) };
        let handle = unsafe { bork_ref_create(arena, arena, object) };
        assert_eq!(handle.kind, RefKind::Arena);
        assert_eq!(unsafe { bork_arena_strong_count(arena) }, before);
        unsafe {
            bork_ref_drop_value(handle);
            bork_arena_release_strong(arena);
        }
        assert_eq!(unsafe { bork_arena_state(arena) }, ArenaState::Dead);
        unsafe { bork_arena_release_weak(arena) };
    }

    #[test]
    fn scoped_child_borrow_does_not_outlive_its_lexical_parent() {
        let parent = bork_arena_push();
        let child = unsafe { bork_arena_create_dynamic(parent, 1) };
        unsafe { bork_arena_retain_weak(child) };
        assert_eq!(
            unsafe { bork_arena_classify(child, parent) },
            RefKind::Borrow
        );
        assert_eq!(
            unsafe { bork_arena_classify(parent, child) },
            RefKind::Strong
        );
        assert!(unsafe { bork_arena_id(parent) } < unsafe { bork_arena_id(child) });
        unsafe { bork_arena_release_strong(child) };
        assert_eq!(unsafe { bork_arena_state(child) }, ArenaState::Dead);
        unsafe { bork_arena_release_weak(child) };
        unsafe { bork_arena_pop(parent) };
    }

    #[test]
    fn scoped_child_registered_root_drops_before_parent_recycle() {
        let parent = bork_arena_push();
        let child = unsafe { bork_arena_create_dynamic(parent, 1) };
        unsafe {
            bork_arena_retain_weak(child);
            bork_arena_register_strong_root(parent, child);
            bork_arena_pop(parent);
        }
        assert_eq!(unsafe { bork_arena_state(child) }, ArenaState::Dead);
        unsafe { bork_arena_release_weak(child) };
    }

    #[test]
    fn second_strong_root_keeps_a_dynamic_arena_alive_after_the_first_owner_pops() {
        let (first, second) = (bork_arena_push(), bork_arena_push());
        let child = unsafe { bork_arena_create_dynamic(first, 0) };
        unsafe {
            bork_arena_retain_weak(child);
            bork_arena_register_strong_root(first, child);
            bork_arena_root_strong_if_dynamic(second, child);
            bork_arena_pop(first);
        }
        assert_eq!(unsafe { bork_arena_state(child) }, ArenaState::Alive);
        unsafe { bork_arena_pop(second) };
        assert_eq!(unsafe { bork_arena_state(child) }, ArenaState::Dead);
        unsafe { bork_arena_release_weak(child) };
    }

    /// `backward_seen` is thread-local and monotonic, so each gate test gets a fresh runtime thread.
    fn fresh_runtime(test: impl FnOnce() + Send + 'static) {
        if let Err(panic) = std::thread::spawn(test).join() {
            std::panic::resume_unwind(panic); // keep the message for `should_panic(expected)`
        }
    }

    /// Stable-boundary check (RFC 0008 §11.1): ledger cardinality equals `strong_count` for every arena and no
    /// mismatch or unmatched release was counted. The teardown check cannot fail a test (no panic from a TLS
    /// destructor), so tests call this explicitly.
    #[cfg(feature = "debug-runtime")]
    fn assert_ledger_clean() {
        crate::arena::verify_live_leases();
        let c = crate::arena::debug::ledger::counters();
        assert_eq!((c.ledger_mismatch, c.unmatched_release, c.live_mismatch, c.invariant_aborts), (0, 0, 0, 0), "{c:?}");
    }

    // The extern "C" wrappers abort on panic, so the assertion tests call `attribute_lease` directly.
    use crate::arena::{attribute_lease, LeaseOrigin::{HiddenRoot, StrongRoot}};

    #[test]
    fn root_strong_if_dynamic_ignores_a_self_root() {
        // Same-arena object copies need no lease, so L0 must not reject them (codegen `root_object_arena`).
        let owner = bork_arena_push();
        let child = unsafe { bork_arena_create_dynamic(owner, 1) };
        unsafe {
            bork_arena_retain_weak(child);
            bork_arena_register_strong_root(owner, child);
            bork_arena_root_strong_if_dynamic(child, child);
            bork_arena_pop(owner);
        }
        assert_eq!(unsafe { bork_arena_state(child) }, ArenaState::Dead);
        unsafe { bork_arena_release_weak(child) };
    }

    #[test]
    #[should_panic(expected = "L0")]
    fn dynamic_owner_self_lease_asserts() {
        let child = unsafe { bork_arena_create_dynamic(bork_arena_push(), 1) };
        attribute_lease(child, child, StrongRoot);
    }

    #[cfg(feature = "debug-runtime")]
    mod ledger {
        use super::*;
        use crate::arena::debug::ledger::{check_enum, counters, forge, forget, outstanding, transfer, Kind};
        use crate::arena::{retain_strong_internal, verify_live_leases};

        fn dynamic() -> *mut c_void {
            unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) }
        }

        fn alloc_object(arena: *mut c_void) -> *mut c_void {
            unsafe { bork_arena_alloc(arena, 8, 8) }
        }

        use super::assert_ledger_clean as assert_clean;

        #[test]
        fn every_acquisition_path_is_ledgered_and_fully_released() {
            fresh_runtime(|| {
                let older = dynamic();
                let target = dynamic();
                let newer = dynamic();
                let lexical = bork_arena_push();
                let object = alloc_object(target);
                assert_eq!(outstanding(), 3); // three initial counts
                unsafe {
                    bork_arena_register_strong_root(older, target); // initial count of `target` moves to `older`
                    bork_arena_root_strong_if_dynamic(newer, target); // hidden backward
                    bork_arena_root_strong_if_dynamic(lexical, target); // external
                }
                assert_clean();
                let c = counters();
                assert_eq!((c.ordered, c.hidden_backward, c.external), (1, 1, 1));
                // Strong Ref from an older source, a clone and an observation.
                let mut strong = unsafe { bork_ref_create(older, target, object) };
                assert_eq!(strong.kind, RefKind::Strong);
                let mut clone = unsafe { bork_ref_clone_same_owner(strong) };
                let observation = unsafe { bork_ref_observe(strong) };
                assert_clean();
                assert_eq!(counters().pins, 1);
                unsafe {
                    bork_ref_release_observation(observation);
                    bork_ref_drop(&mut clone);
                    bork_ref_drop(&mut strong);
                }
                assert_clean();
                unsafe {
                    bork_arena_pop(lexical); // releases its hidden lease
                    bork_arena_release_strong(newer);
                    bork_arena_release_strong(older); // drops the StrongRoot lease on `target`
                }
                assert_clean();
                assert_eq!(outstanding(), 0, "complete cleanup leaves no ledger entry");
            });
        }

        #[test]
        fn weak_upgrade_observation_and_rehome_pins_are_ledgered() {
            fresh_runtime(|| {
                let older = dynamic();
                let target = dynamic();
                let newer = dynamic();
                let object = alloc_object(target);
                let weak = unsafe { bork_ref_create(newer, target, object) };
                assert_eq!(weak.kind, RefKind::Weak);
                let observation = unsafe { bork_ref_observe(weak) }; // upgrade pin
                let mut rehomed = unsafe { bork_ref_rehome(older, weak) }; // temp pin + Strong
                assert_clean();
                unsafe {
                    bork_ref_release_observation(observation);
                    bork_ref_drop(&mut rehomed);
                    bork_ref_drop_value(weak);
                    bork_arena_release_strong(target);
                    bork_arena_release_strong(newer);
                    bork_arena_release_strong(older);
                }
                assert_clean();
                assert_eq!(outstanding(), 0);
            });
        }

        /// #468 D1: the same on an expired Weak, with the ledger: the clone is not a ledgered strong/back lease, and nothing
        /// is outstanding after its release.
        #[test]
        fn cloning_an_expired_weak_leaves_the_ledger_clean() {
            fresh_runtime(|| {
                let target = dynamic();
                let newer = dynamic();
                let object = alloc_object(target);
                let weak = unsafe { bork_ref_create(newer, target, object) };
                assert_eq!(weak.kind, RefKind::Weak);
                unsafe { bork_arena_release_strong(target) };
                assert_eq!(unsafe { bork_arena_state(target) }, ArenaState::Dead);
                assert!(unsafe { bork_ref_observe(weak) }.object.is_null());
                let copy = unsafe { bork_ref_clone_same_owner(weak) };
                assert_eq!(copy.kind, RefKind::Weak);
                assert_clean();
                unsafe {
                    bork_ref_drop_value(copy);
                    bork_ref_drop_value(weak);
                    bork_arena_release_strong(newer);
                }
                assert_clean();
                assert_eq!(outstanding(), 0);
            });
        }

        #[test]
        fn duplicate_edges_are_separate_leases() {
            fresh_runtime(|| {
                let (a, b) = (dynamic(), dynamic());
                unsafe {
                    bork_arena_root_strong_if_dynamic(a, b);
                    bork_arena_root_strong_if_dynamic(a, b);
                }
                assert_clean();
                assert_eq!(counters().ordered, 2);
                check_enum(a.addr(), vec![b.addr(), b.addr()]);
                unsafe {
                    bork_arena_release_strong(a); // runs both drops
                    bork_arena_release_strong(b);
                }
                assert_clean();
                assert_eq!(outstanding(), 0);
            });
        }

        #[test]
        fn ownership_transfer_changes_the_enum_owner() {
            fresh_runtime(|| {
                let (a, b, c) = (dynamic(), dynamic(), dynamic());
                unsafe { bork_arena_root_strong_if_dynamic(a, c) };
                transfer(a.addr(), b.addr());
                check_enum(b.addr(), vec![c.addr()]); // the lease now belongs to b
                let moved_away = std::panic::catch_unwind(|| check_enum(a.addr(), vec![c.addr()]));
                assert!(moved_away.is_err(), "Enum(a) still lists the lease the ledger moved to b");
            });
        }

        #[test]
        #[should_panic(expected = "TE+")]
        fn enum_lists_a_lease_the_ledger_lacks() {
            fresh_runtime(|| check_enum(dynamic().addr(), vec![dynamic().addr()]));
        }

        #[test]
        #[should_panic(expected = "TE+")]
        fn ledger_holds_a_lease_enum_lacks() {
            fresh_runtime(|| {
                let (a, b) = (dynamic(), dynamic());
                forge(Kind::Root, Some(a.addr()), b.addr());
                check_enum(a.addr(), vec![]);
            });
        }

        #[test]
        #[should_panic(expected = "ledger holds 2 leases, strong_count is 1")]
        fn extra_ledger_entry_is_detected_by_cardinality() {
            fresh_runtime(|| {
                let a = dynamic();
                forge(Kind::Handle, None, a.addr());
                verify_live_leases();
            });
        }

        #[test]
        #[should_panic(expected = "ledger holds 0 leases, strong_count is 1")]
        fn missing_ledger_entry_is_detected_by_cardinality() {
            fresh_runtime(|| {
                let a = dynamic();
                forget(a.addr());
                verify_live_leases();
            });
        }

        #[test]
        #[should_panic(expected = "ledger holds 1 leases, strong_count is 2")]
        fn incorrect_rc_is_detected() {
            fresh_runtime(|| {
                let a = dynamic();
                retain_strong_internal(a); // a count without a lease
                verify_live_leases();
            });
        }

        #[test]
        fn raw_release_does_not_consume_a_handle_or_root_lease() {
            fresh_runtime(|| {
                let (older, target) = (dynamic(), dynamic());
                let object = alloc_object(target);
                let handle = unsafe { bork_ref_create(older, target, object) };
                unsafe { bork_arena_release_strong(target) }; // the creator's initial count
                assert_clean();
                // `target` now holds only the Handle lease: a second raw release is a protocol violation.
                unsafe { bork_arena_retain_weak(target) };
                assert_eq!(counters().unmatched_release, 0);
                crate::arena::debug::ledger::release_raw(target.addr());
                assert_eq!(counters().unmatched_release, 1);
                let _ = handle;
            });
        }

        #[test]
        fn raw_upgrade_is_ledgered_and_released_by_the_raw_caller() {
            fresh_runtime(|| {
                let a = dynamic();
                unsafe { bork_arena_retain_weak(a) };
                assert!(unsafe { bork_arena_weak_upgrade(a) });
                assert_clean();
                unsafe { bork_arena_release_strong(a) };
                assert_clean();
                unsafe { bork_arena_release_strong(a) };
                unsafe { bork_arena_release_weak(a) };
                assert_eq!(outstanding(), 0);
                assert_eq!(counters().unmatched_release, 0);
            });
        }

        #[test]
        fn release_without_a_lease_is_counted() {
            fresh_runtime(|| {
                let a = dynamic();
                forget(a.addr());
                unsafe { bork_arena_release_strong(a) };
                assert_eq!(counters().unmatched_release, 1);
            });
        }
    }

    #[test]
    fn newer_lexical_owner_of_an_older_free_arena_is_external_not_backward() {
        fresh_runtime(|| {
            let free = unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) };
            let newer = bork_arena_push();
            unsafe { bork_arena_register_strong_root(newer, free) };
            unsafe { bork_arena_root_strong_if_dynamic(newer, free) };
            assert!(!backward_seen());
        });
    }

    #[test]
    fn hidden_backward_lease_from_a_dynamic_owner_to_a_free_arena_sets_backward_seen() {
        fresh_runtime(|| {
            let older = unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) };
            let newer = unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) };
            assert!(!backward_seen());
            unsafe { bork_arena_root_strong_if_dynamic(older, newer) }; // forward: ordered
            assert!(!backward_seen());
            unsafe { bork_arena_root_strong_if_dynamic(newer, older) };
            assert!(backward_seen());
            let third = bork_arena_push();
            unsafe { bork_arena_root_strong_if_dynamic(third, older) }; // later forward-only leases never clear it
            assert!(backward_seen());
        });
    }

    #[test]
    #[should_panic(expected = "I1")]
    fn register_strong_root_from_a_newer_dynamic_owner_violates_i1() {
        let older = unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) };
        let newer = unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) };
        attribute_lease(newer, older, StrongRoot);
    }

    #[test]
    #[should_panic(expected = "I5'")]
    fn hidden_backward_lease_to_a_scoped_arena_violates_i5() {
        let parent = bork_arena_push();
        let older = unsafe { bork_arena_create_dynamic(parent, 1) };
        let newer = unsafe { bork_arena_create_dynamic(parent, 1) };
        attribute_lease(newer, older, HiddenRoot);
    }

    #[test]
    fn lexical_descendant_with_a_newer_id_may_root_a_scoped_arena() {
        fresh_runtime(|| {
            let parent = bork_arena_push();
            let sibling = unsafe { bork_arena_create_dynamic(parent, 1) }; // older scoped dynamic owner, same scope
            let scoped = unsafe { bork_arena_create_dynamic(parent, 1) };
            let inner = unsafe { bork_arena_push_child(parent) }; // newer lexical descendant
            unsafe {
                bork_arena_register_strong_root(inner, scoped);
                bork_arena_register_strong_root(sibling, scoped);
            }
            assert!(!backward_seen());
        });
    }

    #[test]
    #[should_panic(expected = "Conf")]
    fn older_lexical_outsider_of_a_scoped_arena_violates_conf() {
        let (outsider, parent) = (bork_arena_push(), bork_arena_push());
        let scoped = unsafe { bork_arena_create_dynamic(parent, 1) };
        attribute_lease(outsider, scoped, StrongRoot);
    }

    #[test]
    #[should_panic(expected = "Conf")]
    fn newer_lexical_outsider_of_a_scoped_arena_violates_conf() {
        let parent = bork_arena_push();
        let scoped = unsafe { bork_arena_create_dynamic(parent, 1) };
        attribute_lease(bork_arena_push(), scoped, StrongRoot);
    }

    #[test]
    #[should_panic(expected = "Conf")]
    fn free_dynamic_owner_of_a_scoped_arena_violates_conf() {
        let free = unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) };
        let scoped = unsafe { bork_arena_create_dynamic(bork_arena_push(), 1) };
        attribute_lease(free, scoped, StrongRoot); // ordered (free < scoped), so only Conf can object
    }

    #[test]
    #[should_panic(expected = "Conf")]
    fn external_root_of_a_scoped_arena_violates_conf() {
        let scoped = unsafe { bork_arena_create_dynamic(bork_arena_push(), 1) };
        attribute_lease(bork_arena_root(), scoped, StrongRoot);
    }

    #[test]
    fn root_strong_if_dynamic_ignores_a_lexical_arena() {
        let (owner, lexical) = (bork_arena_push(), bork_arena_push());
        unsafe {
            bork_arena_root_strong_if_dynamic(owner, lexical);
            bork_arena_pop(owner);
        }
        assert_eq!(unsafe { bork_arena_state(lexical) }, ArenaState::Alive);
        unsafe { bork_arena_pop(lexical) };
    }

    #[test]
    fn scoped_child_registered_root_drops_before_parent_reset() {
        let parent = bork_arena_push();
        let child = unsafe { bork_arena_create_dynamic(parent, 1) };
        unsafe {
            bork_arena_retain_weak(child);
            bork_arena_register_strong_root(parent, child);
        }
        let replacement = unsafe { bork_arena_reset(parent) };
        assert_eq!(unsafe { bork_arena_state(child) }, ArenaState::Dead);
        unsafe {
            bork_arena_release_weak(child);
            bork_arena_pop(replacement);
        }
    }

    #[test]
    fn sibling_edges_follow_creation_order_and_drop_with_roots() {
        let root = bork_arena_root();
        let mut arenas = Vec::new();
        for _ in 0..6 {
            arenas.push(unsafe { bork_arena_create_dynamic(root, 0) });
        }
        for arena in &arenas {
            unsafe { bork_arena_retain_weak(*arena) };
        }
        for i in 0..arenas.len() {
            for j in 0..arenas.len() {
                let kind = unsafe { bork_arena_classify(arenas[i], arenas[j]) };
                let expected = if i == j {
                    RefKind::Arena
                } else if i < j {
                    RefKind::Strong
                } else {
                    RefKind::Weak
                };
                assert_eq!(kind, expected);
            }
        }
        for arena in &arenas {
            let object = unsafe { bork_arena_alloc(*arena, 8, 8) };
            let handle = unsafe { bork_ref_create(*arena, *arena, object) };
            assert_eq!(handle.kind, RefKind::Arena);
            unsafe { bork_ref_drop_value(handle) };
        }
        for arena in arenas {
            unsafe { bork_arena_release_strong(arena) };
            assert_eq!(unsafe { bork_arena_state(arena) }, ArenaState::Dead);
            unsafe { bork_arena_release_weak(arena) };
        }
    }
    /// Runs `f` on a fresh thread (fresh runtime) with a stack too small for recursion.
    fn on_small_stack(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn long_strong_root_chain_destroys_without_deep_recursion() {
        on_small_stack(|| {
            const N: usize = 5_000;
            let root = bork_arena_root();
            let base = control_count();
            let arenas: Vec<usize> = (0..N)
                .map(|_| unsafe { bork_arena_create_dynamic(root, 0) } as usize)
                .collect();
            for pair in arenas.windows(2) {
                unsafe {
                    bork_arena_register_strong_root(pair[0] as *mut c_void, pair[1] as *mut c_void)
                };
            }
            unsafe { bork_arena_release_strong(arenas[0] as *mut c_void) };
            assert_eq!(control_count(), base);
        });
    }

    #[test]
    fn long_dead_parent_chain_frees_without_deep_recursion() {
        on_small_stack(|| {
            const N: usize = 5_000;
            let base = control_count();
            let mut arenas = vec![unsafe { bork_arena_push_child(std::ptr::null_mut()) }];
            for _ in 1..N {
                arenas.push(unsafe { bork_arena_push_child(*arenas.last().unwrap()) });
            }
            // Parents die first but stay pinned by their children's weak leases.
            for a in &arenas {
                unsafe { bork_arena_pop(*a) };
            }
            assert_eq!(control_count(), base);
        });
    }
}
