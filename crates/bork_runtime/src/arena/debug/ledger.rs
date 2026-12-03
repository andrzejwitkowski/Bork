//! RFC 0008 §11.1-11.2: debug lease ledger and `BORK_LEASE_AUDIT` counters. Absent from the release runtime.
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseClass {
    Ordered,
    HiddenBackward,
    /// Owner is not a dynamic arena (lexical or domain root).
    External,
}

/// Counters from §11.2. `adaptive_backward` and `external` stay 0 until `Ref` (M3) and external owners exist.
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct Counters {
    pub ordered: u64,
    pub adaptive_backward: u64,
    pub hidden_backward: u64,
    pub external: u64,
    pub pins: u64,
    pub self_lease: u64,
    pub scoped_escape: u64,
    pub ledger_mismatch: u64,
}

#[derive(Default)]
struct Ledger {
    next_id: u64,
    // LeaseId -> (owner, target, class)
    leases: HashMap<u64, (usize, usize, LeaseClass)>,
    counters: Counters,
}

thread_local! {
    static LEDGER: RefCell<Ledger> = RefCell::new(Ledger::default());
}

pub(crate) fn audit_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BORK_LEASE_AUDIT").is_some_and(|v| v == "1"))
}

pub(crate) fn bump(f: impl FnOnce(&mut Counters)) {
    LEDGER.with(|l| f(&mut l.borrow_mut().counters));
}

/// Counts a lease that has no `Enum` entry yet (a `Strong` Ref handle; trace glue is M4): not put in the ledger.
pub(crate) fn count(class: LeaseClass) {
    bump(|c| match class {
        LeaseClass::Ordered => c.ordered += 1,
        LeaseClass::HiddenBackward => c.hidden_backward += 1,
        LeaseClass::External => c.external += 1,
    });
}

pub(crate) fn record(owner: usize, target: usize, class: LeaseClass) -> u64 {
    count(class);
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        l.next_id += 1;
        let id = l.next_id;
        l.leases.insert(id, (owner, target, class));
        id
    })
}

/// Removes one entry `owner -> target` (multiset semantics). Returns false if the ledger has none.
pub(crate) fn remove(owner: usize, target: usize) -> bool {
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        let id = l.leases.iter().filter(|(_, v)| v.0 == owner && v.1 == target).map(|(k, _)| *k).min();
        id.is_some_and(|id| l.leases.remove(&id).is_some())
    })
}

/// Moves every lease owned by `from` to `to` (RFC `Transfer`).
#[cfg(test)]
pub(crate) fn transfer(from: usize, to: usize) {
    LEDGER.with(|l| l.borrow_mut().leases.values_mut().filter(|v| v.0 == from).for_each(|v| v.0 = to));
}

/// TE+: the targets `Enum(owner)` enumerates must equal the ledger's targets for `owner`, as multisets.
/// In audit mode a mismatch is counted and reported; otherwise it aborts.
pub(crate) fn check_enum(owner: usize, mut enumerated: Vec<usize>) {
    let mut ledgered: Vec<usize> =
        LEDGER.with(|l| l.borrow().leases.values().filter(|v| v.0 == owner).map(|v| v.1).collect());
    enumerated.sort_unstable();
    ledgered.sort_unstable();
    if enumerated == ledgered {
        return;
    }
    let msg = format!("TE+: Enum({owner}) = {enumerated:?} but ledger = {ledgered:?}");
    if audit_enabled() {
        bump(|c| c.ledger_mismatch += 1);
        eprintln!("BORK_LEASE_AUDIT mismatch: {msg}");
    } else {
        panic!("{msg}");
    }
}

#[cfg(test)]
pub(crate) fn counters() -> Counters {
    LEDGER.with(|l| l.borrow().counters)
}

/// Prints the §11.2 counters when the ledger itself is torn down, so no TLS destruction order can zero them.
impl Drop for Ledger {
    fn drop(&mut self) {
        if !audit_enabled() {
            return;
        }
        let c = self.counters;
        eprintln!(
            "BORK_LEASE_AUDIT ordered_leases={} adaptive_backward_leases={} hidden_backward_leases={} external_leases={} observation_pins={} self_lease_attempts={} scoped_escape_attempts={} ledger_mismatch={}",
            c.ordered, c.adaptive_backward, c.hidden_backward, c.external, c.pins, c.self_lease, c.scoped_escape, c.ledger_mismatch
        );
    }
}
