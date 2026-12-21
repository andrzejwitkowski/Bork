//! Collector activation (RFC 0008 §8.4, §9.1, §9.3, §10.2; issue #438).
//!
//! Collection is off unless `BORK_ADAPTIVE_GC` is `tracing`, `rc` or `rc-hybrid` (see `gc_config`). At most one runtime domain per process owns
//! it: the global `bork_gc_pending` flag is shared by every thread, the runtime state is thread-local, and a flag that
//! several domains wrote could lose one domain's work. The owner is the only writer of the flag; every other domain
//! (collection disabled, or another thread) never touches it.
//!
//! The poll never collects in a transient state and never consumes pending work it did not process: every blocked
//! poll returns before `take_work`. A failure after the batch was taken aborts the process (`CollectorGuard`), never
//! continues with a consumed batch.
//!
//! Pending-work events (`CyclePolicy`): E1 a nonzero decrement (`release_strong_internal`), E2 an external lease that
//! became an internal edge without a count change (`register_glue`), E3 (Policy T) the gate flip (`open_gate`).

use std::sync::atomic::{AtomicU64, Ordering};

use super::gc_config::{self, GcConfig, GcMode};
use super::policy::{self, CyclePolicy};
use super::*;

/// Printed before every collector abort.
pub(super) const COLLECTOR_MARKER: &str = "bork: collector aborted:";

/// Identity of the one domain that may collect (0 = none).
static OWNER: AtomicU64 = AtomicU64::new(0);
static NEXT_DOMAIN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// This thread's domain identity (0 = not an owner), a const-initialised mirror of `RuntimeState::domain`.
    /// It exists so a poll can tell "I am not the owner" without touching `RUNTIME`: on a thread that never created a
    /// runtime, touching it would construct one (and claim or abort on `OWNER`). Written in `claim_domain` and
    /// `release_domain` only, both called from `RuntimeState`'s constructor and destructor.
    static DOMAIN_MIRROR: Cell<u64> = const { Cell::new(0) };
    static STATS: Cell<CollectorStats> = const { Cell::new(CollectorStats::ZERO) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CollectorStats {
    /// Polls of the owner domain that reached the collector (EAGER: one per safepoint once the gate is open).
    pub polls: u64,
    /// Polls or forced collections turned away by a borrow, the gate or a destruction in progress.
    pub blocked: u64,
    pub collections: u64,
    pub arenas_destroyed: u64,
}

impl CollectorStats {
    const ZERO: CollectorStats = CollectorStats { polls: 0, blocked: 0, collections: 0, arenas_destroyed: 0 };
}

pub(super) fn stats() -> CollectorStats {
    STATS.with(|s| s.get())
}

fn bump(f: impl FnOnce(&mut CollectorStats)) {
    STATS.with(|s| {
        let mut v = s.get();
        f(&mut v);
        s.set(v);
    });
}

/// Claims collection ownership for a domain that is being created. `None` when collection is disabled for it.
/// A second domain asking while the first lives is a configuration error, not something to arbitrate at run time.
pub(super) fn claim_domain(config: GcConfig) -> Option<u64> {
    if config.mode == GcMode::Off {
        return None;
    }
    let id = NEXT_DOMAIN.fetch_add(1, Ordering::Relaxed);
    // Acquire pairs with the Release store in `release_domain`: the previous owner's flag clear happens-before ours.
    if OWNER.compare_exchange(0, id, Ordering::Acquire, Ordering::Relaxed).is_err() {
        gc_config::fatal("collection is enabled for a single runtime domain per process; another domain already owns it");
    }
    DOMAIN_MIRROR.set(id);
    Some(id)
}

/// Hands collection ownership back when the owner domain is torn down.
///
/// Order matters: the pending flag is cleared while this domain still owns it, THEN `OWNER` is published as 0. After
/// that store another domain may claim ownership and publish its own pending work; nothing here may write the flag
/// again, or it would erase that work.
pub(super) fn release_domain(id: u64) {
    debug_assert_eq!(OWNER.load(Ordering::Relaxed), id, "only the owner releases ownership");
    super::bork_gc_pending.store(0, Ordering::Relaxed);
    #[cfg(test)]
    run_handoff_hook();
    OWNER.store(0, Ordering::Release);
    let _ = DOMAIN_MIRROR.try_with(|m| m.set(0));
}

/// Test hook run between the two stores of `release_domain`, so a test can interleave another thread there.
#[cfg(test)]
pub(super) static HANDOFF_HOOK: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn run_handoff_hook() {
    let hook = HANDOFF_HOOK.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(hook) = hook {
        hook();
    }
}

// Test switch: panic right after `take_work`, to prove the guard aborts instead of unwinding.
#[cfg(test)]
thread_local! {
    pub(super) static PANIC_AFTER_TAKE: Cell<bool> = const { Cell::new(false) };
}

/// `(mirror, RuntimeState::domain)` of the current thread: the two must always agree.
#[cfg(test)]
pub(super) fn domain_view() -> (u64, Option<u64>) {
    (DOMAIN_MIRROR.get(), RUNTIME.with(|r| r.borrow().domain))
}

#[cfg(test)]
pub(super) fn current_owner() -> u64 {
    OWNER.load(Ordering::Acquire)
}

/// Publishes whether the owner domain has work: the ONLY writer of `bork_gc_pending` besides `release_domain`.
/// A domain that is not the owner does nothing, so it can never clear another domain's flag.
/// Call it with no `RUNTIME` borrow held, after anything that can change `has_pending()`.
pub(super) fn sync_pending() {
    if DOMAIN_MIRROR.get() == 0 {
        return;
    }
    RUNTIME.with(|runtime| sync_pending_of(&runtime.borrow()));
}

pub(super) fn sync_pending_of(state: &RuntimeState) {
    if state.domain.is_none() {
        return;
    }
    // EAGER: once the gate is open every safepoint polls (before it the graph is acyclic and there is nothing to find).
    let pending = state.config.mode != GcMode::Off
        && state.backward_seen
        && (state.config.eager || CyclePolicy::has_pending(&state.policy));
    super::bork_gc_pending.store(u8::from(pending), Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    /// `bork_gc_poll` from a generated safepoint: only the owner domain collects.
    Poll,
    /// The test harness (`force_collect`).
    #[cfg_attr(not(test), allow(dead_code))]
    Force,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Collection is disabled for this domain, or another domain owns it.
    NotOwner,
    /// A borrow, a destruction in progress or a drain turned the call away; nothing was consumed.
    Blocked,
    /// The backward gate has not opened; there is nothing to collect.
    PreGate,
    /// Arenas destroyed by this collection.
    Collected(usize),
}

pub(super) fn collector_abort(message: &str) -> ! {
    eprintln!("{COLLECTOR_MARKER} {message}");
    std::process::abort()
}

/// Aborts instead of unwinding. Armed once the preconditions passed; a panic below it (in the analysis, a ledger check
/// or `destroy_set`) would otherwise resume the program with a consumed work batch or a half-collected graph.
struct CollectorGuard;

impl Drop for CollectorGuard {
    fn drop(&mut self) {
        collector_abort("a panic escaped the collector after its work batch was taken");
    }
}

/// The one collection pipeline, shared by the poll and the harness.
pub(super) fn collect_once(entry: Entry) -> Outcome {
    if entry == Entry::Poll {
        let me = DOMAIN_MIRROR.get();
        if me == 0 || OWNER.load(Ordering::Acquire) != me {
            return Outcome::NotOwner;
        }
        bump(|s| s.polls += 1);
    }
    // Any active borrow, shared or exclusive, is a transient protocol state. Probe for an exclusive one and release it
    // at once: `destroy_set` itself aborts on a held borrow, so it must never be entered with one.
    if RUNTIME.with(|runtime| runtime.try_borrow_mut().is_err()) {
        return blocked();
    }
    if !RUNTIME.with(|runtime| runtime.borrow().backward_seen) {
        return Outcome::PreGate;
    }
    // Destruction, an undrained queue and drop glue (which runs inside `bork_arena_pop`/`bork_arena_reset` through
    // `destroy_control`) all set one of these.
    if IN_DESTRUCTION.get() || PENDING.with(|q| !q.borrow().is_empty()) || AWAITING.get() != 0 {
        return blocked();
    }

    let guard = CollectorGuard;
    #[cfg(feature = "debug-runtime")]
    {
        // TE+ against the independent ledger for EVERY Alive arena (members of D or not), hard even under
        // BORK_LEASE_AUDIT=1, before anything is destroyed. `analyze` checks only the members; `run_drops` repeats the
        // per-arena check right before each arena's drops. Cost: debug-only O(|D| + registry entries) per collection.
        let _hard = debug::ledger::HardScope::enter();
        verify_trace_all();
        verify_live_leases();
    }
    let batch = RUNTIME.with(|runtime| CyclePolicy::take_work(&mut runtime.borrow_mut().policy, entry == Entry::Force));
    let full = matches!(batch, policy::Batch::Full);
    #[cfg(test)]
    if PANIC_AFTER_TAKE.get() {
        panic!("test: panic after the work batch was taken");
    }
    let analysis = match policy::analyze_with(batch) {
        Ok(analysis) => analysis,
        Err(e) => collector_abort(&format!("{e:?}")),
    };
    RUNTIME.with(|runtime| CyclePolicy::charge(&mut runtime.borrow_mut().policy, full, analysis.stats));
    if let Err(e) = destroy_set::destroy_set(&analysis.garbage) {
        collector_abort(&format!("destroy_set rejected the collector's own garbage set: {e:?}"));
    }
    sync_pending();
    let destroyed = analysis.garbage.len();
    bump(|s| {
        s.collections += 1;
        s.arenas_destroyed += destroyed as u64;
    });
    std::mem::forget(guard);
    Outcome::Collected(destroyed)
}

fn blocked() -> Outcome {
    bump(|s| s.blocked += 1);
    Outcome::Blocked
}

/// Body of `bork_gc_poll`.
pub(super) fn poll() {
    let _ = collect_once(Entry::Poll);
}

/// Test harness: a Full collection at a stable operation boundary the caller establishes (no open observation under
/// construction, no drain, no borrow). Returns the number of arenas destroyed, `-1` before the gate, `-2` when blocked.
/// It runs the production pipeline; a domain that is not the owner never writes the global pending flag.
#[cfg(test)]
pub(super) fn force_collect() -> i64 {
    match collect_once(Entry::Force) {
        Outcome::Collected(n) => i64::try_from(n).expect("arena count fits i64"),
        Outcome::PreGate => -1,
        Outcome::Blocked => -2,
        Outcome::NotOwner => unreachable!("a forced collection does not need ownership"),
    }
}
