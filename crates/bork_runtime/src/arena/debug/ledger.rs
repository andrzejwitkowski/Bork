//! RFC 0008 §11.1-11.2: debug lease ledger and `BORK_LEASE_AUDIT` counters. Absent from the release runtime.
//!
//! The ledger is independent of trace glue: every counted `strong_count` increment gets a `LeaseId` at its
//! acquisition point and every decrement removes one. `Enum(owner)` (the StrongRoot drop entries) is checked
//! against it, and for live arenas the ledger cardinality per target must equal `strong_count`.
//!
//! Owner precision is limited by the ABI: a released `RefHandle` carries no owner (§5.1; the handle is not grown
//! for debugging), so a Ref release removes *some* `Handle` lease of the target. Cardinality per target is exact,
//! owner attribution of `Handle` leases is not. `MoveOut`/`SlotTake` are bitwise moves with no count change and no
//! owner argument, so they cannot `Transfer`; they stay invisible here. Missing interface: owner on release/move.
use std::cell::RefCell;
use std::collections::HashMap;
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
}

#[derive(Default)]
struct Ledger {
    next_id: u64,
    leases: HashMap<u64, Lease>,
    by_target: HashMap<usize, Vec<u64>>,
    by_owner: HashMap<usize, Vec<u64>>,
    counters: Counters,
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
        id
    }

    fn remove_id(&mut self, id: u64) {
        let lease = self.leases.remove(&id).expect("ledger id exists");
        unindex(&mut self.by_target, lease.target, id);
        if let Some(o) = lease.owner {
            unindex(&mut self.by_owner, o, id);
        }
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
}

/// Registers the ledger's TLS destructor. Called while `RUNTIME` initializes, so the ledger is destroyed after
/// the runtime state (TLS destructors run in reverse registration order) and can still receive its final check.
pub(crate) fn touch() {
    LEDGER.with(|_| {});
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
        l.insert(Lease { owner, target, kind })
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
                *lease = Lease { owner: Some(owner), target, kind: Kind::Root };
                l.by_target.entry(target).or_default().push(id);
                l.by_owner.entry(owner).or_default().push(id);
            }
            None => {
                l.insert(Lease { owner: Some(owner), target, kind: Kind::Root });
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
    if !found && audit_enabled() {
        eprintln!("BORK_LEASE_AUDIT unmatched release of {kinds:?} on {target}");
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
    if audit_enabled() {
        eprintln!("BORK_LEASE_AUDIT mismatch: {msg}");
    } else if fatal {
        panic!("{msg}");
    }
}

/// TE+: the targets `Enum(owner)` enumerates must equal the ledger's Root leases of `owner`, as multisets.
pub(crate) fn check_enum(owner: usize, mut enumerated: Vec<usize>) {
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
        mismatch(format!("TE+: Enum({owner}) = {enumerated:?} but ledger = {ledgered:?}"), true, |c| &mut c.ledger_mismatch);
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
            "BORK_LEASE_AUDIT ordered_leases={} adaptive_backward_leases={} hidden_backward_leases={} external_leases={} observation_pins={} self_lease_attempts={} scoped_escape_attempts={} ledger_mismatch={} unmatched_release={} live_mismatch={} invariant_aborts={} outstanding={}",
            c.ordered, c.adaptive_backward, c.hidden_backward, c.external, c.pins, c.self_lease, c.scoped_escape,
            c.ledger_mismatch, c.unmatched_release, c.live_mismatch, c.invariant_aborts, self.leases.len()
        );
    }
}
