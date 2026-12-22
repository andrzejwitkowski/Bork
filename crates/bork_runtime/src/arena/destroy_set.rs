//! `destroy_set(G)` (RFC 0008 §10.2, issue #437): destroys a garbage set as one transaction.
//!
//! Input contract: `g` must be garbage computed by `policy.collect` from the current stable snapshot, with no mutator
//! activity in between. Validation checks identity, state and mode only; it does not prove the set is unreachable.
//! The collector (`collector::collect_once`, M6d) is the only production caller.
//!
//! Phases: 0 detach every member from the policy; 1 mark `Destroying` and metadata-pin (`weak_count += 1`) every member;
//! 2 run all drops; 3 verify; 4 recycle payloads (control blocks survive on the pins); 5 unpin, then drain the external
//! work the drops queued through the existing RC worklist. Failure never resumes normal execution: see `TransactionGuard`.

use std::collections::HashSet;

use super::*;

/// Printed before aborting on a violated entry precondition.
pub(super) const FATAL_MARKER: &str = "bork: destroy_set fatal:";
/// Printed by the guard when the transaction fails after it started.
pub(super) const ABORT_MARKER: &str = "bork: destroy_set aborted mid-transaction";

/// Why `validate` rejected a set. Nothing has been mutated when one of these is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DestroySetError {
    /// The id appears twice in `g`.
    Duplicate(usize),
    /// No control block: never created, or already freed.
    Unknown(usize),
    /// State is not `Alive` (`Destroying`, or `Dead` with a surviving control).
    NotAlive(usize),
    /// Mode is `DomainRoot`, `Lexical` or `DynamicScoped` (RFC S1).
    NotDynamicFree(usize),
    /// `live_scoped_children > 0`. Unreachable through the ABI (only `Lexical` parents take scoped children);
    /// kept as defense-in-depth, since such a member would stay in `AwaitingChildren`.
    HasScopedChildren(usize),
}

fn fatal_abort(msg: &str) -> ! {
    eprintln!("{FATAL_MARKER} {msg}");
    std::process::abort()
}

/// Aborts the process if dropped before `commit`: the destruction cannot be rolled back, and unwinding into normal
/// execution would resume with a half-committed transaction. Armed only after validation.
struct TransactionGuard {
    committed: bool,
}

impl TransactionGuard {
    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for TransactionGuard {
    fn drop(&mut self) {
        if !self.committed {
            eprintln!("{ABORT_MARKER}");
            std::process::abort();
        }
    }
}

/// Identity, state and mode checks, in slice order; the first error wins. Reads `controls` only, never panics on an
/// unknown id (`with_control*` would). The caller has already ruled out an active `RUNTIME` borrow.
fn validate(g: &[ArenaId]) -> Result<(), DestroySetError> {
    RUNTIME.with(|runtime| {
        let runtime = runtime.borrow();
        let mut seen = HashSet::new();
        for &id in g {
            let n = id.as_usize();
            if !seen.insert(id) {
                return Err(DestroySetError::Duplicate(n));
            }
            let Some(c) = runtime.controls.get(&id) else { return Err(DestroySetError::Unknown(n)) };
            if c.state != ArenaState::Alive {
                return Err(DestroySetError::NotAlive(n));
            }
            if c.mode != ArenaMode::DynamicFree {
                return Err(DestroySetError::NotDynamicFree(n));
            }
            if c.live_scoped_children > 0 {
                return Err(DestroySetError::HasScopedChildren(n));
            }
        }
        Ok(())
    })
}

/// Destroys `g`; drops run in slice order.
///
/// Entry order: borrow check (fatal) → `IN_DESTRUCTION`/`PENDING`/`AWAITING` (fatal, so a re-entrant call from a drop
/// aborts whatever ids it passes, an empty set included) → empty set (`Ok`, no-op: it never enters a transaction) →
/// `validate` (`Err`, no mutation) → transaction.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn destroy_set(g: &[ArenaId]) -> Result<(), DestroySetError> {
    destroy_set_timed(g, false).map(|_| ())
}

/// Same transaction as `destroy_set`, optionally measuring Phase 4 (`recycle_payload`) duration and end instant.
pub(super) fn destroy_set_timed(
    g: &[ArenaId],
    timing: bool,
) -> Result<(u64, Option<std::time::Instant>), DestroySetError> {
    if RUNTIME.with(|runtime| runtime.try_borrow_mut().is_err()) {
        fatal_abort("RUNTIME is borrowed");
    }
    if IN_DESTRUCTION.get() || PENDING.with(|q| !q.borrow().is_empty()) || AWAITING.get() != 0 {
        fatal_abort("not a stable, non-reentrant state");
    }
    if g.is_empty() {
        super::collector::probe_event("destroy_set_empty");
        return Ok((0, None)); // a valid stable state, but nothing to destroy: no flag, no guard
    }
    super::collector::probe_event("destroy_set_enter");
    validate(g)?;
    // Once is enough: no stable state exists until the whole transaction ends.
    super::epoch::changed(super::epoch::Hook::Destroy);

    // Phase 0. One mutation guard for the whole transaction, like `destroy_control` holds it through the drain.
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    #[cfg(feature = "debug-runtime")]
    let _hard = debug::ledger::HardScope::enter();
    IN_DESTRUCTION.set(true);
    let guard = TransactionGuard { committed: false };
    RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        for &id in g {
            policy::CyclePolicy::on_destroy(&mut runtime.policy, id);
        }
    });

    // Phase 1: every member is pinned before any drop runs (D2).
    #[cfg(feature = "debug-runtime")]
    let mut sites = Vec::with_capacity(g.len());
    for &id in g {
        #[cfg(feature = "debug-runtime")]
        debug::remove_owner(id.as_usize());
        #[cfg(feature = "debug-runtime")]
        sites.push(debug::diag::current_location());
        with_control_mut(id.token(), |c| {
            c.weak_count = c.weak_count.checked_add(1).expect("arena weak_count overflow");
            c.state = ArenaState::Destroying;
        });
        #[cfg(feature = "debug-runtime")]
        debug::ledger::pin(id.as_usize());
    }

    // Phase 2: all drops. A release into another member only decrements (it is `Destroying`); an external target that
    // reaches zero is queued in `PENDING` and not drained, because `IN_DESTRUCTION` is set.
    for &id in g {
        run_drops(id);
    }

    // Phase 3: nothing may recycle before this holds for every member (D1). Plain asserts: audit mode does not weaken them.
    RUNTIME.with(|runtime| {
        let runtime = runtime.borrow();
        for &id in g {
            let c = &runtime.controls[&id];
            assert_eq!(c.strong_count, 0, "destroy_set: arena {} still has strong references", id.as_usize());
            assert!(c.drops().is_empty(), "destroy_set: arena {} still has registered drops", id.as_usize());
        }
    });
    #[cfg(feature = "debug-runtime")]
    for &id in g {
        debug::ledger::verify_owner_empty_hard(id.as_usize());
        assert_eq!(debug::ledger::cardinality(id.as_usize()), 0, "destroy_set: ledger still counts leases on arena {}", id.as_usize());
    }

    // Phase 4: payloads back to the pool; control blocks stay alive on the pins.
    let reclaim_t0 = super::collector::timing_now(timing);
    super::collector::probe_event("reclaim_loop");
    for &id in g {
        RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            let RuntimeState { controls, pool, .. } = &mut *runtime;
            recycle_payload(controls.get_mut(&id).expect("destroy_set member vanished"), pool);
            runtime.live_payloads -= 1;
        });
    }
    let reclaim_end = reclaim_t0.and_then(|_| super::collector::timing_now(true));
    let reclaim_ns = match (reclaim_t0, reclaim_end) {
        (Some(t0), Some(t1)) => super::collector::elapsed_ns(t0, t1),
        _ => 0,
    };
    #[cfg(feature = "debug-runtime")]
    for (&id, site) in g.iter().zip(sites) {
        debug::diag::retired(id.as_usize(), site);
    }

    // Phase 5: unpin (may free control blocks), then the deferred external work.
    for &id in g {
        #[cfg(feature = "debug-runtime")]
        debug::ledger::unpin(id.as_usize());
        release_weak_id(id);
    }
    #[cfg(feature = "debug-runtime")]
    assert_eq!(debug::ledger::pins_outstanding(), 0, "destroy_set: unbalanced metadata pins");
    drain_to_quiescence();
    // Stable boundary after the external drain: ledger cardinality equals `strong_count` everywhere (hard, via `_hard`).
    #[cfg(feature = "debug-runtime")]
    verify_live_leases();
    guard.commit();
    super::collector::probe_event("destroy_set_exit");
    Ok((reclaim_ns, reclaim_end))
}
