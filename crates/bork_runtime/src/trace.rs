//! The one enumeration of counted leases per registry entry (RFC 0008 §7.1). The TE+ check (`debug-runtime`) and
//! the collector (§9.3) both read it, so they can never disagree on what an entry owns.
//!
//! Counted internal leases are `Strong`/`Back` handle slots and `StrongRoot` entries, each reported once with its
//! multiplicity preserved (no dedup). `Weak`, `Arena`, `Borrow` and `None` handles are not counted. Observations and
//! in-flight temporaries are external roots, not edges, so `Observation` enumerates nothing.

use std::ffi::c_void;

use crate::arena::{DropEntry, GlueKind};
use crate::refs::{counted_edge, BufHeader, RefHandle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lease {
    /// A counted handle stored in `slot`, pointing at arena `target`.
    Handle { slot: usize, target: usize },
    /// A `StrongRoot` registration pinning arena `target`.
    Root { target: usize },
}

/// Calls `f` once per counted lease of `entry`. Plain slots and buffers are visited in place, with no intermediate
/// copy; only generated `Enum` trace glue writes into `scratch` (its ABI is a `Vec` sink), which callers reuse across
/// entries so enumeration allocates nothing per entry.
///
/// Returns the number of slots it looked at itself, empty and uncounted (`Weak`, `None`) ones included: that is the
/// scan cost, which `Lease` callbacks alone do not show (a large empty buffer emits nothing). `Enum` glue is generated
/// code that inspects its own fields and reports counted ones only, so its scan is not in the return value: callers
/// account `Enum` entries separately (changing the glue ABI to report visits is not justified for a statistic).
///
/// # Safety
/// `entry.value` is the registered, initialized value of an entry of `entry.kind`.
pub(crate) unsafe fn for_each_lease(entry: &DropEntry, scratch: &mut Vec<(usize, usize)>, f: &mut dyn FnMut(Lease)) -> usize {
    let visited = std::cell::Cell::new(0usize);
    let mut slot = |slot: *const RefHandle| {
        visited.set(visited.get() + 1);
        // SAFETY: every visited slot is an initialized (possibly `None`) handle.
        if let Some((slot, target)) = unsafe { counted_edge(slot) } {
            f(Lease::Handle { slot, target });
        }
    };
    // SAFETY: Guaranteed by the caller.
    unsafe {
        match entry.kind {
            GlueKind::StrongRoot => {
                visited.set(visited.get() + 1);
                f(Lease::Root { target: entry.value.addr() })
            }
            GlueKind::RefSlot => slot(entry.value.cast()),
            GlueKind::BufRefs => {
                let header = &*entry.value.cast::<BufHeader>();
                for index in 0..header.cap {
                    slot(header.ptr.add(index));
                }
            }
            GlueKind::Enum => {
                scratch.clear();
                (entry.trace.expect("Enum entry has trace glue"))(entry.value, std::ptr::from_mut(scratch).cast::<c_void>());
                for &(slot, target) in scratch.iter() {
                    f(Lease::Handle { slot, target });
                }
            }
            // `VecRefs`/`Closure` are reserved and never registered (see `GlueKind`).
            GlueKind::Opaque | GlueKind::Observation | GlueKind::VecRefs | GlueKind::Closure => {}
        }
    }
    visited.get()
}

/// What `for_each_lease` would do with `entry`, known without doing it: the slots it would look at, at least 1 for the entry itself. `None`
/// for `Enum`: generated glue has no price and cannot be stopped.
///
/// # Safety
/// As `for_each_lease`.
pub(crate) unsafe fn scan_cost(entry: &DropEntry) -> Option<usize> {
    match entry.kind {
        // SAFETY: Guaranteed by the caller.
        GlueKind::BufRefs => Some(unsafe { (*entry.value.cast::<BufHeader>()).cap }.max(1)),
        GlueKind::Enum => None,
        GlueKind::StrongRoot | GlueKind::RefSlot | GlueKind::Opaque | GlueKind::Observation | GlueKind::VecRefs | GlueKind::Closure => Some(1),
    }
}

/// The slot at address `at`, if `for_each_lease` would look at it itself: `at` is the slot of a `RefSlot`, or one below `cap` of a `BufRefs`.
/// `Enum` glue is not asked, and the other kinds have no slots. Reads at most the buffer's header.
///
/// # Safety
/// As `for_each_lease`. The result points at an initialized handle.
pub(crate) unsafe fn covered_slot(entry: &DropEntry, at: usize) -> Option<*const RefHandle> {
    match entry.kind {
        GlueKind::RefSlot => (entry.value.addr() == at).then_some(entry.value.cast_const().cast()),
        GlueKind::BufRefs => {
            // SAFETY: Guaranteed by the caller.
            let header = unsafe { &*entry.value.cast::<BufHeader>() };
            let offset = at.checked_sub(header.ptr.addr())?;
            let index = offset / std::mem::size_of::<RefHandle>();
            // SAFETY: `index` is below `cap`, inside the buffer.
            (offset % std::mem::size_of::<RefHandle>() == 0 && index < header.cap).then(|| unsafe { header.ptr.add(index).cast_const() })
        }
        GlueKind::StrongRoot | GlueKind::Enum | GlueKind::Opaque | GlueKind::Observation | GlueKind::VecRefs | GlueKind::Closure => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::RefKind;
    use crate::refs::bork_trace_ref;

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

    #[test]
    fn the_cost_of_an_entry_covers_what_the_trace_visits() {
        let slots = [RefHandle::none(), handle(RefKind::Weak, 0x20), handle(RefKind::Strong, 0x10)];
        for cap in 0..=slots.len() {
            let mut header = BufHeader { ptr: slots.as_ptr().cast_mut(), cap };
            let e = entry(GlueKind::BufRefs, std::ptr::from_mut(&mut header).cast());
            // SAFETY: the header describes the live `slots`.
            let (cost, visited) = unsafe { (scan_cost(&e), for_each_lease(&e, &mut Vec::new(), &mut |_| {})) };
            assert_eq!((cost, visited), (Some(cap.max(1)), cap));
        }
        for kind in [GlueKind::RefSlot, GlueKind::StrongRoot, GlueKind::Opaque, GlueKind::Observation] {
            // SAFETY: the slot is a live handle; the other kinds do not read the value.
            let (cost, visited) = unsafe { (scan_cost(&entry(kind, slot_ptr(&slots[2]))), for_each_lease(&entry(kind, slot_ptr(&slots[2])), &mut Vec::new(), &mut |_| {})) };
            assert!(visited <= cost.unwrap() && cost == Some(1), "{kind:?}");
        }
        // SAFETY: an enum is not looked into.
        assert_eq!(unsafe { scan_cost(&entry(GlueKind::Enum, 0x70 as *mut c_void)) }, None);
    }

    /// `covered_slot` and the trace must agree on what an entry's slots are.
    #[test]
    fn a_slot_is_covered_exactly_if_the_trace_visits_it() {
        let slots: [RefHandle; 4] = std::array::from_fn(|i| handle(RefKind::Strong, 0x10 * (i + 1)));
        let base = slots.as_ptr().addr();
        for cap in 0..=3 {
            let mut header = BufHeader { ptr: slots.as_ptr().cast_mut(), cap };
            let one = slot_ptr(&slots[1]);
            for e in [entry(GlueKind::BufRefs, std::ptr::from_mut(&mut header).cast()), entry(GlueKind::RefSlot, one)] {
                let visited: Vec<usize> = leases(&e).iter().map(|l| if let Lease::Handle { slot, .. } = l { *slot } else { unreachable!() }).collect();
                for at in (base.saturating_sub(8)..base + 4 * std::mem::size_of::<RefHandle>()).chain([0, usize::MAX]) {
                    // SAFETY: the entries are built over live stack values.
                    let found = unsafe { covered_slot(&e, at) };
                    assert_eq!(found.map(|p| p.addr()), visited.contains(&at).then_some(at), "cap={cap} {:?}", e.kind);
                }
            }
        }
        for kind in [GlueKind::StrongRoot, GlueKind::Enum, GlueKind::Opaque, GlueKind::Observation] {
            // SAFETY: these kinds are not read.
            assert_eq!(unsafe { covered_slot(&entry(kind, 0x70 as *mut c_void), 0x70) }, None, "{kind:?}");
        }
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

    #[test]
    fn a_large_buffer_is_enumerated_in_place_and_scratch_is_reused() {
        let slots: Vec<RefHandle> = (0..1 << 20).map(|i| handle(if i % 2 == 0 { RefKind::Strong } else { RefKind::Weak }, 0x10)).collect();
        let mut header = crate::refs::BufHeader { ptr: slots.as_ptr().cast_mut(), cap: slots.len() };
        let (mut count, mut scratch) = (0usize, Vec::new());
        // SAFETY: the header describes the live `slots` vector.
        unsafe { for_each_lease(&entry(GlueKind::BufRefs, std::ptr::from_mut(&mut header).cast()), &mut scratch, &mut |_| count += 1) };
        assert_eq!(count, 1 << 19);
        assert_eq!(scratch.capacity(), 0, "a buffer must not be copied through the scratch sink");

        // The same scratch serves consecutive Enum entries; each sees only its own leases.
        let (a, b) = (EnumObject::new(1, 0x31, 0x32), EnumObject::new(2, 0x33, 0x34));
        let first = leases_with(&entry_with_trace(&a), &mut scratch);
        let second = leases_with(&entry_with_trace(&b), &mut scratch);
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 2);
        assert!(scratch.capacity() > 0);
    }

    fn leases_with(entry: &DropEntry, scratch: &mut Vec<(usize, usize)>) -> Vec<Lease> {
        let mut out = Vec::new();
        // SAFETY: the tests build entries over live values.
        unsafe { for_each_lease(entry, scratch, &mut |l| out.push(l)) };
        out
    }

    /// An enum object: tag 0 holds nothing live, 1 holds `a`, 2 holds `a` and `b`. Inactive slots are filled on purpose.
    #[repr(C)]
    struct EnumObject {
        tag: u32,
        a: RefHandle,
        b: RefHandle,
    }

    impl EnumObject {
        fn new(tag: u32, a: usize, b: usize) -> Self {
            Self { tag, a: handle(RefKind::Strong, a), b: handle(RefKind::Back, b) }
        }
    }

    unsafe extern "C" fn trace_enum(object: *mut c_void, sink: *mut c_void) {
        let o = object.cast::<EnumObject>();
        // SAFETY: the registry passes the registered object and a `Vec` sink.
        unsafe {
            if (*o).tag >= 1 {
                bork_trace_ref(sink, &raw const (*o).a);
            }
            if (*o).tag == 2 {
                bork_trace_ref(sink, &raw const (*o).b);
            }
        }
    }

    fn entry_with_trace(o: &EnumObject) -> DropEntry {
        DropEntry { value: std::ptr::from_ref(o).cast_mut().cast(), drop_fn: noop, kind: GlueKind::Enum, trace: Some(trace_enum) }
    }

    /// Synthetic fixture, outside the runtime registry: both slots are populated (counted handles) for every tag, so a
    /// trace glue that visits an inactive slot reports an extra lease. Tag 0 enumerates nothing, tag 1 only `a`, tag 2
    /// `a` then `b`.
    #[test]
    fn enum_trace_glue_enumerates_exactly_the_active_slots_of_each_tag() {
        let mut scratch = Vec::new();
        for (tag, expect_a, expect_b) in [(0u32, false, false), (1, true, false), (2, true, true)] {
            let o = EnumObject::new(tag, 0x41, 0x42);
            let found = leases_with(&entry_with_trace(&o), &mut scratch);
            let mut expected = Vec::new();
            if expect_a {
                expected.push(Lease::Handle { slot: (&raw const o.a).addr(), target: 0x41 });
            }
            if expect_b {
                expected.push(Lease::Handle { slot: (&raw const o.b).addr(), target: 0x42 });
            }
            assert_eq!(found, expected, "tag {tag}");
        }
    }

    unsafe extern "C" fn drop_enum(object: *mut c_void) {
        let o = object.cast::<EnumObject>();
        // SAFETY: the registry passes the registered object; dropping a `None` slot is a no-op.
        unsafe {
            crate::refs::bork_ref_drop(&raw mut (*o).a);
            crate::refs::bork_ref_drop(&raw mut (*o).b);
        }
    }

    /// Production path (no `debug-runtime` needed): Enum objects registered through `bork_arena_register_glue` and read
    /// back from the real drop registry. A registration that loses the trace pointer fails here, not in the collector.
    /// The handles are real: created and stored through the runtime protocol (so the ledger, when compiled in, holds
    /// matching leases) and released by destroying the owner at the end.
    #[test]
    fn enums_registered_through_the_abi_are_enumerated_from_the_real_registry() {
        use crate::arena::{
            bork_arena_alloc, bork_arena_create_dynamic, bork_arena_register_glue, bork_arena_release_strong, registered_leases,
            registered_trace_fns,
        };
        use crate::refs::{bork_ref_create, bork_ref_store_take};
        std::thread::spawn(|| {
            // SAFETY: `owner` is created before `target` (a counted lease needs id(owner) < id(target), RFC 0008 I1); the
            // objects live in `owner`'s payload until it is destroyed at the end.
            unsafe {
                let owner = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
                let target = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
                let payload = bork_arena_alloc(target, 8, 8);
                let mut objects = Vec::new();
                for tag in [0u32, 1, 2] {
                    let o = bork_arena_alloc(owner, std::mem::size_of::<EnumObject>(), 8).cast::<EnumObject>();
                    std::ptr::write_bytes(o.cast::<u8>(), 0, std::mem::size_of::<EnumObject>());
                    (*o).tag = tag;
                    // Tag 0 (inactive variant) keeps zeroed `None` slots; tag 1 holds `a`; tag 2 holds `a` and `b`.
                    if tag >= 1 {
                        bork_ref_store_take(&raw mut (*o).a, owner, bork_ref_create(owner, target, payload));
                    }
                    if tag == 2 {
                        bork_ref_store_take(&raw mut (*o).b, owner, bork_ref_create(owner, target, payload));
                    }
                    bork_arena_register_glue(owner, o.cast(), GlueKind::Enum as u32, Some(drop_enum), Some(trace_enum));
                    objects.push(o);
                }
                let (o1, o2) = (objects[1], objects[2]);
                let found = registered_leases(owner);
                assert_eq!(found.len(), 3, "three counted edges to one target stay three: {found:?}");
                let slots = [(&raw const (*o1).a).addr(), (&raw const (*o2).a).addr(), (&raw const (*o2).b).addr()];
                for (lease, slot) in found.iter().zip(slots) {
                    assert_eq!(*lease, Lease::Handle { slot, target: target.addr() }, "exact slot and target identity");
                }
                // The ledger (when compiled in) holds the same three leases: TE+ is fatal here, not a teardown counter.
                #[cfg(feature = "debug-runtime")]
                crate::arena::verify_trace_all();
                let fns = registered_trace_fns(owner);
                assert_eq!(fns.len(), 3);
                assert!(fns.iter().all(|f| f.map(|f| f as *const () as usize) == Some(trace_enum as *const () as usize)), "registration must keep the trace pointer");
                // Valid cleanup: destroying the owner runs the drops, which release the three leases; then the target.
                bork_arena_release_strong(owner);
                bork_arena_release_strong(target);
                #[cfg(feature = "debug-runtime")]
                {
                    let c = crate::arena::debug::ledger::counters();
                    assert_eq!((c.ledger_mismatch, c.unmatched_release), (0, 0), "{c:?}");
                }
            }
        })
        .join()
        .unwrap();
    }
}
