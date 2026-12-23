use std::ffi::c_void;
use std::ptr;

use super::arena::epoch;
use super::arena::{
    is_dynamic_arena,
    attribute_lease, classify_with, register_glue, release_lease, release_strong_internal, retain_lease, release_weak_internal, validate_adaptive_target,
    retain_strong_internal, retain_weak_internal, retain_weak_target_internal, state_of,
    weak_upgrade_internal, ArenaState, GlueKind, LeaseOrigin, RefKind,
};

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefHandle {
    /// Opaque arena ID token. The runtime never dereferences this pointer.
    pub control: *mut c_void,
    pub object: *mut c_void,
    pub kind: RefKind,
}

impl RefHandle {
    pub const fn none() -> Self {
        Self {
            control: ptr::null_mut(),
            object: ptr::null_mut(),
            kind: RefKind::None,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefObservation {
    pub object: *mut c_void,
    pub(crate) guard: *mut c_void,
}

impl RefObservation {
    const fn none() -> Self {
        Self {
            object: ptr::null_mut(),
            guard: ptr::null_mut(),
        }
    }
}

#[cfg(feature = "debug-runtime")]
use super::arena::debug::ledger::Kind;

fn create_ref(source: *mut c_void, target: *mut c_void, object: *mut c_void, adaptive: bool) -> RefHandle {
    create_in(source, target, object, adaptive, None).0
}

/// `slot`: where the caller is about to store the handle, a slot of `source`. Also returns whether the handle is a counted
/// lease of an owner in D. An in-flight handle (`None`) is an external lease until something stores or registers it.
// Inlined, like the other steps of a store below: without it the owner flag costs 2-3% there (#501).
#[inline(always)]
fn create_in(source: *mut c_void, target: *mut c_void, object: *mut c_void, adaptive: bool, slot: Option<usize>) -> (RefHandle, bool) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check_handle(target as usize, object as usize);
    assert!(!object.is_null(), "live Ref requires an object pointer");
    assert_eq!(state_of(source), ArenaState::Alive);
    if adaptive {
        validate_adaptive_target(target);
    } else {
        assert_eq!(state_of(target), ArenaState::Alive);
    }
    let kind = classify_with(source, target, adaptive);
    let mut in_d = false;
    match kind {
        RefKind::Strong | RefKind::Back => {
            let origin = if kind == RefKind::Back { LeaseOrigin::Back } else { LeaseOrigin::Strong };
            let (_class, dynamic) = attribute_lease(source, target, origin);
            in_d = dynamic;
            retain_lease(target, slot.filter(|_| in_d).map(|slot| (source.addr(), slot)));
            #[cfg(feature = "debug-runtime")]
            super::arena::debug::ledger::acquire(Kind::Handle, None, target.addr(), Some(_class));
        }
        RefKind::Weak => retain_weak_target_internal(target),
        RefKind::Arena | RefKind::Borrow => {}
        RefKind::None => unreachable!("live arenas never classify as None"),
    }
    (RefHandle { control: target, object, kind }, in_d)
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_create(
    source: *mut c_void,
    target: *mut c_void,
    object: *mut c_void,
) -> RefHandle {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    create_ref(source, target, object, false)
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_create_out(
    output: *mut RefHandle,
    source: *mut c_void,
    target: *mut c_void,
    object: *mut c_void,
) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(output as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!output.is_null(), "Ref output must not be null");
    // SAFETY: The ABI caller provides writable storage for one RefHandle.
    unsafe { ptr::write(output, create_ref(source, target, object, false)) };
}

/// Releases the handle `reference`; `slot` is where it was stored when the caller knows (exact ledger release).
fn drop_ref_value(reference: RefHandle, slot: Option<usize>) {
    drop_stored(reference, slot, false);
}

/// `edge`: the handle was in a slot of an owner in D.
#[inline(always)]
fn drop_stored(reference: RefHandle, slot: Option<usize>, edge: bool) {
    match reference.kind {
        RefKind::Strong | RefKind::Back => {
            #[cfg(feature = "debug-runtime")]
            super::arena::debug::ledger::release_handle(slot, reference.control.addr());
            #[cfg(not(feature = "debug-runtime"))]
            let _ = slot;
            release_lease(reference.control, edge)
        }
        RefKind::Weak => release_weak_internal(reference.control),
        RefKind::None | RefKind::Arena | RefKind::Borrow => {}
    }
}

fn counted(kind: RefKind) -> bool {
    matches!(kind, RefKind::Strong | RefKind::Back)
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_drop(reference: *mut RefHandle) {
    // The slot's owner is unknown here, so any counted release is reported (conservative).
    // SAFETY: Guaranteed by the caller.
    if unsafe { release_slot(reference, false) } {
        epoch::changed(epoch::Hook::MoveDrop);
    }
}

/// Releases what the runtime's own glue (slots, buffers, strong roots) of a destroyed arena holds; `edge`: it was in D. Otherwise there is no epoch
/// event: the leases of an owner outside D are no edges of E.
/// `false` for every other kind, which the caller runs as registered.
///
/// # Safety
/// `value` is the registered, initialized value of an entry of `kind`.
pub(crate) unsafe fn drop_leases(kind: GlueKind, value: *mut c_void, edge: bool) -> bool {
    let drop_one = |slot: *mut RefHandle| {
        // SAFETY: Guaranteed by the caller.
        if unsafe { release_slot(slot, edge) } && edge {
            epoch::changed(epoch::Hook::MoveDrop);
        }
    };
    // SAFETY: Guaranteed by the caller.
    unsafe {
        match kind {
            GlueKind::RefSlot => {
                drop_one(value.cast());
            }
            GlueKind::BufRefs => for_each_buf_slot(value, drop_one),
            GlueKind::StrongRoot => release_lease(value, edge),
            _ => return false,
        }
    }
    true
}

/// Releases the handle in `reference` and leaves `None`; `true` if it was a counted one.
unsafe fn release_slot(reference: *mut RefHandle, edge: bool) -> bool {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(reference as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!reference.is_null(), "Ref drop place must not be null");
    // SAFETY: Caller gives exclusive access to one initialized Ref slot.
    let old = std::mem::replace(unsafe { &mut *reference }, RefHandle::none());
    drop_stored(old, Some(reference.addr()), edge);
    counted(old.kind)
}

fn clone_same_owner(reference: RefHandle) -> RefHandle {
    match reference.kind {
        RefKind::Strong | RefKind::Back => {
            retain_strong_internal(reference.control);
            // A clone has the same owner as its source, but the handle does not carry it.
            #[cfg(feature = "debug-runtime")]
            super::arena::debug::ledger::acquire(Kind::Handle, None, reference.control.addr(), None);
        }
        // Expired weak handles remain clonable because the source Weak keeps metadata alive.
        RefKind::Weak => retain_weak_internal(reference.control),
        RefKind::None | RefKind::Arena | RefKind::Borrow => {}
    }
    reference
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_clone_same_owner(reference: RefHandle) -> RefHandle {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    clone_same_owner(reference)
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_clone_same_owner_out(
    output: *mut RefHandle,
    reference: *const RefHandle,
) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(output as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(reference as usize, std::mem::size_of::<RefHandle>(), false);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!output.is_null(), "Ref output must not be null");
    assert!(!reference.is_null(), "Ref input must not be null");
    // SAFETY: The ABI caller provides readable input and writable output slots.
    unsafe { ptr::write(output, clone_same_owner(*reference)) };
}

fn move_ref(reference: &mut RefHandle) -> RefHandle {
    if counted(reference.kind) {
        // The handle leaves its slot: its lease is in flight again.
        #[cfg(feature = "debug-runtime")]
        super::arena::debug::ledger::unbind_slot((reference as *mut RefHandle).addr());
        epoch::changed(epoch::Hook::MoveDrop);
    }
    std::mem::replace(reference, RefHandle::none())
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_move(reference: *mut RefHandle) -> RefHandle {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(reference as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!reference.is_null(), "Ref move place must not be null");
    // SAFETY: Caller gives exclusive access and treats the source as moved/None afterwards.
    move_ref(unsafe { &mut *reference })
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_move_out(output: *mut RefHandle, reference: *mut RefHandle) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(output as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!output.is_null(), "Ref output must not be null");
    // SAFETY: The ABI caller provides writable output and source slots.
    unsafe { ptr::write(output, bork_ref_move(reference)) };
}

fn rehome(new_source: *mut c_void, reference: RefHandle, adaptive: bool) -> RefHandle {
    rehome_in(new_source, reference, adaptive, None).0
}

/// `slot` and the second result as in `create_in`.
#[inline(always)]
fn rehome_in(new_source: *mut c_void, reference: RefHandle, adaptive: bool, slot: Option<usize>) -> (RefHandle, bool) {
    if reference.kind == RefKind::None {
        return (RefHandle::none(), false);
    }
    let pinned = if reference.kind == RefKind::Weak {
        if !weak_upgrade_internal(reference.control) {
            return (RefHandle::none(), false);
        }
        #[cfg(feature = "debug-runtime")]
        super::arena::debug::ledger::acquire(Kind::TempPin, None, reference.control.addr(), None);
        true
    } else {
        false
    };
    let rebased = create_in(new_source, reference.control, reference.object, adaptive, slot);
    if pinned {
        #[cfg(feature = "debug-runtime")]
        super::arena::debug::ledger::release(&[Kind::TempPin], None, reference.control.addr());
        release_strong_internal(reference.control);
    }
    rebased
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_rehome(
    new_source: *mut c_void,
    reference: RefHandle,
) -> RefHandle {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    rehome(new_source, reference, false)
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_rehome_out(
    output: *mut RefHandle,
    new_source: *mut c_void,
    reference: *const RefHandle,
) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(output as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(reference as usize, std::mem::size_of::<RefHandle>(), false);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!output.is_null(), "Ref output must not be null");
    assert!(!reference.is_null(), "Ref input must not be null");
    // SAFETY: The ABI caller provides readable input and writable output slots.
    unsafe { ptr::write(output, rehome(new_source, *reference, false)) };
}

fn store(destination: &mut RefHandle, destination_owner: *mut c_void, incoming: RefHandle, adaptive: bool) {
    // Retain/rebase first: self-assignment and old-last-owner stores stay live.
    let slot = (destination as *mut RefHandle).addr();
    let (new_value, mut in_d) = rehome_in(destination_owner, incoming, adaptive, Some(slot));
    let old = std::mem::replace(destination, new_value);
    // A counted edge replaced by nothing counted. Counted by counted is reported by `attribute_lease`.
    if epoch::active() && counted(old.kind) && !counted(new_value.kind) && is_dynamic_arena(destination_owner) {
        epoch::changed(epoch::Hook::Store);
        in_d = true;
    }
    // Before the gate an uncounted `new_value` leaves the owner unlooked-up: the old lease then stays in the bound.
    drop_stored(old, Some(slot), in_d);
    // The new handle's in-flight lease is stored in `destination`, owned by `destination_owner`.
    #[cfg(feature = "debug-runtime")]
    if matches!(new_value.kind, RefKind::Strong | RefKind::Back) {
        super::arena::debug::ledger::bind_handle(slot, destination_owner.addr(), new_value.control.addr());
    }
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_store(
    destination: *mut RefHandle,
    destination_owner: *mut c_void,
    incoming: RefHandle,
) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(destination as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!destination.is_null(), "Ref destination must not be null");
    // SAFETY: Caller gives exclusive access to one initialized Ref slot.
    store(unsafe { &mut *destination }, destination_owner, incoming, false);
}

unsafe fn store_take(destination: *mut RefHandle, destination_owner: *mut c_void, incoming: RefHandle, incoming_slot: Option<usize>, adaptive: bool) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(destination as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!destination.is_null(), "Ref destination must not be null");
    // SAFETY: Caller gives exclusive access to one initialized Ref slot.
    store(unsafe { &mut *destination }, destination_owner, incoming, adaptive);
    drop_ref_value(incoming, incoming_slot);
}

unsafe fn store_take_ptr(destination: *mut RefHandle, destination_owner: *mut c_void, incoming: *const RefHandle, adaptive: bool) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(incoming as usize, std::mem::size_of::<RefHandle>(), false);
    assert!(!incoming.is_null(), "Ref input must not be null");
    // SAFETY: The ABI caller provides a readable RefHandle input slot.
    unsafe { store_take(destination, destination_owner, *incoming, Some(incoming.addr()), adaptive) };
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_store_take(destination: *mut RefHandle, destination_owner: *mut c_void, incoming: RefHandle) {
    unsafe { store_take(destination, destination_owner, incoming, None, false) }
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_store_take_ptr(destination: *mut RefHandle, destination_owner: *mut c_void, incoming: *const RefHandle) {
    unsafe { store_take_ptr(destination, destination_owner, incoming, false) }
}

/// Adaptive entrypoints (RFC 0008 §6.3): same protocol, `classify(.., adaptive = true)` and I5' on every live target.
#[no_mangle]
pub unsafe extern "C" fn bork_ref_store_take_adaptive(destination: *mut RefHandle, destination_owner: *mut c_void, incoming: RefHandle) {
    unsafe { store_take(destination, destination_owner, incoming, None, true) }
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_store_take_adaptive_ptr(destination: *mut RefHandle, destination_owner: *mut c_void, incoming: *const RefHandle) {
    unsafe { store_take_ptr(destination, destination_owner, incoming, true) }
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_create_adaptive(source: *mut c_void, target: *mut c_void, object: *mut c_void) -> RefHandle {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    create_ref(source, target, object, true)
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_create_adaptive_out(output: *mut RefHandle, source: *mut c_void, target: *mut c_void, object: *mut c_void) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(output as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!output.is_null(), "Ref output must not be null");
    // SAFETY: The ABI caller provides writable storage for one RefHandle.
    unsafe { ptr::write(output, create_ref(source, target, object, true)) };
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_rehome_adaptive(new_source: *mut c_void, reference: RefHandle) -> RefHandle {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    rehome(new_source, reference, true)
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_rehome_adaptive_out(output: *mut RefHandle, new_source: *mut c_void, reference: *const RefHandle) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(output as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(reference as usize, std::mem::size_of::<RefHandle>(), false);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!output.is_null(), "Ref output must not be null");
    assert!(!reference.is_null(), "Ref input must not be null");
    // SAFETY: The ABI caller provides readable input and writable output slots.
    unsafe { ptr::write(output, rehome(new_source, *reference, true)) };
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_drop_value(reference: RefHandle) {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    drop_ref_value(reference, None);
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_drop_value_ptr(reference: *const RefHandle) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(reference as usize, std::mem::size_of::<RefHandle>(), false);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!reference.is_null(), "Ref input must not be null");
    // SAFETY: The ABI caller provides a readable RefHandle input slot.
    unsafe { drop_ref_value(*reference, Some(reference.addr())) };
}

fn observe(reference: RefHandle) -> RefObservation {
    match reference.kind {
        RefKind::None => RefObservation::none(),
        RefKind::Weak => {
            if !weak_upgrade_internal(reference.control) {
                return RefObservation::none();
            }
            #[cfg(feature = "debug-runtime")]
            super::arena::debug::diag::check_handle(reference.control as usize, reference.object as usize);
            #[cfg(feature = "debug-runtime")]
            super::arena::debug::ledger::acquire(Kind::ObservationPin, None, reference.control.addr(), None);
            RefObservation {
                object: reference.object,
                guard: reference.control,
            }
        }
        RefKind::Strong | RefKind::Back => {
            #[cfg(feature = "debug-runtime")]
            super::arena::debug::diag::check_handle(reference.control as usize, reference.object as usize);
            // Pin independently from the storage slot: the block may overwrite that slot.
            retain_strong_internal(reference.control);
            #[cfg(feature = "debug-runtime")]
            super::arena::debug::ledger::acquire(Kind::ObservationPin, None, reference.control.addr(), None);
            RefObservation {
                object: reference.object,
                guard: reference.control,
            }
        }
        RefKind::Arena | RefKind::Borrow => {
            #[cfg(feature = "debug-runtime")]
            super::arena::debug::diag::check_handle(reference.control as usize, reference.object as usize);
            assert_eq!(
                state_of(reference.control),
                ArenaState::Alive,
                "zero-cost Ref target is not Alive"
            );
            RefObservation {
                object: reference.object,
                guard: ptr::null_mut(),
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_observe(reference: RefHandle) -> RefObservation {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    let observation = observe(reference);
    observation
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_observe_out(
    output: *mut RefObservation,
    reference: *const RefHandle,
) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(output as usize, std::mem::size_of::<RefObservation>(), true);
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(reference as usize, std::mem::size_of::<RefHandle>(), false);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!output.is_null(), "Observation output must not be null");
    assert!(!reference.is_null(), "Ref input must not be null");
    // SAFETY: The ABI caller provides readable input and writable output slots.
    let observation = unsafe { observe(*reference) };
    unsafe { ptr::write(output, observation) };
}

fn release_observation(observation: RefObservation) {
    if !observation.guard.is_null() {
        #[cfg(feature = "debug-runtime")]
        super::arena::debug::ledger::release(&[Kind::ObservationPin], None, observation.guard.addr());
        release_strong_internal(observation.guard);
    }
}

/// Consumes the slot (RFC 0008 O1): a second release or a registry drop of the same slot is a no-op.
///
/// # Safety
/// `slot` must point to an initialized, writable observation.
unsafe fn release_observation_slot(slot: *mut RefObservation) {
    // SAFETY: Guaranteed by the caller.
    let old = unsafe { ptr::replace(slot, RefObservation::none()) };
    release_observation(old);
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_release_observation(observation: RefObservation) {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    release_observation(observation);
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_release_observation_ptr(observation: *mut RefObservation) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(observation as usize, std::mem::size_of::<RefObservation>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!observation.is_null(), "Observation input must not be null");
    // SAFETY: The ABI caller provides a readable and writable observation slot.
    unsafe { release_observation_slot(observation) };
}

fn ref_is_none(reference: RefHandle) -> bool {
    reference.kind == RefKind::None
        || (reference.kind == RefKind::Weak && state_of(reference.control) != ArenaState::Alive)
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_is_none(reference: RefHandle) -> bool {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    ref_is_none(reference)
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_is_none_ptr(reference: *const RefHandle) -> bool {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(reference as usize, std::mem::size_of::<RefHandle>(), false);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(!reference.is_null(), "Ref input must not be null");
    // SAFETY: The ABI caller provides a readable RefHandle input slot.
    unsafe { ref_is_none(*reference) }
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_equal(lhs: RefHandle, rhs: RefHandle) -> bool {
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    let lhs_none = ref_is_none(lhs);
    let rhs_none = ref_is_none(rhs);
    if lhs_none || rhs_none {
        return lhs_none == rhs_none;
    }
    lhs.control == rhs.control && lhs.object == rhs.object
}

#[no_mangle]
pub unsafe extern "C" fn bork_ref_equal_ptr(lhs: *const RefHandle, rhs: *const RefHandle) -> bool {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(lhs as usize, std::mem::size_of::<RefHandle>(), false);
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(rhs as usize, std::mem::size_of::<RefHandle>(), false);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    assert!(
        !lhs.is_null() && !rhs.is_null(),
        "Ref inputs must not be null"
    );
    // SAFETY: The ABI caller provides readable RefHandle input slots.
    unsafe { bork_ref_equal(*lhs, *rhs) }
}

/// Header of a `Buf<ArenaRef<T>>`: `{ ptr, cap }`.
#[repr(C)]
pub(crate) struct BufHeader {
    pub(crate) ptr: *mut RefHandle,
    pub(crate) cap: usize,
}

/// Drop registered on a `Buf<ArenaRef<T>>`: releases every slot. Unwritten and moved-out slots are zeroed `None` handles,
/// which release nothing, so no length is needed.
#[no_mangle]
pub unsafe extern "C" fn bork_buf_drop_refs(header: *mut c_void) {
    // SAFETY: Guaranteed by the caller.
    unsafe { for_each_buf_slot(header, |slot| bork_ref_drop(slot)) };
}

unsafe fn for_each_buf_slot(header: *mut c_void, release: impl Fn(*mut RefHandle)) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(header as usize, std::mem::size_of::<BufHeader>(), false);
    // SAFETY: The registry holds a pointer to an initialized header whose `cap` slots are all initialized handles.
    let header = unsafe { &*header.cast::<BufHeader>() };
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(header.ptr as usize, header.cap.checked_mul(std::mem::size_of::<RefHandle>()).unwrap_or(usize::MAX), true);
    for index in 0..header.cap {
        // SAFETY: Every slot of the live buffer is an initialized (possibly `None`) RefHandle.
        release(unsafe { header.ptr.add(index) });
    }
}

/// The one classification rule for counted leases: a `Strong`/`Back` handle is `(slot, target)`; `Weak`, `Arena`, `Borrow`
/// and `None` are not counted. Shared by `bork_trace_ref` (enum trace glue) and `trace::for_each_lease`.
///
/// # Safety
/// `slot` is an initialized handle slot.
pub(crate) unsafe fn counted_edge(slot: *const RefHandle) -> Option<(usize, usize)> {
    // SAFETY: Guaranteed by the caller.
    let handle = unsafe { *slot };
    matches!(handle.kind, RefKind::Strong | RefKind::Back).then(|| (slot.addr(), handle.control.addr()))
}

/// `trace` of a handle slot (ABI for generated enum trace glue). Read-only.
///
/// # Safety
/// `sink` is a `Vec<(usize, usize)>`, `slot` an initialized handle slot.
#[no_mangle]
pub unsafe extern "C" fn bork_trace_ref(sink: *mut c_void, slot: *const RefHandle) {
    // SAFETY: Guaranteed by the caller.
    let sink = unsafe { &mut *sink.cast::<Vec<(usize, usize)>>() };
    if let Some(edge) = unsafe { counted_edge(slot) } {
        sink.push(edge);
    }
}

/// The drop a runtime-defined kind must register with: the release procedure follows the kind, like `trace`.
pub(crate) fn canonical_drop(kind: GlueKind) -> Option<crate::arena::DropFn> {
    match kind {
        GlueKind::RefSlot => Some(drop_ref_slot_runtime),
        GlueKind::BufRefs => Some(bork_buf_drop_refs),
        _ => None,
    }
}

unsafe extern "C" fn drop_ref_slot_runtime(value: *mut c_void) {
    // SAFETY: The drop registry contains a pointer to an initialized RefHandle slot.
    unsafe { bork_ref_drop(value.cast()) };
}

unsafe extern "C" fn drop_observation_runtime(value: *mut c_void) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(value as usize, std::mem::size_of::<RefObservation>(), true);
    // SAFETY: The drop registry contains a pointer to an initialized observation slot.
    unsafe { release_observation_slot(value.cast()) };
}

/// # Safety
/// `reference` must point to an initialized handle slot (a `None` handle is fine), as the registered drop reads it too.
#[no_mangle]
pub unsafe extern "C" fn bork_arena_register_ref_drop(
    owner: *mut c_void,
    reference: *mut RefHandle,
) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(reference as usize, std::mem::size_of::<RefHandle>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    register_glue(owner, reference.cast(), GlueKind::RefSlot, drop_ref_slot_runtime, None);
    // The registered slot's handle belongs to `owner` (a stored handle is already bound, a local one is in flight).
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::ledger::bork_debug_lease_adopt(owner, reference);
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::register_generic(owner, reference);
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_register_observation_drop(
    owner: *mut c_void,
    observation: *mut RefObservation,
) {
    #[cfg(feature = "debug-runtime")]
    super::arena::debug::diag::check(observation as usize, std::mem::size_of::<RefObservation>(), true);
    #[cfg(feature = "debug-runtime")]
    let _mutation = super::arena::debug::Mutation::begin();
    register_glue(owner, observation.cast(), GlueKind::Observation, drop_observation_runtime, None);
}

#[cfg(test)]
mod buf_tests {
    //! `Buf<ArenaRef<T>>` as `codegen/llvm/buf.rs` builds it: a zeroed buffer plus one `{ptr, cap}` header carrying
    //! `bork_buf_drop_refs`, slots filled through `store_take`, growth by copy and zeroing the old slots.
    use super::*;
    use crate::arena::{
        bork_arena_alloc, bork_arena_create_dynamic, bork_arena_pop, bork_arena_push,
        bork_arena_push_child, bork_arena_register_glue, bork_arena_release_strong, bork_arena_strong_count, control_count, weak_count_of,
    };

    const SLOT: usize = std::mem::size_of::<RefHandle>();

    fn object() -> *mut c_void {
        0x10 as *mut c_void
    }

    /// A zeroed buffer of `cap` slots in `arena` with its drop registered.
    unsafe fn buf_alloc(arena: *mut c_void, cap: usize) -> *mut RefHandle {
        let ptr = bork_arena_alloc(arena, cap * SLOT, 8).cast::<RefHandle>();
        std::ptr::write_bytes(ptr.cast::<u8>(), 0, cap * SLOT);
        let header = bork_arena_alloc(arena, std::mem::size_of::<BufHeader>(), 8).cast::<BufHeader>();
        header.write(BufHeader { ptr, cap });
        bork_arena_register_glue(arena, header.cast(), GlueKind::BufRefs as u32, Some(bork_buf_drop_refs), None);
        ptr
    }

    /// `bufGrow`: a bigger buffer holding the same handles; the old slots are zeroed so its drop releases nothing.
    unsafe fn buf_grow(arena: *mut c_void, old: *mut RefHandle, cap: usize, new_cap: usize) -> *mut RefHandle {
        let new = buf_alloc(arena, new_cap);
        std::ptr::copy_nonoverlapping(old, new, cap);
        std::ptr::write_bytes(old.cast::<u8>(), 0, cap * SLOT);
        #[cfg(feature = "debug-runtime")] // what debug codegen emits after the bitwise move
        crate::arena::debug::ledger::bork_debug_lease_relocate(new.cast(), old.cast(), cap * SLOT);
        new
    }

    unsafe fn store(arena: *mut c_void, slot: *mut RefHandle, target: *mut c_void) {
        bork_ref_store_take(slot, arena, bork_ref_create(arena, target, object()));
    }

    unsafe fn counts(target: *mut c_void) -> (usize, usize) {
        (bork_arena_strong_count(target), weak_count_of(target))
    }

    #[test]
    fn grown_buffer_keeps_counts_exact_and_releases_each_slot_once() {
        unsafe {
            let base = control_count();
            // Ids ascend in creation order: t1 < a < t2. From `a`, t1 is a back-edge (weak) and t2 a forward edge (strong).
            let t1 = bork_arena_create_dynamic(ptr::null_mut(), 0);
            let a = bork_arena_push();
            let t2 = bork_arena_create_dynamic(ptr::null_mut(), 0);
            let (t1_base, t2_base) = (counts(t1), counts(t2));

            let mut cap = 4;
            let mut buf = buf_alloc(a, cap);
            for i in 0..6 {
                if i == cap {
                    buf = buf_grow(a, buf, cap, cap * 2);
                    cap *= 2;
                }
                store(a, buf.add(i), if i % 2 == 0 { t1 } else { t2 });
            }
            assert_eq!(cap, 8, "one growth past the first buffer");
            assert_eq!(counts(t1), (t1_base.0, t1_base.1 + 3), "t1: three weak slots, none doubled by the growth");
            assert_eq!(counts(t2), (t2_base.0 + 3, t2_base.1), "t2: three strong slots");

            // Overwriting a live slot releases its old value.
            store(a, buf, t2);
            assert_eq!(counts(t1), (t1_base.0, t1_base.1 + 2));
            assert_eq!(counts(t2), (t2_base.0 + 4, t2_base.1));

            // Taking a handle out leaves `None`: the buffer's drop must not release it again.
            let taken = bork_ref_move(buf.add(1)); // as `SlotTake` does
            bork_ref_drop_value(taken);
            assert_eq!(counts(t2), (t2_base.0 + 3, t2_base.1));

            // Both buffers' drops run with the arena: the old one holds only zeroed slots, the new one the rest.
            bork_arena_pop(a);
            assert_eq!(counts(t1), t1_base, "every weak slot released exactly once");
            assert_eq!(counts(t2), t2_base, "every strong slot released exactly once");

            bork_arena_release_strong(t1);
            bork_arena_release_strong(t2);
            assert_eq!(control_count(), base, "every arena and lease is released");
        }
    }

    #[test]
    fn owner_changing_store_attributes_the_new_lease_before_releasing_the_old_one() {
        unsafe {
            let (owner, other) = (bork_arena_push(), bork_arena_push());
            let older = bork_arena_create_dynamic(ptr::null_mut(), 0);
            let newer = bork_arena_create_dynamic(ptr::null_mut(), 0);
            let (older_before, newer_before) = (counts(older), counts(newer));
            let mut slot = bork_ref_create(other, older, object());
            assert_eq!(slot.kind, RefKind::Strong);
            let mut incoming = bork_ref_create(owner, newer, object());
            assert_eq!(incoming.kind, RefKind::Strong);
            assert_eq!(counts(newer).0, newer_before.0 + 1);
            bork_ref_store(&mut slot, other, incoming);
            assert_eq!(counts(older), older_before, "old lease released");
            assert_eq!(counts(newer).0, newer_before.0 + 2, "incoming kept, rebased copy added");
            bork_ref_drop(&mut slot);
            bork_ref_drop(&mut incoming);
            assert_eq!(counts(newer), newer_before);
        }
    }

    #[test]
    #[should_panic(expected = "Conf")]
    fn strong_ref_from_a_free_dynamic_owner_to_a_scoped_arena_violates_conf() {
        let free = unsafe { bork_arena_create_dynamic(ptr::null_mut(), 0) };
        let scoped = unsafe { bork_arena_create_dynamic(bork_arena_push(), 1) };
        create_ref(free, scoped, object(), false);
    }

    #[test]
    fn rehome_into_a_lexical_descendant_of_the_scope_is_allowed() {
        unsafe {
            let parent = bork_arena_push();
            let inner = bork_arena_push_child(parent); // a newer lexical owner would get an uncounted Weak instead
            let scoped = bork_arena_create_dynamic(parent, 1);
            let mut handle = create_ref(parent, scoped, object(), false);
            assert_eq!(handle.kind, RefKind::Strong);
            let mut moved = rehome(inner, handle, false);
            assert_eq!(moved.kind, RefKind::Strong);
            bork_ref_drop(&mut handle);
            bork_ref_drop(&mut moved);
        }
    }

    #[test]
    fn registered_observation_is_released_once_across_explicit_release_and_drop() {
        unsafe {
            let base = control_count();
            let target = bork_arena_create_dynamic(ptr::null_mut(), 0);
            let before = counts(target);
            let owner = bork_arena_push(); // newer than target: the handle is weak
            let mut handle = bork_ref_create(owner, target, object());
            let mut slot = bork_ref_observe(handle);
            assert!(!slot.object.is_null());
            assert_eq!(counts(target).0, before.0 + 1, "observation holds one strong lease");
            bork_arena_register_observation_drop(owner, &mut slot);
            bork_ref_release_observation_ptr(&mut slot);
            assert_eq!(counts(target), (before.0, before.1 + 1), "released; only the weak handle remains");
            assert_eq!(slot, RefObservation::none(), "slot is consumed");
            bork_ref_release_observation_ptr(&mut slot);
            assert_eq!(counts(target).0, before.0, "second explicit release is a no-op");
            bork_ref_drop(&mut handle);
            bork_arena_pop(owner); // registry drop sees the consumed slot
            assert_eq!(counts(target), before, "registry drop did not release again");
            bork_arena_release_strong(target);
            assert_eq!(control_count(), base);
        }
    }

    // --- adaptive classification (#388, RFC 0008 §5.2, §6.3) ---

    fn dynamic_arenas(count: usize) -> Vec<*mut c_void> {
        (0..count).map(|_| unsafe { bork_arena_create_dynamic(ptr::null_mut(), 0) }).collect()
    }

    #[test]
    fn handle_layout_and_discriminants_are_unchanged_and_back_is_appended() {
        assert_eq!(std::mem::size_of::<RefHandle>(), 3 * std::mem::size_of::<usize>());
        let kinds = [RefKind::None, RefKind::Arena, RefKind::Borrow, RefKind::Strong, RefKind::Weak, RefKind::Back];
        assert_eq!(kinds.map(|k| k as u8), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn adaptive_newer_dynamic_owner_gets_a_counted_back_and_ordinary_gets_weak() {
        std::thread::spawn(|| unsafe {
            let [older, newer] = dynamic_arenas(2)[..] else { unreachable!() };
            let before = counts(older);
            let mut back = bork_ref_create_adaptive(newer, older, object());
            assert_eq!(back.kind, RefKind::Back);
            assert_eq!(counts(older), (before.0 + 1, before.1), "Back is counted like Strong");
            assert!(crate::arena::backward_seen());
            let mut clone = bork_ref_clone_same_owner(back);
            assert_eq!(counts(older).0, before.0 + 2);
            let mut obs = bork_ref_observe(back);
            assert_eq!(counts(older).0, before.0 + 3, "observation pins a Back like a Strong");
            bork_ref_release_observation_ptr(&mut obs);
            bork_ref_drop(&mut clone);
            bork_ref_drop(&mut back);
            assert_eq!(counts(older), before, "Back lifecycle balances");
            let mut weak = bork_ref_create(newer, older, object());
            assert_eq!(weak.kind, RefKind::Weak);
            bork_ref_drop(&mut weak);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn adaptive_older_dynamic_owner_stays_strong_and_lexical_newer_owner_is_an_external_back() {
        std::thread::spawn(|| unsafe {
            let [older, newer] = dynamic_arenas(2)[..] else { unreachable!() };
            let mut forward = bork_ref_create_adaptive(older, newer, object());
            assert_eq!(forward.kind, RefKind::Strong);
            assert!(!crate::arena::backward_seen());
            let lexical = bork_arena_push();
            let mut external = bork_ref_create_adaptive(lexical, older, object());
            assert_eq!(external.kind, RefKind::Back);
            assert!(!crate::arena::backward_seen(), "a lexical owner is an external lease, not a graph edge");
            bork_ref_drop(&mut external);
            bork_ref_drop(&mut forward);
            bork_arena_pop(lexical);
        })
        .join()
        .unwrap();
    }

    #[test]
    #[should_panic(expected = "I5'")]
    fn adaptive_create_to_a_scoped_target_violates_i5() {
        unsafe {
            let parent = bork_arena_push();
            let scoped = bork_arena_create_dynamic(parent, 1);
            create_ref(parent, scoped, object(), true);
        }
    }

    #[test]
    #[should_panic(expected = "I5'")]
    fn adaptive_create_validates_even_when_the_result_is_arena() {
        unsafe {
            let lexical = bork_arena_push();
            create_ref(lexical, lexical, object(), true);
        }
    }

    #[test]
    #[should_panic(expected = "I5'")]
    fn adaptive_create_validates_even_when_the_result_is_borrow() {
        unsafe {
            let outer = bork_arena_push();
            let inner = bork_arena_push_child(outer);
            create_ref(inner, outer, object(), true);
        }
    }

    #[test]
    fn conversions_live_weak_to_adaptive_expired_weak_to_none_back_to_ordinary() {
        std::thread::spawn(|| unsafe {
            let [older, newer] = dynamic_arenas(2)[..] else { unreachable!() };
            let before = counts(older);
            let mut weak = bork_ref_create(newer, older, object());
            assert_eq!(weak.kind, RefKind::Weak);
            // T1: the new Back is counted before the weak handle is released.
            let mut back = bork_ref_rehome_adaptive(newer, weak);
            assert_eq!(back.kind, RefKind::Back);
            assert_eq!(counts(older).0, before.0 + 1);
            bork_ref_drop(&mut weak);
            // Back -> ordinary: same owner, ordinary classification is a Weak again.
            let mut ordinary = bork_ref_rehome(newer, back);
            assert_eq!(ordinary.kind, RefKind::Weak);
            bork_ref_drop(&mut back);
            assert_eq!(counts(older).0, before.0, "no strong lease left behind");
            bork_ref_drop(&mut ordinary);
            // Expired Weak -> None, with no target validation.
            let [gone, owner] = dynamic_arenas(2)[..] else { unreachable!() };
            let mut stale = bork_ref_create(owner, gone, object());
            assert_eq!(stale.kind, RefKind::Weak);
            bork_arena_release_strong(gone);
            let converted = bork_ref_rehome_adaptive(owner, stale);
            assert_eq!(converted.kind, RefKind::None);
            bork_ref_drop(&mut stale);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn adaptive_store_retains_before_releasing_a_self_store() {
        std::thread::spawn(|| unsafe {
            let [older, newer] = dynamic_arenas(2)[..] else { unreachable!() };
            let before = counts(older);
            let mut slot = bork_ref_create_adaptive(newer, older, object());
            assert_eq!(slot.kind, RefKind::Back);
            bork_ref_store_take_adaptive(&mut slot, newer, bork_ref_clone_same_owner(slot));
            assert_eq!(slot.kind, RefKind::Back);
            assert_eq!(counts(older).0, before.0 + 1, "self-store leaves exactly one lease");
            let src = bork_ref_create_adaptive(newer, older, object());
            bork_ref_store_take_adaptive_ptr(&mut slot, newer, &src);
            assert_eq!(counts(older).0, before.0 + 1, "store_take consumes the incoming handle");
            bork_ref_drop(&mut slot);
            assert_eq!(counts(older), before);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn adaptive_out_entrypoints_write_a_back_and_balance_counts() {
        std::thread::spawn(|| unsafe {
            let [older, newer] = dynamic_arenas(2)[..] else { unreachable!() };
            let before = counts(older);
            let mut created = std::mem::MaybeUninit::<RefHandle>::uninit();
            bork_ref_create_adaptive_out(created.as_mut_ptr(), newer, older, object());
            let mut created = created.assume_init();
            assert_eq!(created.kind, RefKind::Back);
            let mut rehomed = std::mem::MaybeUninit::<RefHandle>::uninit();
            bork_ref_rehome_adaptive_out(rehomed.as_mut_ptr(), newer, &created);
            let mut rehomed = rehomed.assume_init();
            assert_eq!(rehomed.kind, RefKind::Back);
            assert_eq!(counts(older).0, before.0 + 2);
            bork_ref_drop(&mut created);
            bork_ref_drop(&mut rehomed);
            assert_eq!(counts(older), before);
        })
        .join()
        .unwrap();
    }

    /// A weak handle to a scoped arena that is gone converts to `None` with no I5' check; a live one is validated.
    unsafe fn weak_to_scoped() -> (RefHandle, *mut c_void, *mut c_void) {
        let parent = bork_arena_push();
        let scoped = bork_arena_create_dynamic(parent, 1);
        let owner = bork_arena_push_child(parent);
        let weak = bork_ref_create(owner, scoped, object());
        assert_eq!(weak.kind, RefKind::Weak);
        (weak, scoped, owner)
    }

    #[test]
    fn expired_weak_to_a_scoped_arena_converts_to_none_without_validation() {
        std::thread::spawn(|| unsafe {
            let (mut weak, scoped, owner) = weak_to_scoped();
            bork_arena_release_strong(scoped);
            assert!(ref_is_none(weak));
            let none = bork_ref_rehome_adaptive(owner, weak);
            assert_eq!(none.kind, RefKind::None);
            bork_ref_drop(&mut weak);
        })
        .join()
        .unwrap();
    }

    #[test]
    #[should_panic(expected = "I5'")]
    fn live_weak_to_a_scoped_arena_is_validated_by_an_adaptive_rehome() {
        unsafe {
            let (weak, _scoped, owner) = weak_to_scoped();
            rehome(owner, weak, true);
        }
    }
}
