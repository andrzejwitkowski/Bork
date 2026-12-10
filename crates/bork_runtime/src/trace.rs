//! The one enumeration of counted leases per registry entry (RFC 0008 §7.1). The TE+ check (`debug-runtime`) and
//! the collector (§9.3) both read it, so they can never disagree on what an entry owns.
//!
//! Counted internal leases are `Strong`/`Back` handle slots and `StrongRoot` entries, each reported once with its
//! multiplicity preserved (no dedup). `Weak`, `Arena`, `Borrow` and `None` handles are not counted. Observations and
//! in-flight temporaries are external roots, not edges, so `Observation` enumerates nothing.

use std::ffi::c_void;

use crate::arena::{DropEntry, GlueKind};
use crate::refs::{bork_trace_ref, BufHeader};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lease {
    /// A counted handle stored in `slot`, pointing at arena `target`.
    Handle { slot: usize, target: usize },
    /// A `StrongRoot` registration pinning arena `target`.
    Root { target: usize },
}

/// Calls `f` once per counted lease of `entry`. `scratch` is the sink for trace glue; callers reuse it across
/// entries so enumeration allocates nothing per entry.
///
/// # Safety
/// `entry.value` is the registered, initialized value of an entry of `entry.kind`.
pub(crate) unsafe fn for_each_lease(entry: &DropEntry, scratch: &mut Vec<(usize, usize)>, f: &mut dyn FnMut(Lease)) {
    scratch.clear();
    let sink = std::ptr::from_mut(scratch).cast::<c_void>();
    // SAFETY: Guaranteed by the caller.
    unsafe {
        match entry.kind {
            GlueKind::StrongRoot => f(Lease::Root { target: entry.value.addr() }),
            GlueKind::RefSlot => bork_trace_ref(sink, entry.value.cast()),
            GlueKind::BufRefs => {
                let header = &*entry.value.cast::<BufHeader>();
                for index in 0..header.cap {
                    bork_trace_ref(sink, header.ptr.add(index));
                }
            }
            GlueKind::Enum => (entry.trace.expect("Enum entry has trace glue"))(entry.value, sink),
            // `VecRefs`/`Closure` are reserved and never registered (see `GlueKind`).
            GlueKind::Opaque | GlueKind::Observation | GlueKind::VecRefs | GlueKind::Closure => {}
        }
    }
    for &(slot, target) in scratch.iter() {
        f(Lease::Handle { slot, target });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refs::RefHandle;
    use crate::arena::RefKind;

    unsafe extern "C" fn noop(_: *mut c_void) {}

    fn entry(kind: GlueKind, value: *mut c_void) -> DropEntry {
        DropEntry { value, drop_fn: noop, kind, trace: None }
    }

    fn handle(kind: RefKind, target: usize) -> RefHandle {
        RefHandle { control: target as *mut c_void, object: std::ptr::null_mut(), kind }
    }

    fn leases(entry: &DropEntry) -> Vec<Lease> {
        let (mut out, mut scratch) = (Vec::new(), Vec::new());
        // SAFETY: the tests build entries over live stack values.
        unsafe { for_each_lease(entry, &mut scratch, &mut |l| out.push(l)) };
        out
    }

    #[test]
    fn counted_handles_are_enumerated_with_multiplicity_and_the_rest_is_skipped() {
        let slots = [
            handle(RefKind::Strong, 0x10),
            handle(RefKind::Back, 0x10),
            handle(RefKind::Strong, 0x10),
            handle(RefKind::Weak, 0x20),
            handle(RefKind::Arena, 0x30),
            handle(RefKind::Borrow, 0x40),
            RefHandle::none(),
        ];
        let mut header = crate::refs::BufHeader { ptr: slots.as_ptr().cast_mut(), cap: slots.len() };
        let found = leases(&entry(GlueKind::BufRefs, std::ptr::from_mut(&mut header).cast()));
        // Three counted leases to the same target stay three: no dedup (TE+ compares multisets).
        assert_eq!(found.len(), 3);
        assert!(found.iter().all(|l| matches!(l, Lease::Handle { target: 0x10, .. })));
        // The slot is reported, so a collector can tell edges apart.
        assert!(matches!(found[1], Lease::Handle { slot, .. } if slot == slots[1..].as_ptr().addr()));
    }

    #[test]
    fn a_single_slot_entry_and_a_strong_root_are_one_lease_each() {
        let slot = handle(RefKind::Strong, 0x50);
        assert_eq!(leases(&entry(GlueKind::RefSlot, slot_ptr(&slot))), vec![Lease::Handle { slot: (&raw const slot).addr(), target: 0x50 }]);
        assert_eq!(leases(&entry(GlueKind::StrongRoot, 0x60 as *mut c_void)), vec![Lease::Root { target: 0x60 }]);
    }

    fn slot_ptr(slot: &RefHandle) -> *mut c_void {
        std::ptr::from_ref(slot).cast_mut().cast()
    }

    #[test]
    fn opaque_observation_and_reserved_kinds_enumerate_nothing() {
        let dummy = 0x70 as *mut c_void;
        for kind in [GlueKind::Opaque, GlueKind::Observation, GlueKind::VecRefs, GlueKind::Closure] {
            assert!(leases(&entry(kind, dummy)).is_empty(), "{kind:?}");
        }
    }

    #[test]
    fn reserved_kinds_are_not_accepted_by_the_registration_abi() {
        for raw in [GlueKind::VecRefs as u32, GlueKind::Closure as u32] {
            assert!(std::panic::catch_unwind(|| crate::arena::generic_glue_kind(raw)).is_err());
        }
    }

    #[test]
    fn drop_entry_is_four_words_in_every_build() {
        assert_eq!(std::mem::size_of::<DropEntry>(), 4 * std::mem::size_of::<usize>());
    }

    /// Registration cost with `kind`/`trace` stored in release too:
    /// `cargo test --release -p bork_runtime registration_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn registration_cost() {
        use crate::arena::{bork_arena_create_dynamic, bork_arena_register_drop};
        let start = std::time::Instant::now();
        for _ in 0..20 {
            // SAFETY: a fresh dynamic arena per round; the registered values are never dereferenced.
            let arena = unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) };
            for i in 1..=100_000usize {
                unsafe { bork_arena_register_drop(arena, (i * 8) as *mut c_void, Some(noop)) };
            }
        }
        println!("registration: {:?} for 2M entries", start.elapsed());
    }
}
