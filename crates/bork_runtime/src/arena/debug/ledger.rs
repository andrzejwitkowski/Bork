//! RFC 0008 §11.1-11.2: debug lease ledger and `BORK_LEASE_AUDIT` counters. Absent from the release runtime.
//!
//! The ledger is independent of trace glue: every counted `strong_count` increment gets a `LeaseId` at its
//! acquisition point and every decrement removes one. `Enum(owner)` (the StrongRoot drop entries) is checked
//! against it, and for live arenas the ledger cardinality per target must equal `strong_count`.
//!
//! Handle ownership is exact without growing `RefHandle`. A `Handle` lease is *in flight* (no owner, no slot: a
//! temporary or a local) until a store binds it: `store` knows the destination slot and the destination owner, so
//! the lease becomes `DynamicOwner(owner)` stored at `slot`. Releases through a slot (`bork_ref_drop`, an
//! overwriting store) remove exactly the lease stored there, `bork_ref_move*` unbinds it (in flight again), and a
//! bitwise buffer relocation re-keys the range (`relocate`, emitted by debug codegen). The ledger never reads the
//! drop registry or trace output.
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

/// §11.2 classification of a counted lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseClass {
    Ordered,
    HiddenBackward,
    /// A `Back` handle from a newer dynamic owner.
    AdaptiveBackward,
    /// The owner is not a dynamic arena (lexical or domain root).
    External,
}

/// How a lease was acquired, which decides how it is released.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    /// The creator's count of a new dynamic arena; moves to the owner at `RegisterStrongRoot`.
    Initial,
    /// A `StrongRoot`/`HiddenRoot` drop entry of `owner`; this is what `Enum(owner)` lists.
    Root,
    /// A counted `Strong` Ref handle (create, clone, rehome); released without an owner.
    Handle,
    /// An observation guard (Strong pin or Weak upgrade), released by the consuming release.
    ObservationPin,
    /// A temporary pin inside one runtime call (Weak upgrade during rehome).
    TempPin,
    /// A raw `bork_arena_retain_strong`.
    Retain,
}

#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct Counters {
    pub ordered: u64,
    pub adaptive_backward: u64,
    pub hidden_backward: u64,
    pub external: u64,
    pub pins: u64,
    pub self_lease: u64,
    pub scoped_escape: u64,
    /// Enum(owner) vs ledger disagreement.
    pub ledger_mismatch: u64,
    /// A release with no matching ledger entry.
    pub unmatched_release: u64,
    /// Ledger cardinality vs `strong_count` on a live arena, or entries left for a dead one.
    pub live_mismatch: u64,
    /// I1/I5' violations (they still abort; the count is printed before the abort).
    pub invariant_aborts: u64,
}

#[derive(Clone, Copy, Debug)]
struct Lease {
    owner: Option<usize>,
    target: usize,
    kind: Kind,
    /// Address of the heap or arena slot a stored `Handle` lease lives in. `None` = in flight (a temporary, a local).
    slot: Option<usize>,
}

#[derive(Default)]
struct Ledger {
    next_id: u64,
    leases: HashMap<u64, Lease>,
    by_target: HashMap<usize, Vec<u64>>,
    by_owner: HashMap<usize, Vec<u64>>,
    by_slot: BTreeMap<usize, u64>,
    counters: Counters,
    /// Metadata pins of `destroy_set` (RFC 0008 §10.2 phase 1), per target. A class of their own: they are weak-count
    /// increments, never strong leases, so no lease map above and no cardinality check sees them.
    pins: HashMap<usize, usize>,
}

impl Ledger {
    fn insert(&mut self, lease: Lease) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.leases.insert(id, lease);
        self.by_target.entry(lease.target).or_default().push(id);
        if let Some(o) = lease.owner {
            self.by_owner.entry(o).or_default().push(id);
        }
        if let Some(slot) = lease.slot {
            self.by_slot.insert(slot, id);
        }
        id
    }

    fn remove_id(&mut self, id: u64) {
        let lease = self.leases.remove(&id).expect("ledger id exists");
        unindex(&mut self.by_target, lease.target, id);
        if let Some(o) = lease.owner {
            unindex(&mut self.by_owner, o, id);
        }
        if let Some(slot) = lease.slot {
            self.by_slot.remove(&slot);
        }
    }

    /// An in-flight `Handle` lease on `target`: not yet stored in any slot, so it has no owner.
    fn find_in_flight(&self, target: usize) -> Option<u64> {
        self.by_target.get(&target)?.iter().copied().find(|id| {
            let l = &self.leases[id];
            l.kind == Kind::Handle && l.slot.is_none()
        })
    }

    /// Detaches `id` from its owner and slot indexes (it stays in the ledger).
    fn detach(&mut self, id: u64) {
        let lease = self.leases[&id];
        if let Some(o) = lease.owner {
            unindex(&mut self.by_owner, o, id);
        }
        if let Some(slot) = lease.slot {
            self.by_slot.remove(&slot);
        }
        let l = self.leases.get_mut(&id).unwrap();
        l.owner = None;
        l.slot = None;
    }

    /// Attaches `id` to `owner` and `slot`.
    fn attach(&mut self, id: u64, owner: usize, slot: usize) {
        let l = self.leases.get_mut(&id).unwrap();
        l.owner = Some(owner);
        l.slot = Some(slot);
        self.by_owner.entry(owner).or_default().push(id);
        self.by_slot.insert(slot, id);
    }

    /// Oldest lease on `target` with one of `kinds` (in priority order), optionally held by `owner`.
    fn find(&self, target: usize, owner: Option<usize>, kinds: &[Kind]) -> Option<u64> {
        let ids = self.by_target.get(&target)?;
        kinds.iter().find_map(|k| {
            ids.iter().copied().find(|id| {
                let l = &self.leases[id];
                l.kind == *k && (owner.is_none() || l.owner == owner)
            })
        })
    }
}

fn unindex(map: &mut HashMap<usize, Vec<u64>>, key: usize, id: u64) {
    if let Some(v) = map.get_mut(&key) {
        v.retain(|x| *x != id);
        if v.is_empty() {
            map.remove(&key);
        }
    }
}

thread_local! {
    static LEDGER: RefCell<Ledger> = RefCell::new(Ledger::default());
    /// Set while a `destroy_set` transaction runs: mismatches abort even under `BORK_LEASE_AUDIT=1`.
    static HARD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Transaction support below (`HardScope`, pins, hard checks) is called only from `destroy_set`, i.e. from tests until M6d.
///
/// While alive, every `fatal` ledger mismatch panics regardless of audit mode (collector transaction invariants).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct HardScope(bool);

#[cfg_attr(not(test), allow(dead_code))]
impl HardScope {
    pub(crate) fn enter() -> Self {
        Self(HARD.replace(true))
    }
}

impl Drop for HardScope {
    fn drop(&mut self) {
        HARD.set(self.0);
    }
}

/// Records one metadata pin on `target` (a `destroy_set` member).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn pin(target: usize) {
    LEDGER.with(|l| *l.borrow_mut().pins.entry(target).or_default() += 1);
}

/// Removes one metadata pin; an unpin without a pin is a transaction bug and always panics.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn unpin(target: usize) {
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        let n = l.pins.get_mut(&target).unwrap_or_else(|| panic!("unpin of arena {target} without a metadata pin"));
        *n -= 1;
        if *n == 0 {
            l.pins.remove(&target);
        }
    });
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn pins_outstanding() -> usize {
    LEDGER.with(|l| l.borrow().pins.values().sum())
}

/// Hard (audit-independent) form of `check_owner_empty`: no `Root`/`Handle` lease may remain owned by `owner`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn verify_owner_empty_hard(owner: usize) {
    let left = LEDGER.with(|l| l.borrow().by_owner.get(&owner).map_or(0, Vec::len));
    assert!(left == 0, "destroy_set: arena {owner} still owns {left} lease(s) after its drops");
}

/// Registers the ledger's TLS destructor. Called while `RUNTIME` initializes, so the ledger is destroyed after
/// the runtime state (TLS destructors run in reverse registration order) and can still receive its final check.
pub(crate) fn touch() {
    LEDGER.with(|_| {});
}

/// Audit-mode "report, don't abort" behaviour, switched off while a `destroy_set` transaction runs.
pub(crate) fn audit_reports() -> bool {
    audit_enabled() && !HARD.get()
}

/// A release that matched no lease. Counted by the caller; inside a `destroy_set` transaction it is fatal whatever
/// the audit mode (a collector transaction validates every release), otherwise audit mode prints it.
fn unmatched(msg: String) {
    if HARD.get() {
        panic!("destroy_set: {msg}");
    }
    if audit_enabled() {
        eprintln!("BORK_LEASE_AUDIT {msg}");
    }
}

pub(crate) fn audit_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BORK_LEASE_AUDIT").is_some_and(|v| v == "1"))
}

pub(crate) fn bump(f: impl FnOnce(&mut Counters)) {
    let _ = LEDGER.try_with(|l| f(&mut l.borrow_mut().counters));
}

/// An I1/I5' violation still aborts the process; in audit mode the line is printed first so the harness sees it.
pub(crate) fn violation(name: &str) {
    bump(|c| c.invariant_aborts += 1);
    if audit_enabled() {
        eprintln!("BORK_LEASE_AUDIT violation {name}");
    }
}

fn count_class(c: &mut Counters, class: LeaseClass) {
    match class {
        LeaseClass::Ordered => c.ordered += 1,
        LeaseClass::HiddenBackward => c.hidden_backward += 1,
        LeaseClass::AdaptiveBackward => c.adaptive_backward += 1,
        LeaseClass::External => c.external += 1,
    }
}

/// Records a counted acquisition. `class` feeds the §11.2 counters; `None` for leases that are not graph edges.
pub(crate) fn acquire(kind: Kind, owner: Option<usize>, target: usize, class: Option<LeaseClass>) -> u64 {
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        if let Some(class) = class {
            count_class(&mut l.counters, class);
        }
        if kind == Kind::ObservationPin {
            l.counters.pins += 1;
        }
        l.insert(Lease { owner, target, kind, slot: None })
    })
}

/// `RegisterStrongRoot`: the creator's initial count becomes the owner's StrongRoot lease (RFC `Transfer`).
/// Without an initial lease a new one is recorded, so the cardinality check reports the discrepancy.
pub(crate) fn root_from_initial(owner: usize, target: usize, class: LeaseClass) {
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        count_class(&mut l.counters, class);
        match l.find(target, None, &[Kind::Initial]) {
            Some(id) => {
                unindex(&mut l.by_target, target, id); // re-added below under the same id
                let lease = l.leases.get_mut(&id).unwrap();
                *lease = Lease { owner: Some(owner), target, kind: Kind::Root, slot: None };
                l.by_target.entry(target).or_default().push(id);
                l.by_owner.entry(owner).or_default().push(id);
            }
            None => {
                l.insert(Lease { owner: Some(owner), target, kind: Kind::Root, slot: None });
            }
        }
    });
}

/// Removes one lease on `target` of the first matching kind. A missing entry is counted, not fatal.
pub(crate) fn release(kinds: &[Kind], owner: Option<usize>, target: usize) {
    let found = LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        let id = l.find(target, owner, kinds);
        if let Some(id) = id {
            l.remove_id(id);
        } else {
            l.counters.unmatched_release += 1;
        }
        id.is_some()
    });
    if !found {
        unmatched(format!("unmatched release of {kinds:?} on {target}"));
    }
}

/// The release a raw `bork_arena_release_strong` performs. Contract: a raw caller owns exactly the counts it got
/// from `bork_arena_create_dynamic` (`Initial`), `bork_arena_retain_strong` and `bork_arena_weak_upgrade`
/// (`Retain`). Handle, pin and root leases are released by their own protocols, so a raw release that finds only
/// those is an ownership violation and is counted as unmatched instead of consuming an unrelated lease.
pub(crate) fn release_raw(target: usize) {
    release(&[Kind::Retain, Kind::Initial], None, target);
}

/// Moves every lease owned by `from` to `to` (RFC `Transfer`).
#[cfg(test)]
pub(crate) fn transfer(from: usize, to: usize) {
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        let ids = l.by_owner.remove(&from).unwrap_or_default();
        for id in &ids {
            l.leases.get_mut(id).unwrap().owner = Some(to);
        }
        l.by_owner.entry(to).or_default().extend(ids);
    });
}

/// Audit mode reports and counts; otherwise a mismatch aborts, except at teardown (`fatal == false`), where a
/// panic in a TLS destructor would abort the process and only the counter is kept.
fn mismatch(msg: String, fatal: bool, field: impl FnOnce(&mut Counters) -> &mut u64) {
    bump(|c| *field(c) += 1);
    if audit_reports() {
        eprintln!("BORK_LEASE_AUDIT mismatch: {msg}");
    } else if fatal {
        panic!("{msg}");
    }
}

/// TE+: the targets `Enum(owner)` enumerates must equal the ledger's Root leases of `owner`, as multisets.
#[cfg(test)]
pub(crate) fn check_enum(owner: usize, enumerated: Vec<usize>) {
    check_enum_with(owner, enumerated, true);
}

pub(crate) fn check_enum_with(owner: usize, mut enumerated: Vec<usize>, fatal: bool) {
    let mut ledgered: Vec<usize> = LEDGER.with(|l| {
        let l = l.borrow();
        l.by_owner
            .get(&owner)
            .map(|ids| ids.iter().map(|id| &l.leases[id]).filter(|x| x.kind == Kind::Root).map(|x| x.target).collect())
            .unwrap_or_default()
    });
    enumerated.sort_unstable();
    ledgered.sort_unstable();
    if enumerated != ledgered {
        mismatch(format!("TE+: Enum({owner}) = {enumerated:?} but ledger = {ledgered:?}"), fatal, |c| &mut c.ledger_mismatch);
    }
}

/// TE+ for handles: the `(slot, target)` pairs the registry traces equal the stored `Handle` leases `owner` holds.
pub(crate) fn check_handles(owner: usize, mut traced: Vec<(usize, usize)>, fatal: bool) {
    traced.sort_unstable();
    let ledgered = stored_handles(owner);
    if traced != ledgered {
        mismatch(format!("TE+: trace({owner}) = {traced:?} but ledger handles = {ledgered:?}"), fatal, |c| &mut c.ledger_mismatch);
    }
}

/// After an arena's drops ran: no `Root` or `Handle` lease may still be attributed to it.
pub(crate) fn check_owner_empty(owner: usize) {
    let left: Vec<_> = LEDGER.with(|l| {
        let l = l.borrow();
        l.by_owner.get(&owner).map(|ids| ids.iter().map(|id| (l.leases[id].kind, l.leases[id].slot, l.leases[id].target)).collect()).unwrap_or_default()
    });
    if !left.is_empty() {
        mismatch(format!("arena {owner} ran its drops but still owns leases (kind, slot, target): {left:?}"), true, |c| &mut c.ledger_mismatch);
    }
}

/// Stable-boundary check: for every arena the ledger cardinality equals `strong_count`, and nothing is left
/// for an arena that no longer exists. `arenas` is `(id, strong_count)` for every arena the runtime still holds.
pub(crate) fn verify_live(arenas: &[(usize, usize)], fatal: bool) {
    let problems: Vec<String> = LEDGER.with(|l| {
        let l = l.borrow();
        let mut out = Vec::new();
        for (id, strong) in arenas {
            let held = l.by_target.get(id).map_or(0, Vec::len);
            if held != *strong {
                out.push(format!("arena {id}: ledger holds {held} leases, strong_count is {strong}"));
            }
        }
        for target in l.by_target.keys() {
            if !arenas.iter().any(|(id, _)| id == target) {
                out.push(format!("arena {target} is gone but the ledger still holds leases on it"));
            }
        }
        out
    });
    for p in problems {
        mismatch(p, fatal, |c| &mut c.live_mismatch);
    }
}

/// Leases still held, for completeness assertions.
#[cfg(test)]
pub(crate) fn outstanding() -> usize {
    LEDGER.with(|l| l.borrow().leases.len())
}

/// Test-only: an entry with no matching count (an "extra" ledger entry).
#[cfg(test)]
pub(crate) fn forge(kind: Kind, owner: Option<usize>, target: usize) {
    acquire(kind, owner, target, None);
}

/// Test-only: drops the oldest entry on `target` without any count change (a "missing" ledger entry).
#[cfg(test)]
pub(crate) fn forget(target: usize) {
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        let id = l.by_target.get(&target).and_then(|v| v.first().copied()).expect("a lease to forget");
        l.remove_id(id);
    });
}

#[cfg(test)]
pub(crate) fn counters() -> Counters {
    LEDGER.with(|l| l.borrow().counters)
}

/// Prints the §11.2 counters when the ledger is torn down, after the runtime's final check.
impl Drop for Ledger {
    fn drop(&mut self) {
        if !audit_enabled() {
            return;
        }
        let c = self.counters;
        eprintln!(
            "BORK_LEASE_AUDIT ordered_leases={} adaptive_backward_leases={} hidden_backward_leases={} external_leases={} observation_pins={} self_lease_attempts={} scoped_escape_attempts={} ledger_mismatch={} unmatched_release={} live_mismatch={} invariant_aborts={} outstanding={} unowned_handles={}",
            c.ordered, c.adaptive_backward, c.hidden_backward, c.external, c.pins, c.self_lease, c.scoped_escape,
            c.ledger_mismatch, c.unmatched_release, c.live_mismatch, c.invariant_aborts, self.leases.len(), self.leases.values().filter(|x| x.kind == Kind::Handle && x.slot.is_none()).count()
        );
    }
}

/// `store`: the in-flight lease of the incoming handle is stored at `slot`, owned by `owner` (protocol event).
pub(crate) fn bind_handle(slot: usize, owner: usize, target: usize) {
    let ok = LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        match l.find_in_flight(target) {
            Some(id) if !l.by_slot.contains_key(&slot) => {
                l.attach(id, owner, slot);
                true
            }
            _ => false,
        }
    });
    if !ok {
        mismatch(format!("bind of a Handle lease on {target} at slot {slot}: no in-flight lease, or the slot is occupied"), true, |c| &mut c.ledger_mismatch);
    }
}

/// Releases the `Handle` lease of the handle in `slot` (when known) or of an in-flight handle on `target`.
pub(crate) fn release_handle(slot: Option<usize>, target: usize) {
    let found = LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        let id = match slot.and_then(|s| l.by_slot.get(&s).copied()) {
            Some(id) if l.leases[&id].target == target => Some(id),
            Some(_) => None,
            None => l.find_in_flight(target),
        };
        if let Some(id) = id {
            l.remove_id(id);
        } else {
            l.counters.unmatched_release += 1;
        }
        id.is_some()
    });
    if !found {
        unmatched(format!("unmatched release of Handle on {target} (slot {slot:?})"));
    }
}

/// `bork_ref_move*`: the handle leaves `slot`; its lease is in flight again.
pub(crate) fn unbind_slot(slot: usize) {
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        if let Some(id) = l.by_slot.get(&slot).copied() {
            l.detach(id);
        }
    });
}

/// A bitwise relocation of `bytes` of slots from `src` to `dst` (buffer grow): stored leases follow their handles.
pub(crate) fn relocate(dst: usize, src: usize, bytes: usize) {
    let clash = LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        let moving: Vec<(usize, u64)> = l.by_slot.range(src..src + bytes).map(|(s, id)| (*s, *id)).collect();
        let mut clash = false;
        for (slot, id) in moving {
            let to = dst + (slot - src);
            clash |= l.by_slot.contains_key(&to);
            // Ownership is unchanged, so only the slot index moves; a clash is reported once below.
            l.by_slot.remove(&slot);
            l.by_slot.insert(to, id);
            l.leases.get_mut(&id).unwrap().slot = Some(to);
        }
        clash
    });
    if clash {
        mismatch(format!("relocate {bytes} bytes {src:#x} -> {dst:#x} overwrites a stored Handle lease"), true, |c| &mut c.ledger_mismatch);
    }
}

/// `bork_arena_register_ref_drop(owner, slot)` makes `owner` the owner of the handle in `slot`: a handle stored by `store`
/// is already bound (its owner must agree); a local handle moved bitwise into its slot is still in flight and becomes
/// `owner`'s lease here. Only the call arguments are used, never the registry.
pub(crate) unsafe fn bork_debug_lease_adopt(owner: *mut std::ffi::c_void, slot: *const crate::refs::RefHandle) {
    use crate::arena::RefKind;
    // SAFETY: the caller passes an initialized handle slot.
    let handle = unsafe { *slot };
    if !matches!(handle.kind, RefKind::Strong | RefKind::Back) {
        return;
    }
    let bound = LEDGER.with(|l| {
        let l = l.borrow();
        l.by_slot.get(&slot.addr()).map(|id| l.leases[id].owner)
    });
    match bound {
        Some(o) if o == Some(owner.addr()) => {}
        Some(o) => mismatch(format!("slot {:#x} is owned by {o:?} but registered in {}", slot.addr(), owner.addr()), true, |c| &mut c.ledger_mismatch),
        None => bind_handle(slot.addr(), owner.addr(), handle.control.addr()),
    }
}

/// Emitted by debug codegen where a counted handle is bitwise-moved out of a slot (`SlotTake`).
#[no_mangle]
pub unsafe extern "C" fn bork_debug_lease_unbind(slot: *mut std::ffi::c_void) {
    unbind_slot(slot.addr());
}

/// Emitted by debug codegen next to the bitwise buffer relocation in `bufGrow`.
#[no_mangle]
pub unsafe extern "C" fn bork_debug_lease_relocate(dst: *mut std::ffi::c_void, src: *mut std::ffi::c_void, bytes: usize) {
    relocate(dst.addr(), src.addr(), bytes);
}

/// Stored `Handle` leases of `owner` as `(slot, target)`, sorted: the ledger side of the TE+ comparison.
pub(crate) fn stored_handles(owner: usize) -> Vec<(usize, usize)> {
    let mut v: Vec<_> = LEDGER.with(|l| {
        let l = l.borrow();
        l.by_owner.get(&owner).map(|ids| ids.iter().map(|id| &l.leases[id]).filter(|x| x.kind == Kind::Handle).map(|x| (x.slot.expect("stored"), x.target)).collect()).unwrap_or_default()
    });
    v.sort_unstable();
    v
}

/// Every lease the ledger attributes to `owner` as `(slot, target, kind)`, sorted: the independent side of the full
/// TE+ comparison (Root and Handle leases, multiplicity preserved). Read-only.
pub(crate) fn leases_of(owner: usize) -> Vec<(Option<usize>, usize, Kind)> {
    let mut v: Vec<_> = LEDGER.with(|l| {
        let l = l.borrow();
        l.by_owner.get(&owner).map(|ids| ids.iter().map(|id| &l.leases[id]).map(|x| (x.slot, x.target, x.kind)).collect()).unwrap_or_default()
    });
    v.sort_unstable();
    v
}

/// Number of counted leases the ledger holds on `target` (must equal its `strong_count`).
pub(crate) fn cardinality(target: usize) -> usize {
    LEDGER.with(|l| l.borrow().by_target.get(&target).map_or(0, Vec::len))
}
