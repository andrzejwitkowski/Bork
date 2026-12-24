//! Collector tests (#438): the poll pipeline, the pending-event contract, EAGER, domain ownership and the level-B
//! differential against an independent model.
//!
//! The model never reads the production trace, `trial` or analysis output: it keeps its own nodes, edges and external
//! leases, applies reference counting itself and computes reachability with a plain BFS. Scheduling is asserted through
//! ordinary non-EAGER safepoints (`safepoint()` replicates the code the compiler emits); `force_collect` is used only
//! to compare an explicit full collection, never to make a missed scheduling event pass.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;

use super::collector::{self, domain_view};
use super::gc_config::{with_config, GcConfig, GcMode};
use super::hint_tests::grow;
use super::id_map::{mix, NEXT_SEED};
use super::policy::CyclePolicy;
use super::policy_tests::{alive, dynamic, object, run, slot_in, Rng};
use super::propagate_tests::{buffer, pad};
use super::rehome_store_tests::{assign, Sequence};
use super::*;
use crate::refs::*;

/// Collection ownership is process-unique, so every test that enables it runs under this lock.
static COLLECTOR_LOCK: Mutex<()> = Mutex::new(());

const OFF: GcConfig = GcConfig::with_mode(GcMode::Off, false);
const TRACING: GcConfig = GcConfig::with_mode(GcMode::Tracing, false);
const EAGER: GcConfig = GcConfig::with_mode(GcMode::Tracing, true);
pub(super) const RC: GcConfig = GcConfig::with_mode(GcMode::Rc, false);
pub(super) const RC_HYBRID: GcConfig = GcConfig::with_mode(GcMode::RcHybrid, false);

pub(super) fn lock() -> std::sync::MutexGuard<'static, ()> {
    COLLECTOR_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` on a fresh thread (fresh runtime) whose domain has configuration `cfg`.
pub(super) fn collector_test(cfg: GcConfig, f: impl FnOnce() + Send + 'static) {
    let _lock = lock();
    run(move || with_config(cfg, f));
}

pub(super) fn flag() -> u8 {
    bork_gc_pending.load(Relaxed)
}

/// Generations settled without an analysis.
pub(super) fn noops() -> u64 {
    collector::memo_stats().noops() + collector::prune_stats().noops()
}

pub(super) fn pending() -> bool {
    RUNTIME.with(|r| CyclePolicy::has_pending(&r.borrow().policy))
}

/// The code the compiler emits at a `CollectionSafepoint`.
pub(super) fn safepoint() {
    if bork_gc_pending.load(Relaxed) != 0 {
        bork_gc_poll();
    }
}

/// The same with the entry point of a compiler that promises every graph hook (§9.6).
pub(super) fn tracked_safepoint() {
    if bork_gc_pending.load(Relaxed) != 0 {
        bork_gc_poll_tracked();
    }
}

/// Ordinary safepoints until the flag clears (bounded): what a running program does.
pub(super) fn settle() {
    for _ in 0..8 {
        if flag() == 0 {
            return;
        }
        bork_gc_poll();
    }
    assert_eq!(flag(), 0, "pending work did not settle");
}

/// A counted handle `from -> to` stored in a registered slot of `from`.
pub(super) unsafe fn handle(from: *mut c_void, to: *mut c_void) -> *mut RefHandle {
    let slot = slot_in(from);
    bork_ref_store_take_adaptive(slot, from, bork_ref_create_adaptive(from, to, object(to)));
    bork_arena_register_ref_drop(from, slot);
    slot
}

/// `a` older, `b` newer; `b -Back-> a` opens the gate; `a`'s creator count is released, `b` keeps its own. A settled
/// poll finds nothing: `b` is held from outside.
pub(super) unsafe fn gated_pair() -> (*mut c_void, *mut c_void) {
    let a = dynamic();
    let b = dynamic();
    handle(b, a);
    assert!(backward_seen());
    bork_arena_release_strong(a);
    settle();
    assert!(alive(a) && alive(b), "b is held from outside, nothing is garbage");
    assert!(!pending());
    (a, b)
}

/// The E2 counterexample: afterwards `a` and `b` are an unreachable cycle, and no count has changed.
unsafe fn make_garbage_by_strong_root() -> (*mut c_void, *mut c_void) {
    let (a, b) = gated_pair();
    bork_arena_register_strong_root(a, b); // b's creator count becomes a's internal edge
    (a, b)
}

// ---- pending-event contract ---------------------------------------------------------------------------------------

#[test]
fn work_is_zero_before_the_gate_and_the_flag_stays_down() {
    collector_test(TRACING, || unsafe {
        let a = dynamic();
        let b = dynamic();
        handle(a, b); // forward edge: no gate
        bork_arena_release_strong(b);
        assert!(!backward_seen());
        assert!(!pending());
        assert_eq!(flag(), 0);
        bork_arena_release_strong(a);
        assert_eq!(flag(), 0);
    });
}

#[test]
fn the_gate_flip_seeds_work_and_publishes_the_flag() {
    collector_test(TRACING, || unsafe {
        let a = dynamic();
        let b = dynamic();
        assert_eq!(flag(), 0);
        handle(b, a);
        assert!(backward_seen());
        assert!(pending(), "a cycle among pre-gate arenas produced no events");
        assert_eq!(flag(), 1);
        settle();
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        settle();
        assert!(!alive(a) && !alive(b));
    });
}

/// E3 alone: an in-flight `Back` handle that is neither stored nor registered, with no counted lease released. It
/// opens the gate and nothing else happens, so no E1 or E2 can be the reason the work is there: `work == 1` exactly.
/// (`the_gate_flip_seeds...` above uses `handle()`, which registers a slot and so also produces E2.)
#[test]
fn the_gate_flip_alone_seeds_work_and_publishes_the_flag() {
    collector_test(TRACING, || unsafe {
        let a = dynamic();
        let b = dynamic();
        assert!(!backward_seen() && !pending() && flag() == 0);
        let mut in_flight = bork_ref_create_adaptive(b, a, object(a)); // b newer than a: a Back lease, gate opens
        assert!(backward_seen());
        assert_eq!(RUNTIME.with(|r| r.borrow().policy.work()), 1, "exactly the E3 seed: no decrement, no internalization happened");
        assert!(pending());
        assert_eq!(flag(), 1);
        settle(); // nothing is garbage: both creator counts are held
        assert!(alive(a) && alive(b));
        bork_ref_drop(&mut in_flight);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        settle();
        assert!(!alive(a) && !alive(b));
    });
}

/// The cycle `a -Strong-> b -Back-> a`, plus `w` (newer than both) holding a real `Weak` handle on `a` in a registered
/// slot. Returns `(a, b, w, ab, weak_slot)`; `ab` is the slot holding `a`'s strong handle on `b`.
unsafe fn cycle_with_weak() -> (*mut c_void, *mut c_void, *mut c_void, *mut RefHandle, *mut RefHandle) {
    let a = dynamic();
    let b = dynamic();
    handle(b, a);
    let ab = handle(a, b);
    let w = dynamic();
    let weak = slot_in(w);
    bork_ref_store_take(weak, w, bork_ref_create(w, a, object(a))); // non-adaptive, w newer: a Weak handle
    assert_eq!((*weak).kind, RefKind::Weak);
    bork_arena_register_ref_drop(w, weak);
    (a, b, w, ab, weak)
}

/// A real `Weak` through the production pipeline: observation before collection, a live observation protecting the
/// cycle, release, collection by an ordinary non-EAGER poll, then `None`, `IsNone`, `Eq` and the control block.
#[test]
fn a_weak_handle_to_a_collected_cycle_reads_none_and_releases_its_control_block() {
    collector_test(TRACING, || unsafe {
        let baseline = control_count();
        let (a, b, w, _ab, weak) = cycle_with_weak();
        // Successful observation of the Weak while the cycle lives: it upgrades, so it pins `a`.
        let early = bork_ref_observe(*weak);
        assert_eq!(early.object, (*weak).object);
        assert_eq!(early.guard, a, "an upgraded Weak pins its target");
        bork_ref_release_observation(early);
        // Successful observation held across collection pins the target arena from outside the graph.
        // It stays alive across the collection, is released explicitly, and its release is an E1 event:
        // an ordinary pending-driven poll then reclaims what it was holding.
        let held = bork_ref_observe(*weak);
        assert_eq!(held.guard, a, "the upgraded Weak observation pins its target");
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        settle();
        assert!(alive(a) && alive(b), "a live Weak observation roots the cycle (residual root)");
        bork_ref_release_observation(held);
        assert_eq!(flag(), 1, "releasing the Weak observation is an E1 event");
        safepoint(); // ordinary, non-EAGER: pending-driven reclamation
        assert!(!alive(a) && !alive(b), "the cycle is collected after the Weak pin goes");
        // The Weak survives the collection and now reads as None, safely.
        assert!(bork_ref_is_none(*weak));
        assert!(bork_ref_is_none_ptr(weak));
        let o = bork_ref_observe(*weak);
        assert!(o.object.is_null() && o.guard.is_null(), "observing a dead Weak yields None");
        bork_ref_release_observation(o); // releasing a None observation is a no-op
        let none = RefHandle::none();
        assert!(bork_ref_equal(*weak, none), "a dead Weak equals None");
        assert!(bork_ref_equal(*weak, *weak));
        assert!(bork_ref_equal(none, *weak));
        assert!(control_count() > baseline + 1, "the weak lease keeps a's control block (and w's)");
        assert!(RUNTIME.with(|r| r.borrow().controls.contains_key(&ArenaId::from_token(a))), "a's control block is still registered");
        // Releasing the Weak (through w's registry drop) frees the last control block of the cycle.
        bork_arena_release_strong(w);
        settle();
        assert!(!RUNTIME.with(|r| r.borrow().controls.contains_key(&ArenaId::from_token(a))), "a's control block leaked");
        assert!(!RUNTIME.with(|r| r.borrow().controls.contains_key(&ArenaId::from_token(b))), "b's control block leaked");
        assert_eq!(control_count(), baseline, "no control block is left behind");
    });
}

/// Registered observation ownership: the observation lives in a slot owned by `w`; destroying `w` releases it through
/// the registry (not through the collector, which never touches observations), and that release is what schedules
/// the collection of the cycle it was protecting. Releasing through the slot first makes the registry drop a no-op (O1).
#[test]
fn a_registered_observation_is_released_by_the_registry_and_that_schedules_the_collection() {
    collector_test(TRACING, || unsafe {
        let baseline = control_count();
        let (a, b, w, ab, _weak) = cycle_with_weak();
        let slot = bork_arena_alloc(w, std::mem::size_of::<RefObservation>(), 8).cast::<RefObservation>();
        slot.write(bork_ref_observe(*ab));
        assert_eq!((*slot).guard, b);
        bork_arena_register_observation_drop(w, slot);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        settle();
        assert!(alive(a) && alive(b), "the registered observation pins b from outside the graph");
        assert!(!pending());
        bork_arena_release_strong(w); // w dies by counts: its registry releases the observation, then its Weak slot
        assert_eq!(flag(), 1, "the registry-driven release is an E1 event");
        safepoint();
        assert!(!alive(a) && !alive(b));
        assert!(!RUNTIME.with(|r| r.borrow().controls.contains_key(&ArenaId::from_token(a))), "the registry also released the Weak");
        assert_eq!(control_count(), baseline);
    });
    // O1: an explicit release through the slot consumes it, the later registry drop releases nothing.
    collector_test(TRACING, || unsafe {
        let (a, b, w, ab, _weak) = cycle_with_weak();
        let slot = bork_arena_alloc(w, std::mem::size_of::<RefObservation>(), 8).cast::<RefObservation>();
        slot.write(bork_ref_observe(*ab));
        bork_arena_register_observation_drop(w, slot);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        settle();
        bork_ref_release_observation_ptr(slot);
        assert!((*slot).guard.is_null(), "the slot was consumed");
        safepoint();
        assert!(!alive(a) && !alive(b));
        bork_arena_release_strong(w); // registry drop of the consumed slot: a no-op, not a double release
    });
}

#[test]
fn a_nonzero_decrement_counts_and_a_release_to_zero_does_not() {
    collector_test(TRACING, || unsafe {
        let _pair = gated_pair();
        let extra = dynamic();
        settle();
        bork_arena_retain_strong(extra);
        assert!(!pending(), "a retain adds a lease, it cannot create garbage");
        bork_arena_release_strong(extra); // 2 -> 1: nonzero
        assert!(pending());
        assert_eq!(flag(), 1);
        settle();
        bork_arena_release_strong(extra); // 1 -> 0: destroyed by counts, not a candidate
        assert!(!alive(extra));
        assert!(!pending());
    });
}

pub(super) unsafe extern "C" fn no_trace(_: *mut c_void, _: *mut c_void) {}
unsafe extern "C" fn no_drop(_: *mut c_void) {}

#[test]
fn registrations_that_internalize_a_lease_count_and_the_others_do_not() {
    collector_test(TRACING, || unsafe {
        let (a, _b) = gated_pair();
        // Opaque traces nothing.
        bork_arena_register_drop(a, object(a), Some(no_drop));
        assert!(!pending());
        assert_eq!(flag(), 0);
        // Enum and BufRefs carry counted leases.
        bork_arena_register_glue(a, object(a), GlueKind::Enum as u32, Some(no_drop), Some(no_trace));
        assert!(pending(), "Enum registration is an internalization point");
        settle();
        let ptr = bork_arena_alloc(a, SLOT_BYTES, 8).cast::<RefHandle>();
        std::ptr::write_bytes(ptr.cast::<u8>(), 0, SLOT_BYTES);
        let header = bork_arena_alloc(a, std::mem::size_of::<BufHeader>(), 8).cast::<BufHeader>();
        header.write(BufHeader { ptr, cap: 1 });
        bork_arena_register_glue(a, header.cast(), GlueKind::BufRefs as u32, Some(bork_buf_drop_refs), None);
        assert!(pending(), "BufRefs registration is an internalization point");
        settle();
    });
}

const SLOT_BYTES: usize = std::mem::size_of::<RefHandle>();

// ---- E2 regression through ordinary, non-EAGER safepoints ---------------------------------------------------------

#[test]
fn register_strong_root_closes_a_cycle_and_the_next_ordinary_safepoint_collects_it() {
    for cfg in [TRACING, RC, RC_HYBRID] {
        collector_test(cfg, || unsafe {
            let (a, b) = make_garbage_by_strong_root();
            assert_eq!(flag(), 1, "the transfer must publish pending work");
            safepoint();
            assert!(!alive(a) && !alive(b));
            assert_eq!(flag(), 0);
        });
    }
}

#[test]
fn adopting_an_in_flight_handle_into_a_registered_slot_closes_a_cycle_the_same_way() {
    for cfg in [TRACING, RC, RC_HYBRID] {
        collector_test(cfg, || unsafe {
            let (a, b) = gated_pair();
            let in_flight = bork_ref_create_adaptive(a, b, object(b)); // external lease on b held by a local
            bork_arena_release_strong(b); // b's creator count goes; the in-flight handle keeps it
            settle();
            assert!(alive(a) && alive(b), "the in-flight handle is an external root");
            let slot = slot_in(a);
            slot.write(in_flight);
            bork_arena_register_ref_drop(a, slot); // the local lease becomes a's internal edge: no count changes
            assert_eq!(flag(), 1, "adoption must publish pending work");
            safepoint();
            assert!(!alive(a) && !alive(b));
        });
    }
}

/// Mutation guard: without the E2 hook the same scenario stays unscheduled. This proves the tests above are not
/// vacuous (they fail exactly when `register_glue` stops notifying the policy).
#[test]
fn without_the_internalize_hook_the_cycle_is_never_scheduled() {
    for cfg in [TRACING, RC, RC_HYBRID] {
        collector_test(cfg, || unsafe {
            tests_hooks::E2_DISABLED.set(true);
            let (a, b) = make_garbage_by_strong_root();
            assert_eq!(flag(), 0);
            safepoint();
            assert!(alive(a) && alive(b), "an ordinary safepoint cannot find it");
            assert_eq!(collector::force_collect(), 2, "only a forced collection finds the cycle");
            tests_hooks::E2_DISABLED.set(false);
        });
    }
}

// ---- fixed cases through the production pipeline ------------------------------------------------------------------

#[test]
fn a_cycle_rooted_at_one_member_is_live_and_collected_after_the_root_goes() {
    // c -Back-> a -Strong-> b -Strong-> c, held from outside only at c.
    collector_test(TRACING, || unsafe {
        let a = dynamic();
        let b = dynamic();
        let c = dynamic();
        handle(a, b);
        handle(b, c);
        handle(c, a);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        settle();
        assert!(alive(a) && alive(b) && alive(c), "c's creator count roots the cycle");
        assert_eq!(collector::force_collect(), 0);
        bork_arena_release_strong(c); // the root goes: a dead cycle that counts cannot see
        assert_eq!(flag(), 1);
        safepoint();
        assert!(!alive(a) && !alive(b) && !alive(c));
    });
}

#[test]
fn a_live_observation_roots_a_cycle_until_it_is_released() {
    collector_test(TRACING, || unsafe {
        let a = dynamic();
        let b = dynamic();
        handle(b, a);
        let ab = handle(a, b);
        bork_arena_release_strong(a);
        let observation = bork_ref_observe(*ab); // pins b from outside the graph
        bork_arena_release_strong(b);
        settle();
        assert!(alive(a) && alive(b), "an observation is a residual root, not an edge");
        bork_ref_release_observation(observation);
        assert_eq!(flag(), 1);
        safepoint();
        assert!(!alive(a) && !alive(b));
    });
}

#[test]
fn a_collected_arena_cannot_be_upgraded_from_a_weak_lease() {
    collector_test(TRACING, || unsafe {
        let (a, b) = make_garbage_by_strong_root();
        bork_arena_retain_weak(a);
        safepoint();
        assert!(!alive(a) && !alive(b));
        assert!(!bork_arena_weak_upgrade(a), "the weak lease keeps the control block, not the arena");
        bork_arena_release_weak(a);
    });
}

#[test]
fn a_collection_releases_the_garbage_members_leases_on_survivors() {
    collector_test(TRACING, || unsafe {
        let (a, b) = gated_pair();
        let survivor = dynamic(); // newer than both
        handle(a, survivor);
        bork_arena_register_strong_root(a, b);
        settle();
        assert!(!alive(a) && !alive(b), "the cycle is gone");
        assert!(alive(survivor), "held by its creator count");
        assert_eq!(bork_arena_strong_count(survivor), 1, "the garbage member's lease on it was released");
        bork_arena_release_strong(survivor);
        assert!(!alive(survivor));
    });
}

#[test]
fn arenas_that_existed_before_the_gate_are_collected_after_it() {
    collector_test(TRACING, || unsafe {
        let early: Vec<_> = (0..4).map(|_| dynamic()).collect();
        handle(early[0], early[1]);
        handle(early[1], early[2]);
        handle(early[2], early[3]);
        handle(early[3], early[0]); // the first backward lease: the gate opens over four existing arenas
        assert!(backward_seen());
        for &n in &early {
            bork_arena_release_strong(n);
        }
        settle();
        assert!(early.iter().all(|&n| !alive(n)));
    });
}

#[test]
fn a_forced_collection_before_the_gate_is_refused_and_a_repeated_one_finds_nothing() {
    collector_test(TRACING, || unsafe {
        let a = dynamic();
        assert_eq!(collector::force_collect(), -1, "before the gate there is nothing to collect");
        let b = dynamic();
        handle(b, a);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        settle();
        assert_eq!(collector::force_collect(), 0);
        assert_eq!(collector::force_collect(), 0);
    });
}

#[test]
fn work_generated_while_garbage_is_destroyed_is_the_next_batch_not_lost() {
    collector_test(TRACING, || unsafe {
        // Garbage cycle {a, b}; `a` also holds a handle on `survivor`, so destroying `a` releases that lease: an E1
        // event produced by the collection itself.
        let (a, b) = gated_pair();
        let survivor = dynamic();
        handle(a, survivor);
        bork_arena_register_strong_root(a, b);
        assert_eq!(flag(), 1);
        bork_gc_poll(); // collects {a, b}
        assert!(!alive(a) && !alive(b) && alive(survivor));
        assert_eq!(flag(), 1, "the drops produced new work: it must survive the poll that caused it");
        bork_gc_poll();
        assert_eq!(flag(), 0);
        bork_arena_release_strong(survivor);
        assert!(!alive(survivor));
    });
}

#[test]
fn a_chain_cycle_is_collected_without_recursion() {
    // The RFC §11.3 chain case is 10^5 arenas. Default/CI cargo test: every arena eagerly allocates a 4 KiB
    // page, so 100_000 arenas need >390 MiB of pages alone and exceed the usual 384 MiB test-process limit.
    // Full size runs only when explicitly opted in via BORK_STRESS_100K=1 (with enough memory); the CI default
    // is 20_000 (and 5_000 in debug-runtime), which a sequential optimized stress run can raise.
    let n: usize = if cfg!(feature = "debug-runtime") {
        5_000
    } else if cfg!(debug_assertions) {
        20_000
    } else if std::env::var_os("BORK_STRESS_100K").is_some() {
        100_000
    } else {
        20_000
    };
    collector_test(TRACING, move || unsafe {
        let nodes: Vec<_> = (0..n).map(|_| dynamic()).collect();
        for i in 0..n {
            handle(nodes[i], nodes[(i + 1) % n]);
        }
        for &node in &nodes {
            bork_arena_release_strong(node);
        }
        settle();
        assert!(nodes.iter().all(|&n| !alive(n)));
    });
}

// ---- blocked polls consume nothing --------------------------------------------------------------------------------

/// A garbage cycle with the flag up: any poll that is allowed to run would collect it.
pub(super) unsafe fn armed() -> (*mut c_void, *mut c_void) {
    let (a, b) = make_garbage_by_strong_root();
    assert_eq!(flag(), 1);
    (a, b)
}

pub(super) fn assert_untouched(a: *mut c_void, b: *mut c_void, what: &str) {
    assert!(alive(a) && alive(b), "{what}: nothing may be destroyed");
    assert_eq!(flag(), 1, "{what}: the flag must stay up");
    assert!(pending(), "{what}: the work batch must not be consumed");
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BlockedSnapshot {
    pub cands: Option<BTreeSet<usize>>,
    pub full_requested: bool,
    pub spent: u64,
    pub budget: u64,
    pub flag: u8,
    pub pending: bool,
    pub collections: u64,
}

pub(super) fn blocked_snapshot() -> BlockedSnapshot {
    let (cands, full_requested, spent, budget) = RUNTIME.with(|r| {
        let p = &r.borrow().policy;
        (p.candidates().map(|v| v.into_iter().map(|id| id.as_usize()).collect()), p.full_requested(), p.spent(), p.budget())
    });
    BlockedSnapshot { cands, full_requested, spent, budget, flag: flag(), pending: pending(), collections: collector::stats().collections }
}

#[test]
fn an_active_shared_borrow_blocks_the_poll() {
    for cfg in [TRACING, RC, RC_HYBRID] {
        collector_test(cfg, move || unsafe {
            let (a, b) = armed();
            let before = collector::stats();
            let snap = blocked_snapshot();
            RUNTIME.with(|r| {
                let _shared = r.borrow();
                bork_gc_poll();
                assert_eq!(collector::force_collect(), -2);
            });
            assert_untouched(a, b, &format!("{cfg:?} shared borrow"));
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} shared borrow mutated policy state");
            assert!(collector::stats().blocked >= before.blocked + 2);
            safepoint();
            assert!(!alive(a) && !alive(b));
        });
    }
}

#[test]
fn an_active_exclusive_borrow_blocks_the_poll_and_never_reaches_destroy_set() {
    for cfg in [TRACING, RC, RC_HYBRID] {
        collector_test(cfg, move || unsafe {
            let (a, b) = armed();
            let snap = blocked_snapshot();
            RUNTIME.with(|r| {
                let _exclusive = r.borrow_mut();
                bork_gc_poll(); // destroy_set would abort on a held borrow: reaching it would kill this test process
                assert_eq!(collector::force_collect(), -2);
            });
            assert_untouched(a, b, &format!("{cfg:?} exclusive borrow"));
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} exclusive borrow mutated policy state");
        });
    }
}

pub(super) unsafe fn assert_blocked_state_preserved(a: *mut c_void, b: *mut c_void, snap: &BlockedSnapshot, what: &str) {
    IN_DESTRUCTION.set(true);
    bork_gc_poll();
    assert_eq!(collector::force_collect(), -2);
    IN_DESTRUCTION.set(false);
    assert_untouched(a, b, &format!("{what} IN_DESTRUCTION"));
    assert_eq!(&blocked_snapshot(), snap, "{what} IN_DESTRUCTION mutated policy state");

    PENDING.with(|q| q.borrow_mut().push_back(Task::Finalize(ArenaId::new(usize::MAX / 2))));
    bork_gc_poll();
    assert_eq!(collector::force_collect(), -2);
    PENDING.with(|q| q.borrow_mut().clear());
    assert_untouched(a, b, &format!("{what} PENDING"));
    assert_eq!(&blocked_snapshot(), snap, "{what} PENDING mutated policy state");

    AWAITING.set(1);
    bork_gc_poll();
    assert_eq!(collector::force_collect(), -2);
    AWAITING.set(0);
    assert_untouched(a, b, &format!("{what} AWAITING"));
    assert_eq!(&blocked_snapshot(), snap, "{what} AWAITING mutated policy state");
}

#[test]
fn destruction_in_progress_an_undrained_queue_and_awaiting_children_block_the_poll() {
    for cfg in [TRACING, RC, RC_HYBRID] {
        collector_test(cfg, move || unsafe {
            let (a, b) = armed();
            let snap = blocked_snapshot();
            assert_blocked_state_preserved(a, b, &snap, &format!("{cfg:?}"));
            safepoint();
            assert!(!alive(a) && !alive(b));
        });
    }
}

static REENTRANT_RAN: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn poll_from_drop_glue(_: *mut c_void) {
    REENTRANT_RAN.store(true, Relaxed);
    bork_gc_poll(); // a poll inside drop glue: the collector must turn it away
}

#[test]
fn a_poll_from_drop_glue_is_turned_away_and_the_pending_work_survives_it() {
    for cfg in [TRACING, RC, RC_HYBRID] {
        collector_test(cfg, move || unsafe {
            let (a, b) = armed();
            let x = dynamic();
            bork_arena_register_drop(x, object(x), Some(poll_from_drop_glue));
            REENTRANT_RAN.store(false, Relaxed);
            let blocked = collector::stats().blocked;
            bork_arena_release_strong(x); // destroy_control -> run_drops -> the glue polls
            assert!(REENTRANT_RAN.load(Relaxed));
            assert!(collector::stats().blocked > blocked, "the reentrant poll was counted as blocked");
            assert_untouched(a, b, &format!("{cfg:?} reentrant poll"));
            safepoint();
            assert!(!alive(a) && !alive(b));
        });
    }
}

#[test]
fn before_the_gate_a_hand_set_flag_is_neither_collected_nor_consumed() {
    for cfg in [TRACING, RC, RC_HYBRID] {
        collector_test(cfg, || unsafe {
            let _a = dynamic();
            bork_gc_pending.store(1, Relaxed);
            let before = collector::stats();
            bork_gc_poll();
            assert_eq!(collector::force_collect(), -1);
            assert_eq!(flag(), 1);
            assert_eq!(collector::stats().collections, before.collections);
            bork_gc_pending.store(0, Relaxed);
        });
    }
}


#[test]
fn a_domain_without_collection_never_touches_the_flag_and_a_non_owner_thread_never_polls() {
    collector_test(TRACING, || unsafe {
        let (a, b) = armed();
        let other = std::thread::spawn(|| {
            with_config(OFF, || {
                let _x = dynamic();
                let before = collector::stats();
                bork_gc_poll(); // not the owner: returns before any state is touched
                assert_eq!(collector::stats(), before);
                // An Off domain that opens its own gate and forces a collection must not write the global flag.
                let p = dynamic();
                let q = dynamic();
                handle(q, p);
                handle(p, q);
                bork_arena_release_strong(p);
                bork_arena_release_strong(q);
                assert_eq!(flag(), 1, "the owner's flag is not ours to change");
                assert_eq!(collector::force_collect(), 2);
                assert_eq!(flag(), 1, "a forced collection in Off mode left the owner's flag alone");
                assert_eq!(domain_view(), (0, None));
            })
        });
        other.join().unwrap();
        assert_untouched(a, b, "other domain");
    });
}

#[test]
fn off_mode_keeps_the_flag_down_and_eager_without_collection_is_a_no_op() {
    for eager in [false, true] {
        collector_test(GcConfig::with_mode(GcMode::Off, eager), move || unsafe {
            let a = dynamic();
            let b = dynamic();
            handle(b, a); // the gate opens in the policy, but there is no owner
            bork_arena_release_strong(a);
            bork_arena_release_strong(b);
            assert_eq!(flag(), 0);
            let before = collector::stats();
            for _ in 0..5 {
                safepoint();
                bork_gc_poll();
            }
            assert_eq!(collector::stats(), before, "a disabled domain never reaches the collector");
            assert_eq!(domain_view(), (0, None));
        });
    }
}

// ---- EAGER ---------------------------------------------------------------------------------------------------------

#[test]
fn eager_polls_at_every_safepoint_once_the_gate_is_open_and_not_before() {
    collector_test(EAGER, || unsafe {
        let a = dynamic();
        let b = dynamic();
        let base = collector::stats().polls;
        for _ in 0..10 {
            safepoint();
        }
        assert_eq!(collector::stats().polls, base, "before the gate EAGER does not publish");
        assert_eq!(flag(), 0);
        handle(b, a);
        assert_eq!(flag(), 1, "EAGER keeps the flag up once the gate is open");
        let base = collector::stats().polls;
        for _ in 0..10 {
            safepoint();
        }
        assert_eq!(collector::stats().polls, base + 10, "every safepoint reaches the poll, with or without pending work");
        assert_eq!(flag(), 1);
    });
}

#[test]
fn without_eager_the_flag_follows_the_pending_work_only() {
    collector_test(TRACING, || unsafe {
        let _pair = gated_pair();
        let base = collector::stats().polls;
        for _ in 0..10 {
            safepoint();
        }
        assert_eq!(collector::stats().polls, base, "nothing is pending, so no safepoint polls");
    });
}

// ---- domain ownership ----------------------------------------------------------------------------------------------

#[test]
fn the_thread_mirror_always_agrees_with_the_runtime_state() {
    collector_test(TRACING, || {
        let _ = unsafe { dynamic() };
        let (mirror, domain) = domain_view();
        assert_ne!(mirror, 0);
        assert_eq!(Some(mirror), domain);
        assert_eq!(collector::current_owner(), mirror);
    });
    collector_test(OFF, || {
        let _ = unsafe { dynamic() };
        assert_eq!(domain_view(), (0, None));
    });
}

#[test]
fn ownership_is_handed_over_between_threads_that_do_not_overlap() {
    let _lock = lock();
    for _ in 0..3 {
        std::thread::spawn(|| {
            with_config(TRACING, || unsafe {
                let _ = armed();
            });
        })
        .join()
        .unwrap();
        assert_eq!(collector::current_owner(), 0, "the owner released ownership at teardown");
        assert_eq!(flag(), 0, "and left no stale flag behind");
    }
}

/// The deterministic interleaving: the old owner is parked between the two stores of its hand-off, and a second domain
/// claims ownership and publishes pending work at the earliest moment the code allows. Whatever order the stores have,
/// the new owner's flag must survive the old owner finishing its teardown. With the stores reversed the late clear erases
/// it, so this test fails (the mutation check is recorded in the PR).
#[test]
fn a_new_owners_pending_work_survives_the_old_owners_teardown() {
    use std::sync::mpsc::channel;
    use std::sync::Arc;
    let _lock = lock();
    let (reached_tx, reached_rx) = channel::<()>();
    let (resume_tx, resume_rx) = channel::<()>();
    let (reached_tx, resume_rx) = (Mutex::new(reached_tx), Mutex::new(resume_rx));
    let fired = AtomicBool::new(false);
    *collector::HANDOFF_HOOK.lock().unwrap() = Some(Arc::new(move || {
        if fired.swap(true, Relaxed) {
            return; // only the first teardown parks
        }
        reached_tx.lock().unwrap().send(()).unwrap();
        resume_rx.lock().unwrap().recv().unwrap();
    }));
    let old = std::thread::spawn(|| {
        with_config(TRACING, || unsafe {
            let _ = armed();
        });
        // the thread ends here: RuntimeState::drop -> release_domain -> hook
    });
    reached_rx.recv().unwrap(); // the old owner is parked between its two stores
    let released = collector::current_owner() == 0;
    let publish = |ready: Option<std::sync::mpsc::Sender<()>>, wait: Option<std::sync::mpsc::Receiver<()>>| {
        std::thread::spawn(move || {
            with_config(TRACING, || unsafe {
                let a = dynamic();
                let b = dynamic();
                handle(b, a);
                assert_eq!(flag(), 1, "the new owner published pending work");
                if let Some(ready) = ready {
                    ready.send(()).unwrap();
                }
                if let Some(wait) = wait {
                    wait.recv().unwrap();
                }
                flag()
            })
        })
    };
    let seen = if released {
        // The owner is already published as 0 while the old teardown is still running: claim now, report after it ends.
        let (up_tx, up_rx) = channel();
        let (down_tx, down_rx) = channel();
        let claimant = publish(Some(up_tx), Some(down_rx));
        up_rx.recv().unwrap();
        resume_tx.send(()).unwrap();
        old.join().unwrap();
        down_tx.send(()).unwrap();
        claimant.join().unwrap()
    } else {
        // The owner is still held, so nobody can claim yet: finish the old teardown, then claim.
        resume_tx.send(()).unwrap();
        old.join().unwrap();
        publish(None, None).join().unwrap()
    };
    *collector::HANDOFF_HOOK.lock().unwrap() = None;
    assert_eq!(seen, 1, "the new owner's pending flag was erased by the old owner's teardown (ownership released first: {released})");
}

// ---- level B: operation sequences against an independent model -----------------------------------------------------

pub(super) struct Sim {
    pub(super) exists: Vec<bool>,
    creator: Vec<bool>,
    obs: Vec<usize>,
    /// `(from, to, is_root)`.
    edges: Vec<Option<(usize, usize, bool)>>,
    /// Weak handles `(from, to)`: uncounted by construction — no rc, no reachability edge, no root.
    /// The handle dies with its owner and reads `None` once the target arena is gone (by RC or collection).
    weaks: Vec<Option<(usize, usize)>>,
    /// Weak entries cleared because their owner was destroyed by ordinary RC cascade.
    rc_owner_weaks_lost: u64,
    /// Weak entries cleared because their owner was destroyed by collection.
    collected_owner_weaks_lost: u64,
    gate: bool,
}

impl Sim {
    fn rc(&self, i: usize) -> usize {
        usize::from(self.creator[i]) + self.obs[i] + self.edges.iter().flatten().filter(|e| e.1 == i).count()
    }

    fn live(&self) -> BTreeSet<usize> {
        let mut live: BTreeSet<usize> = (0..self.exists.len()).filter(|&i| self.exists[i] && (self.creator[i] || self.obs[i] > 0)).collect();
        let mut work: Vec<usize> = live.iter().copied().collect();
        while let Some(v) = work.pop() {
            for &(from, to, _) in self.edges.iter().flatten() {
                if from == v && live.insert(to) {
                    work.push(to);
                }
            }
        }
        live
    }

    fn garbage(&self) -> BTreeSet<usize> {
        let live = self.live();
        (0..self.exists.len()).filter(|&i| self.exists[i] && !live.contains(&i)).collect()
    }

    /// Reference-count destruction of `start` and everything its destruction releases down to zero.
    fn cascade(&mut self, start: usize) {
        let mut work = vec![start];
        while let Some(i) = work.pop() {
            if self.exists[i] && self.rc(i) == 0 {
                self.exists[i] = false;
                for e in self.edges.iter_mut() {
                    if let Some((from, to, _)) = *e {
                        if from == i {
                            *e = None;
                            work.push(to);
                        }
                    }
                }
                for w in self.weaks.iter_mut() {
                    // The owner arena is being destroyed by counts: its registered Weak drops already ran in
                    // the runtime, so the World-side slot pointer is stale from here on.
                    if matches!(w, Some((from, _)) if *from == i) {
                        *w = None;
                        self.rc_owner_weaks_lost += 1;
                    }
                }
            }
        }
    }

    /// A full collection: every existing arena not reachable from an external lease goes, with its edges.
    fn collect(&mut self) -> usize {
        let garbage = self.garbage();
        for &g in &garbage {
            self.exists[g] = false;
            for e in self.edges.iter_mut() {
                if matches!(e, Some((from, _, _)) if *from == g) {
                    *e = None;
                }
            }
            for w in self.weaks.iter_mut() {
                if matches!(w, Some((from, _)) if *from == g) {
                    *w = None;
                    self.collected_owner_weaks_lost += 1;
                }
            }
        }
        garbage.len()
    }
}

pub(super) struct World {
    pub(super) nodes: Vec<*mut c_void>,
    slots: Vec<Option<*mut RefHandle>>,
    /// The object pointer the TEST allocated for each handle: what an observation must report.
    objects: Vec<*mut c_void>,
    /// Weak handles in the same numbering as `edges` (`None` in the strong list): `(slot, object)`.
    /// Kept in sync with `sim.weaks` by `sync_weak_handles` after every model mutation that can destroy
    /// an owner by ordinary RC (`cascade`) or by collection (`collect`): an entry is `Some` iff the
    /// model still has the Weak, which is exactly when the slot storage is still live.
    weak_handles: Vec<Option<(*mut RefHandle, *mut c_void)>>,
    observations: Vec<Option<(usize, RefObservation)>>,
    stats: WeakStats,
    /// Polls that ran a real analysis while the model had garbage.
    reclaiming_polls: u64,
    /// How `store_at` assigns: as the conversion of a local `ArenaRef` (#526), or a new handle straight into the slot.
    conversion: Option<Sequence>,
    pub(super) sim: Sim,
}

/// Aggregate Level-B Weak coverage (asserted by `random_operation_sequences_match_the_independent_model`).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct WeakStats {
    created: u64,
    observed_live: u64,
    observed_expired: u64,
    owner_rc_destroyed: u64,
    owner_collected: u64,
}

impl World {
    pub(super) fn new() -> Self {
        Self { nodes: Vec::new(), slots: Vec::new(), objects: Vec::new(), weak_handles: Vec::new(), observations: Vec::new(), stats: WeakStats::default(), reclaiming_polls: 0, conversion: None, sim: Sim { exists: vec![], creator: vec![], obs: vec![], edges: vec![], weaks: vec![], rc_owner_weaks_lost: 0, collected_owner_weaks_lost: 0, gate: false } }
    }

    /// Drop every `World` Weak slot whose model entry is gone. The slot storage lives in the owner
    /// arena; once the model has destroyed that owner (by RC cascade or by collection) the registered
    /// drop has already run and the pointer is stale. Never dereference a stale slot.
    fn sync_weak_handles(&mut self) {
        for (k, slot) in self.weak_handles.iter_mut().enumerate() {
            if slot.is_some() && self.sim.weaks.get(k).copied().flatten().is_none() {
                *slot = None;
            }
        }
    }

    pub(super) unsafe fn new_node(&mut self) {
        self.nodes.push(dynamic());
        self.sim.exists.push(true);
        self.sim.creator.push(true);
        self.sim.obs.push(0);
        self.check("new_node");
    }

    pub(super) unsafe fn add_handle(&mut self, from: usize, to: usize) {
        let (a, t) = (self.nodes[from], self.nodes[to]);
        let obj = object(t);
        let slot = slot_in(a);
        bork_ref_store_take_adaptive(slot, a, bork_ref_create_adaptive(a, t, obj));
        bork_arena_register_ref_drop(a, slot);
        self.sim.edges.push(Some((from, to, false)));
        self.slots.push(Some(slot));
        self.objects.push(obj);
        self.weak_handles.push(None);
        self.sim.weaks.push(None);
        self.sim.gate |= from > to;
        self.check("add_handle");
    }

    /// A real Weak: `from` newer than `to`, non-adaptive create, registered slot. Contributes nothing
    /// to the model's rc or reachability; observing it while the target lives adds one observation pin
    /// (modelled as `obs`), observing it after the target is gone yields the null observation.
    unsafe fn add_weak(&mut self, from: usize, to: usize) {
        assert!(from > to, "a Weak needs a newer owner (non-adaptive classification)");
        assert!(self.sim.exists[from] && self.sim.exists[to], "add_weak on a dead arena");
        let (a, t) = (self.nodes[from], self.nodes[to]);
        let obj = object(t);
        let slot = slot_in(a);
        bork_ref_store_take(slot, a, bork_ref_create(a, t, obj));
        assert_eq!((*slot).kind, RefKind::Weak);
        bork_arena_register_ref_drop(a, slot);
        self.sim.edges.push(None);
        self.slots.push(None);
        self.objects.push(obj);
        self.weak_handles.push(Some((slot, obj)));
        self.sim.weaks.push(Some((from, to)));
        self.stats.created += 1;
        self.check("add_weak");
    }

    unsafe fn observe_weak(&mut self, k: usize) -> bool {
        self.sync_weak_handles();
        let (slot, obj) = self.weak_handles[k].expect("live weak handle");
        let (_, to) = self.sim.weaks[k].expect("live weak in model");
        let o = bork_ref_observe(*slot);
        let lived = self.sim.exists[to];
        if lived {
            self.stats.observed_live += 1;
            assert_eq!(o.object, obj, "weak observation object");
            assert_eq!(o.guard, self.nodes[to], "weak observation pins its target");
            let before = self.sim.rc(to);
            self.observations.push(Some((to, o)));
            self.sim.obs[to] += 1;
            assert_eq!(bork_arena_strong_count(self.nodes[to]), before + 1, "an upgraded Weak adds exactly one lease");
        } else {
            self.stats.observed_expired += 1;
            assert!(o.object.is_null() && o.guard.is_null(), "observing a collected Weak yields None");
            bork_ref_release_observation(o);
        }
        self.check("observe_weak");
        lived
    }

    unsafe fn drop_weak(&mut self, k: usize) {
        self.sync_weak_handles();
        let (slot, _) = self.weak_handles[k].take().expect("live weak handle (owner alive, model entry present)");
        bork_ref_drop(slot);
        self.sim.weaks[k] = None;
        self.check("drop_weak");
    }

    unsafe fn register_root(&mut self, from: usize, to: usize) {
        bork_arena_register_strong_root(self.nodes[from], self.nodes[to]);
        self.sim.creator[to] = false;
        self.sim.edges.push(Some((from, to, true)));
        self.slots.push(None);
        self.objects.push(std::ptr::null_mut());
        self.weak_handles.push(None);
        self.sim.weaks.push(None);
        self.check("register_root");
    }

    pub(super) unsafe fn release_creator(&mut self, i: usize) {
        bork_arena_release_strong(self.nodes[i]);
        self.sim.creator[i] = false;
        self.sim.cascade(i);
        self.sync_weak_handles();
        self.check("release_creator");
    }

    unsafe fn drop_slot(&mut self, k: usize) {
        bork_ref_drop(self.slots[k].unwrap());
        let (_, to, _) = self.sim.edges[k].take().unwrap();
        self.sim.cascade(to);
        self.sync_weak_handles();
        self.check("drop_slot");
    }

    unsafe fn observe(&mut self, k: usize) {
        let (_, to, _) = self.sim.edges[k].unwrap();
        let o = bork_ref_observe(*self.slots[k].unwrap());
        // The outcome is checked against the model, not assumed: a live target yields exactly the object the test
        // allocated and a guard that pins exactly the target arena.
        assert!(self.sim.exists[to], "observing through a live handle: its target exists");
        assert_eq!(o.object, self.objects[k], "observation object");
        assert_eq!(o.guard, self.nodes[to], "observation guard pins the target");
        let before = self.sim.rc(to);
        self.observations.push(Some((to, o)));
        self.sim.obs[to] += 1;
        assert_eq!(bork_arena_strong_count(self.nodes[to]), before + 1, "an observation adds exactly one lease");
        self.check("observe");
    }

    unsafe fn release_observation(&mut self, j: usize) {
        let (to, o) = self.observations[j].take().unwrap();
        bork_ref_release_observation(o);
        self.sim.obs[to] -= 1;
        self.sim.cascade(to);
        self.sync_weak_handles();
        self.check("release_observation");
    }

    /// Ordinary safepoints until the flag is down: each one collects exactly when the flag is up, and `check` ties the
    /// flag (and R's candidate coverage) to existing garbage. Settling matters: later events must not be hidden by work
    /// that is still pending.
    pub(super) unsafe fn safepoint(&mut self) {
        for k in 0..4 {
            let was_up = flag() == 1;
            let settled = || collector::stats().collections + noops();
            let (before, settled_before, noops_before) = (collector::stats(), settled(), noops());
            tracked_safepoint();
            let after = collector::stats();
            if was_up {
                assert!(self.sim.gate, "the flag is never up before the gate");
                assert_eq!(after.blocked, before.blocked, "poll {k}: safepoint at stable boundary must not be blocked");
                assert_eq!(settled(), settled_before + 1, "poll {k}: pending flag must settle exactly one generation");
                let garbage = self.sim.collect();
                if noops() > noops_before {
                    assert_eq!(garbage, 0, "poll {k}: a no-op with garbage in the model");
                } else if garbage > 0 {
                    self.reclaiming_polls += 1;
                }
                self.sync_weak_handles();
                // Completeness of the executed poll and CI for the next generation. (Does not unconditionally assert
                // `!full_requested()`: destruction may have overflowed the new generation; see Annex v6 §11.2.)
                self.check(&format!("poll {k}"));
            } else {
                assert_eq!(settled(), settled_before, "poll {k}: no collection without pending flag");
            }
            if flag() == 0 {
                break;
            }
        }
    }

    /// One safepoint under any K and WORK: the model collects when the runtime settled a generation.
    unsafe fn poll(&mut self) {
        let settled = || collector::stats().collections + noops();
        let before = settled();
        tracked_safepoint();
        if settled() > before {
            self.sim.collect();
            self.sync_weak_handles();
        }
        self.check("poll");
    }

    unsafe fn force(&mut self) -> (i64, bool) {
        let before = collector::stats();
        let r = collector::force_collect();
        let after = collector::stats();
        let executed = if self.sim.gate {
            assert_eq!(after.collections, before.collections + 1, "forced collection must execute");
            assert_eq!(r, self.sim.collect() as i64, "forced collection count");
            self.sync_weak_handles();
            true
        } else {
            assert_eq!(r, -1);
            assert_eq!(after.collections, before.collections, "pre-gate force must not execute");
            assert!(self.sim.garbage().is_empty(), "no garbage can exist before the gate");
            false
        };
        self.check("force");
        (r, executed)
    }

    pub(super) unsafe fn check(&self, what: &str) {
        for (i, &node) in self.nodes.iter().enumerate() {
            assert_eq!(alive(node), self.sim.exists[i], "{what}: node {i} existence");
            if self.sim.exists[i] {
                assert_eq!(bork_arena_strong_count(node), self.sim.rc(i), "{what}: node {i} strong count");
            }
        }
        // World Weak slots must track model ownership exactly: a stale slot pointer is a use-after-free waiting to happen.
        assert_eq!(self.weak_handles.len(), self.sim.weaks.len(), "{what}: weak bookkeeping length");
        for (k, slot) in self.weak_handles.iter().enumerate() {
            let model = self.sim.weaks[k];
            assert_eq!(slot.is_some(), model.is_some(), "{what}: weak {k} World/model desync (slot={} model={model:?})", slot.is_some());
            if let (Some((ptr, _)), Some((from, _))) = (slot, model) {
                assert!(!ptr.is_null(), "{what}: weak {k} null slot");
                assert!(self.sim.exists[from], "{what}: weak {k} owner {from} is dead in the model but the slot survived");
            }
        }
        let garbage = self.sim.garbage();
        // Policy R coverage invariant (CI), checked independently of `full_requested()` using only the model graph.
        if let Some(tokens) = RUNTIME.with(|r| r.borrow().policy.candidates()) {
            let index: HashMap<usize, usize> = self.nodes.iter().enumerate().map(|(i, n)| (n.addr(), i)).collect();
            let mut cov: BTreeSet<usize> = BTreeSet::new();
            let mut work: Vec<usize> = Vec::new();
            for id in tokens {
                if let Some(&idx) = index.get(&id.as_usize()) {
                    if self.sim.exists[idx] && cov.insert(idx) {
                        work.push(idx);
                    }
                }
            }
            while let Some(v) = work.pop() {
                for &(from, to, _) in self.sim.edges.iter().flatten() {
                    if from == v && self.sim.exists[to] && cov.insert(to) {
                        work.push(to);
                    }
                }
            }
            assert!(garbage.is_subset(&cov), "{what}: CI violated: garbage={garbage:?} not subset of ForwardClosure(candidates)={cov:?}");
        }
        if self.sim.gate {
            if !garbage.is_empty() {
                assert_eq!(flag(), 1, "{what}: garbage {garbage:?} exists but no pending work is published");
            }
        } else {
            assert!(garbage.is_empty(), "{what}: garbage before the gate");
        }
    }

    /// Releases every observation and creator count, then one forced collection for what only a collector can free.
    pub(super) unsafe fn tear_down(&mut self, what: &str) {
        for j in 0..self.observations.len() {
            if self.observations[j].is_some() {
                self.release_observation(j);
                self.check(&format!("{what} teardown obs {j}"));
            }
        }
        for k in 0..self.weak_handles.len() {
            self.sync_weak_handles();
            if self.weak_handles[k].is_some() {
                self.drop_weak(k);
                self.check(&format!("{what} teardown weak {k}"));
            }
        }
        for i in 0..self.nodes.len() {
            if self.sim.exists[i] && self.sim.creator[i] {
                self.release_creator(i);
                self.check(&format!("{what} teardown creator {i}"));
            }
        }
        self.force();
        self.check(&format!("{what} final"));
        assert!(self.sim.exists.iter().all(|e| !e), "{what}: everything must be gone");
        RUNTIME.with(|r| {
            let r = r.borrow();
            assert!(
                !r.controls.values().any(|c| c.state == ArenaState::Alive && matches!(c.mode, ArenaMode::DynamicFree | ArenaMode::DynamicScoped)),
                "{what}: arenas leaked"
            );
        });
    }

    fn live_vec(&self) -> Vec<usize> {
        self.sim.live().into_iter().collect()
    }

    /// Surviving arena indices read directly from runtime state (for runtime↔runtime differential checks).
    fn runtime_live(&self) -> Vec<usize> {
        (0..self.nodes.len()).filter(|&i| alive(self.nodes[i])).collect()
    }

    fn handle_edges_from_live(&self) -> Vec<usize> {
        let live = self.sim.live();
        (0..self.sim.edges.len()).filter(|&k| matches!(self.sim.edges[k], Some((f, _, false)) if live.contains(&f))).collect()
    }

    fn weak_handles_from_live(&self) -> Vec<usize> {
        let live = self.sim.live();
        (0..self.weak_handles.len()).filter(|&k| matches!(self.weak_handles[k], Some(_)) && matches!(self.sim.weaks.get(k), Some(Some((f, _))) if live.contains(f))).collect()
    }
}

struct SeqRun {
    weak: WeakStats,
    /// `(pick, args, observation_outcome)` recorded per step (empty args when the branch was a no-op).
    ops: Vec<(u64, Vec<usize>, Option<bool>)>,
    /// `(step, survivors)` for actually executed Full collections after the gate opened (branch `94..=99`).
    fulls: Vec<(usize, Vec<usize>)>,
    pre_gate_force_attempts: u64,
    post_gate_collections: u64,
    noops: u64,
    reclaiming_polls: u64,
}

unsafe fn run_sequence(seed: u64, steps: usize) -> SeqRun {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut w = World::new();
    let start_collections = collector::stats().collections;
    let mut ops = Vec::with_capacity(steps);
    let mut fulls = Vec::new();
    let mut pre_gate_force_attempts = 0u64;
    for step in 0..steps {
        let live = w.live_vec();
        let pick = rng.below(100);
        let what = format!("seed {seed} step {step} op {pick}");
        let mut args = Vec::new();
        let mut obs = None;
        match pick {
            // Disjoint ranges (the Weak branch must not be shadowed by node creation).
            0..=9 if w.nodes.len() < 12 => {
                args.push(w.nodes.len());
                w.new_node();
            }
            10..=19 if live.len() >= 2 => {
                // Real Weak: newer owner -> older arena. No counted edge; observation outcomes compared to model.
                let (from, to) = (live[rng.below(live.len())], live[rng.below(live.len())]);
                if from > to {
                    args.extend([from, to]);
                    w.add_weak(from, to);
                }
            }
            20..=29 if live.len() >= 2 => {
                let (from, to) = (live[rng.below(live.len())], live[rng.below(live.len())]);
                if from != to {
                    args.extend([from, to]);
                    w.add_handle(from, to);
                }
            }
            // A cycle through 2..=4 live nodes: forward edges in id order and one backward edge closing it.
            30..=39 if live.len() >= 2 => {
                let k = 2 + rng.below(3.min(live.len() - 1));
                let mut ring: Vec<usize> = Vec::new();
                while ring.len() < k {
                    let n = live[rng.below(live.len())];
                    if !ring.contains(&n) {
                        ring.push(n);
                    }
                }
                ring.sort_unstable();
                args.extend_from_slice(&ring);
                for pair in ring.windows(2) {
                    w.add_handle(pair[0], pair[1]);
                }
                w.add_handle(ring[k - 1], ring[0]);
            }
            40..=46 if live.len() >= 2 => {
                let (from, to) = (live[rng.below(live.len())], live[rng.below(live.len())]);
                if from < to && w.sim.creator[to] {
                    args.extend([from, to]);
                    w.register_root(from, to);
                }
            }
            47..=66 if !live.is_empty() => {
                let i = live[rng.below(live.len())];
                if w.sim.creator[i] {
                    args.push(i);
                    w.release_creator(i);
                }
            }
            67..=72 => {
                let ks = w.handle_edges_from_live();
                if !ks.is_empty() {
                    let k = ks[rng.below(ks.len())];
                    args.push(k);
                    w.drop_slot(k);
                }
            }
            73..=74 => {
                let ks = w.handle_edges_from_live();
                if !ks.is_empty() {
                    let k = ks[rng.below(ks.len())];
                    args.push(k);
                    w.observe(k);
                    obs = Some(true);
                }
            }
            75..=76 => {
                let ks = w.weak_handles_from_live();
                if !ks.is_empty() {
                    let k = ks[rng.below(ks.len())];
                    args.push(k);
                    obs = Some(w.observe_weak(k));
                }
            }
            77..=81 => {
                let js: Vec<usize> = (0..w.observations.len()).filter(|&j| w.observations[j].is_some()).collect();
                if !js.is_empty() {
                    let j = js[rng.below(js.len())];
                    args.push(j);
                    w.release_observation(j);
                }
            }
            82..=89 => w.safepoint(), // settles
            // A net-zero visit of a settled graph: what a certificate is for.
            90..=93 => {
                w.safepoint();
                let ks = w.handle_edges_from_live();
                if !ks.is_empty() {
                    let k = ks[rng.below(ks.len())];
                    args.push(k);
                    for _ in 0..2 {
                        w.observe(k);
                        w.release_observation(w.observations.len() - 1);
                        w.safepoint();
                    }
                }
            }
            94..=99 => {
                let (_, executed) = w.force();
                if executed {
                    fulls.push((step, w.runtime_live()));
                } else {
                    pre_gate_force_attempts += 1;
                }
            }
            _ => {}
        }
        ops.push((pick as u64, args, obs));
        w.check(&what);
    }
    // Quiesce through ordinary safepoints only: the pending protocol alone must reach the model's final state.
    for _ in 0..8 {
        if flag() == 0 {
            break;
        }
        w.safepoint();
        w.check(&format!("seed {seed} quiesce"));
    }
    let post_gate_collections = collector::stats().collections - start_collections;
    assert!(w.sim.garbage().is_empty(), "seed {seed}: pending-driven collection left garbage {:?}", w.sim.garbage());
    let weak = WeakStats {
        owner_rc_destroyed: w.sim.rc_owner_weaks_lost,
        owner_collected: w.sim.collected_owner_weaks_lost,
        ..w.stats
    };
    w.tear_down(&format!("seed {seed}"));
    assert_eq!(tests_hooks::ORACLE_SKIPPED.get(), 0, "seed {seed}: a collection escaped the oracle");
    let (noops, reclaiming_polls) = (noops(), w.reclaiming_polls);
    SeqRun { weak, ops, fulls, pre_gate_force_attempts, post_gate_collections, noops, reclaiming_polls }
}

fn assert_weak_coverage(label: &str, total: WeakStats) {
    assert!(total.created > 0, "{label}: no Weak was ever created in 300 seeds: {total:?}");
    assert!(total.observed_live > 0, "{label}: no successful Weak observation in 300 seeds: {total:?}");
    assert!(total.observed_expired > 0, "{label}: no expired Weak observation in 300 seeds: {total:?}");
    assert!(total.owner_rc_destroyed > 0, "{label}: no Weak owner destroyed by ordinary RC in 300 seeds: {total:?}");
    assert!(total.owner_collected > 0, "{label}: no Weak owner destroyed by collection in 300 seeds: {total:?}");
}

impl WeakStats {
    fn add(&mut self, other: WeakStats) {
        self.created += other.created;
        self.observed_live += other.observed_live;
        self.observed_expired += other.observed_expired;
        self.owner_rc_destroyed += other.owner_rc_destroyed;
        self.owner_collected += other.owner_collected;
    }
}

#[derive(Default, Debug)]
struct DiffCoverage {
    pre_gate_force_attempts: u64,
    post_gate_collections: u64,
    compared_fulls: u64,
    skipped_diverged: u64,
    noops: u64,
    reclaiming_polls: u64,
    weak: WeakStats,
}

#[test]
fn random_operation_sequences_match_the_independent_model() {
    let _lock = lock();
    let mut t_total = WeakStats::default();
    let mut rc_cov = DiffCoverage::default();
    let mut hyb_cov = DiffCoverage::default();
    for seed in 1..=300u64 {
        let t = run(move || with_config(TRACING, || unsafe { run_sequence(seed, 60) }));
        t_total.add(t.weak);
        for (label, cfg, cov) in [("rc", RC, &mut rc_cov), ("rc-hybrid", RC_HYBRID, &mut hyb_cov)] {
            let r = run(move || with_config(cfg, || unsafe { run_sequence(seed, 60) }));
            cov.weak.add(r.weak);
            cov.pre_gate_force_attempts += r.pre_gate_force_attempts;
            cov.post_gate_collections += r.post_gate_collections;
            cov.noops += r.noops;
            cov.reclaiming_polls += r.reclaiming_polls;
            for (step, r_surv) in &r.fulls {
                if r.ops[..=*step] == t.ops[..=*step] {
                    let (_, t_surv) = t.fulls.iter().find(|(s, _)| s == step).unwrap_or_else(|| {
                        panic!("seed {seed} {label} step {step}: matching ops prefix must also execute Full in T");
                    });
                    assert_eq!(r_surv, t_surv, "seed {seed} {label} step {step}");
                    cov.compared_fulls += 1;
                } else {
                    cov.skipped_diverged += 1;
                }
            }
        }
    }
    // Aggregate Weak coverage across every policy.
    assert_weak_coverage("tracing", t_total);
    assert_weak_coverage("rc", rc_cov.weak);
    assert_weak_coverage("rc-hybrid", hyb_cov.weak);
    // Nonzero differential and post-gate collection coverage for both R policies.
    assert!(rc_cov.compared_fulls > 0, "no comparable Full for rc: {rc_cov:?}");
    assert!(hyb_cov.compared_fulls > 0, "no comparable Full for rc-hybrid: {hyb_cov:?}");
    assert!(rc_cov.post_gate_collections > 0, "no post-gate collections for rc: {rc_cov:?}");
    assert!(hyb_cov.post_gate_collections > 0, "no post-gate collections for rc-hybrid: {hyb_cov:?}");
    for (label, cov) in [("rc", &rc_cov), ("rc-hybrid", &hyb_cov)] {
        assert!(cov.noops > 0, "no certified no-op for {label}: {cov:?}");
        assert!(cov.reclaiming_polls > 0, "no analysis with garbage for {label}: {cov:?}");
    }
    eprintln!("level-B Weak coverage (tracing): {t_total:?}");
    eprintln!("level-B diff coverage (rc): {rc_cov:?}");
    eprintln!("level-B diff coverage (rc-hybrid): {hyb_cov:?}");
}


// ---- level B with containers: the owner hint (#512) -------------------------------------------------------------------

/// A registered buffer of `owner`; `edges[i]` is the model edge in slot `i`, possibly gone since.
struct Container {
    owner: usize,
    ptr: *mut RefHandle,
    edges: Vec<Option<usize>>,
}

impl World {
    /// Books a counted edge the runtime has already stored in `slot`.
    fn book(&mut self, from: usize, to: usize, slot: *mut RefHandle, obj: *mut c_void) -> usize {
        self.sim.edges.push(Some((from, to, false)));
        self.slots.push(Some(slot));
        self.objects.push(obj);
        self.weak_handles.push(None);
        self.sim.weaks.push(None);
        self.sim.gate |= from > to;
        self.sim.edges.len() - 1
    }

    unsafe fn new_container(&mut self, owner: usize, cap: usize) -> Container {
        let ptr = buffer(self.nodes[owner], cap, None);
        self.check("new_container");
        Container { owner, ptr, edges: vec![None; cap] }
    }

    /// `slotStore`: over whatever the slot holds.
    unsafe fn store_at(&mut self, c: &mut Container, i: usize, to: usize) {
        let (a, t, slot) = (self.nodes[c.owner], self.nodes[to], c.ptr.add(i));
        let obj = object(t);
        match self.conversion {
            None => bork_ref_store_take_adaptive(slot, a, bork_ref_create_adaptive(a, t, obj)),
            Some(how) => {
                // The local is older or newer than its target, by turns. It holds no lease of its own that could hide a missing event.
                let kind = if self.sim.edges.len() % 2 == 0 { RefKind::Strong } else { RefKind::Weak };
                assign(how, slot, a, bork_ref_clone_same_owner(RefHandle { control: t, object: obj, kind }), true);
            }
        }
        let new = self.book(c.owner, to, slot, obj);
        self.forget(c.edges[i].replace(new));
        self.check("store_at");
    }

    /// `slotTake` and the end of the taken value, or `slotDrop`, or a store of `None`.
    unsafe fn clear_at(&mut self, c: &mut Container, i: usize, how: usize) {
        let slot = c.ptr.add(i);
        match how {
            0 => {
                let mut taken = bork_ref_move(slot);
                bork_ref_drop(&mut taken);
            }
            1 => bork_ref_drop(slot),
            _ => bork_ref_store_take_adaptive(slot, self.nodes[c.owner], RefHandle::none()),
        }
        self.forget(c.edges[i].take());
        self.check("clear_at");
    }

    /// The model edge `k`, if it is still there, was released.
    fn forget(&mut self, k: Option<usize>) {
        if let Some((_, to, _)) = k.and_then(|k| self.sim.edges[k].take()) {
            self.sim.cascade(to);
            self.sync_weak_handles();
        }
    }

    unsafe fn grow(&mut self, c: &mut Container) {
        let cap = c.edges.len();
        c.ptr = grow(self.nodes[c.owner], c.ptr, cap, 2 * cap);
        for (i, k) in c.edges.iter().enumerate() {
            if let Some(k) = *k {
                self.slots[k] = Some(c.ptr.add(i));
            }
        }
        c.edges.resize(2 * cap, None);
        self.check("grow");
    }

    /// An enum object whose payload is a handle.
    unsafe fn add_enum(&mut self, from: usize, to: usize) {
        let (a, t) = (self.nodes[from], self.nodes[to]);
        let (obj, field) = (object(t), slot_in(a));
        bork_ref_store_take_adaptive(field, a, bork_ref_create_adaptive(a, t, obj));
        super::epoch_tests::register_enum(a, field);
        self.book(from, to, field, obj);
        self.check("add_enum");
    }
}

/// What a run did, step by step: the arenas alive, the flag, the generations settled and the arenas collected.
type Chronology = Vec<(Vec<usize>, u8, u64, u64)>;

/// The last result is a fingerprint of the order of D after every step, which depends on the seeds of the maps.
unsafe fn run_containers(seed: u64, steps: usize, hint: bool, conversion: Option<Sequence>) -> (Chronology, super::policy::Pruned, u64) {
    tests_hooks::HINT_DISABLED.set(!hint);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut w = World { conversion, ..World::new() };
    let every_safepoint = RUNTIME.with(|r| r.borrow().config.work_threshold == 0);
    let mut cs: Vec<Container> = Vec::new();
    let (mut log, mut order) = (Vec::with_capacity(steps), 0);
    for step in 0..steps {
        let live = w.live_vec();
        cs.retain(|c| live.contains(&c.owner));
        let some = |rng: &mut Rng| live[rng.below(live.len())];
        match rng.below(100) {
            _ if live.len() < 3 => w.new_node(),
            0..=5 if cs.len() < 4 => {
                let owner = some(&mut rng);
                cs.push(w.new_container(owner, 2));
            }
            // Append a new element and let its variable go: the construction of a graph in a container.
            6..=39 if !cs.is_empty() => {
                let c = rng.below(cs.len());
                let to = w.nodes.len();
                w.new_node();
                let i = rng.below(cs[c].edges.len());
                w.store_at(&mut cs[c], i, to);
                let other = some(&mut rng); // the store may have taken its last lease
                match rng.below(4) {
                    0 if w.sim.exists[other] => w.add_handle(to, other), // cur.next
                    1 if w.sim.exists[other] => w.add_handle(other, to), // p.back
                    _ => {}
                }
                w.release_creator(to);
            }
            40..=47 if !cs.is_empty() => {
                let (c, to) = (rng.below(cs.len()), some(&mut rng));
                let i = rng.below(cs[c].edges.len());
                if cs[c].owner != to {
                    w.store_at(&mut cs[c], i, to);
                }
            }
            48..=57 if !cs.is_empty() => {
                let c = rng.below(cs.len());
                let full: Vec<usize> = (0..cs[c].edges.len()).filter(|&i| cs[c].edges[i].is_some_and(|k| w.sim.edges[k].is_some())).collect();
                if !full.is_empty() {
                    let (i, how) = (full[rng.below(full.len())], rng.below(3));
                    w.clear_at(&mut cs[c], i, how);
                }
            }
            58..=63 if !cs.is_empty() => {
                let c = rng.below(cs.len());
                if cs[c].edges.len() < 64 {
                    w.grow(&mut cs[c]);
                }
            }
            64..=70 => {
                let (a, b) = (some(&mut rng), some(&mut rng));
                if a != b {
                    w.add_handle(a, b);
                }
            }
            71..=73 => {
                let (a, b) = (some(&mut rng), some(&mut rng));
                if a != b {
                    w.add_enum(a, b);
                    if w.sim.creator[b] {
                        w.release_creator(b);
                    }
                }
            }
            74 => pad(w.nodes[some(&mut rng)], 40),
            75..=82 => {
                let i = some(&mut rng);
                if w.sim.creator[i] {
                    w.release_creator(i);
                }
            }
            83..=88 => {
                let ks = w.handle_edges_from_live();
                if !ks.is_empty() {
                    w.drop_slot(ks[rng.below(ks.len())]);
                }
            }
            89 => {
                w.force();
            }
            _ => {}
        }
        if rng.below(10) < 7 {
            if every_safepoint {
                w.safepoint();
            } else {
                w.poll();
            }
        }
        w.check(&format!("seed {seed} step {step}"));
        log.push((w.runtime_live(), flag(), collector::stats().collections + noops(), collector::stats().arenas_destroyed));
        order = RUNTIME.with(|r| r.borrow().policy.membership().map_or(order, |d| d.ids().iter().fold(order, |h, id| mix(h ^ id.as_u64()))));
    }
    let seeds = collector::prune_stats().seeds;
    w.tear_down(&format!("seed {seed}"));
    assert_eq!(check_internal_max(), Ok(()));
    assert_eq!(tests_hooks::ORACLE_SKIPPED.get(), 0, "seed {seed}: a collection escaped the oracle");
    (log, seeds, order)
}

/// The model decides what is garbage, the `Full` oracle checks every proof, and the run without the hint must reclaim the same arenas at the
/// same steps. The totals show that the hint was really used, and failed in every way it can.
#[test]
fn container_sequences_match_the_model_and_a_run_without_the_hint() {
    let _lock = lock();
    for (label, cfg) in [("rc", RC), ("rc-hybrid", RC_HYBRID)] {
        let (mut hits, mut misses, mut propagated, mut destroyed) = (0, [0; 5], 0, 0);
        for seed in 1..=150u64 {
            let (with, p, _) = run(move || with_config(cfg, || unsafe { run_containers(seed, 120, true, None) }));
            let (without, q, _) = run(move || with_config(cfg, || unsafe { run_containers(seed, 120, false, None) }));
            assert_eq!(q.hint_attempts, 0);
            if let Some(step) = (0..with.len()).find(|&i| with[i] != without[i]) {
                panic!("{label} seed {seed} step {step}: with {:?}, without {:?}", with[step], without[step]);
            }
            assert_eq!(p.hint_attempts, p.hint_hits + p.hint_misses.iter().sum::<u64>());
            hits += p.hint_hits;
            propagated += p.propagated;
            std::iter::zip(&mut misses, p.hint_misses).for_each(|(a, b)| *a += b);
            destroyed += with.last().unwrap().3;
        }
        eprintln!("containers {label}: hits={hits} misses={misses:?} propagated={propagated} destroyed={destroyed}");
        assert!(hits >= 1000 && propagated > 0 && destroyed >= 100, "{label}: hits={hits} propagated={propagated} destroyed={destroyed}");
        assert!(misses.iter().all(|&m| m >= 5), "{label}: some kind of miss never happened: {misses:?}");
    }
}

/// The seeds of the maps decide in which order D lists its arenas, and so in which order the drops of one garbage set run. They decide nothing else: whatever they
/// are, the same arenas go at the same steps. `run_containers` compares every step with the model and every collection with a `Full`, and none may escape that oracle.
#[test]
fn the_seeds_of_the_maps_change_no_collection() {
    let _lock = lock();
    for (label, cfg) in [("rc", RC), ("rc-hybrid", RC_HYBRID)] {
        let (mut destroyed, mut reordered) = (0, 0);
        for seed in 1..=50u64 {
            // Set before the first map of the thread, the one of the controls.
            let with_maps = |first: u64| {
                run(move || {
                    NEXT_SEED.set(first);
                    with_config(cfg, || unsafe { run_containers(seed, 120, true, None) })
                })
            };
            let (log, _, order) = with_maps(1);
            for first in [2, 0x5555_5555_5555_5555, u64::MAX] {
                let (other, _, other_order) = with_maps(first);
                if let Some(step) = (0..log.len()).find(|&i| log[i] != other[i]) {
                    panic!("{label} seed {seed} step {step}: maps from 1 {:?}, from {first:#x} {:?}", log[step], other[step]);
                }
                reordered += usize::from(other_order != order);
            }
            destroyed += log.last().unwrap().3;
        }
        eprintln!("map seeds {label}: destroyed={destroyed} reordered={reordered} of 150");
        assert!(destroyed >= 30 && reordered >= 75, "{label}: destroyed={destroyed}, D in another order in {reordered} of 150 runs");
    }
}

/// #526: the conversion of a local, with its rehome and without. With WORK = 0 the same arenas go at the same steps, under every policy and EAGER (`off` has no
/// steps to compare: `a_conversion_store_needs_no_rehome`). The same holds when only the age of a generation (K) decides. With both triggers
/// at work the pressure may come later, so there every step is compared with the model alone: all garbage is covered and published, every collection takes all
/// of it (the oracle), and nothing is left at the end.
#[test]
fn conversions_without_the_rehome_collect_the_same() {
    /// A pressure that is never reached: only the age of a generation decides.
    const NEVER: u64 = 1 << 40;
    let _lock = lock();
    let at = |cfg: GcConfig, k, work_threshold| GcConfig { k, work_threshold, ..cfg };
    let mut configs = vec![("tracing eager", EAGER), ("rc eager", GcConfig { eager: true, ..RC }), ("rc-hybrid eager", GcConfig { eager: true, ..RC_HYBRID })];
    for (label, cfg) in [("tracing", TRACING), ("rc", RC), ("rc-hybrid", RC_HYBRID)] {
        configs.extend([(label, cfg), (label, at(cfg, 5, 0)), (label, at(cfg, 6, NEVER)), (label, at(cfg, 6, 12))]);
    }
    for (label, cfg) in configs {
        let label = format!("{label} {}/{}", cfg.k, cfg.work_threshold);
        let (mut destroyed, mut moved, mut progress, mut pressure) = (0, 0, 0, 0);
        for seed in 1..=20u64 {
            let go = |how| run(move || with_config(cfg, || unsafe { (run_containers(seed, 120, true, Some(how)).0, collector::stats()) }));
            let ((today, stats), (new, _)) = (go(Sequence::Today), go(Sequence::WithoutRehome));
            let first = (0..today.len()).find(|&i| today[i] != new[i]);
            if matches!(cfg.work_threshold, 0 | NEVER) {
                assert_eq!(first, None, "{label} seed {seed}: today {:?}, without the rehome {:?}", first.map(|i| &today[i]), first.map(|i| &new[i]));
            }
            moved += u64::from(first.is_some());
            destroyed += stats.arenas_destroyed;
            progress += stats.cause_active;
            pressure += stats.cause_pressure;
        }
        eprintln!("conversions {label}: destroyed={destroyed} moved={moved} of 20, progress={progress} pressure={pressure}");
        assert!(destroyed >= 20, "{label}: destroyed={destroyed}");
        assert!(matches!(cfg.work_threshold, 0 | NEVER) || (progress > 0 && pressure > 0 && moved > 0), "{label}: progress={progress} pressure={pressure} moved={moved}");
    }
}

/// 4h: Deterministic shared Full collection with a dead cycle beside a rooted component matches T exactly.
#[test]
fn forced_full_survivors_match_t_dead_cycle_beside_rooted_component() {
    let mut results = Vec::new();
    for cfg in [TRACING, RC, RC_HYBRID] {
        let _lock = lock();
        let survivors = run(move || {
            with_config(cfg, || unsafe {
                let mut w = World::new();
                for _ in 0..4 {
                    w.new_node();
                }
                w.add_handle(0, 1);
                w.add_handle(1, 0);
                w.add_handle(2, 3);
                w.add_handle(3, 2);
                w.release_creator(0);
                w.release_creator(1);
                w.release_creator(3);
                let (destroyed, executed) = w.force();
                assert!(executed);
                assert_eq!(destroyed, 2);
                let live = w.runtime_live();
                assert_eq!(live, vec![2, 3]);
                w.tear_down(&format!("{cfg:?} forced full"));
                live
            })
        });
        results.push((cfg, survivors));
    }
    let tracing_surv = &results[0].1;
    for (cfg, surv) in &results[1..] {
        assert_eq!(surv, tracing_surv, "{cfg:?} survivors disagree with T");
    }
}

/// Deterministic regression (r4890487043/r4890488464): a Weak owner destroyed by ordinary RC must leave
/// no stale World slot for `tear_down`/`drop_weak` to dereference. The registered drop already ran.
#[test]
fn weak_owner_destroyed_by_rc_leaves_no_stale_slot_for_teardown() {
    collector_test(TRACING, || unsafe {
        let mut w = World::new();
        w.new_node(); // 0: older target
        w.new_node(); // 1: newer Weak owner
        w.add_weak(1, 0);
        w.check("weak rc-owner setup");
        assert!(w.weak_handles[0].is_some() && w.sim.weaks[0].is_some());
        // Destroy the owner by ordinary RC only (its creator count is its last lease).
        w.release_creator(1);
        w.check("weak rc-owner destroyed");
        assert!(w.weak_handles[0].is_none(), "stale Weak slot survived RC owner destruction");
        assert!(w.sim.weaks[0].is_none());
        assert_eq!(w.sim.rc_owner_weaks_lost, 1);
        w.tear_down("weak rc-owner");
        assert!(w.sim.exists.iter().all(|e| !e));
    });
}

/// Deterministic regression: a Weak owner destroyed by collection must leave no stale World slot.
/// The owner is part of an unreachable cycle; the Weak points at a rooted survivor.
#[test]
fn weak_owner_destroyed_by_collection_leaves_no_stale_slot_for_teardown() {
    collector_test(TRACING, || unsafe {
        let mut w = World::new();
        w.new_node(); // 0: rooted survivor (keeps creator)
        w.new_node(); // 1: cycle member
        w.new_node(); // 2: cycle member, Weak owner (newer than 0)
        w.add_handle(2, 1);
        w.add_handle(1, 2); // backward edge opens the gate
        w.add_weak(2, 0);
        w.check("weak collected-owner setup");
        assert!(w.weak_handles[2].is_some());
        w.release_creator(1);
        w.release_creator(2);
        w.check("weak collected-owner garbage");
        w.force();
        w.check("weak collected-owner collected");
        assert!(!w.sim.exists[1] && !w.sim.exists[2] && w.sim.exists[0]);
        assert!(w.weak_handles[2].is_none(), "stale Weak slot survived collection of its owner");
        assert!(w.sim.weaks[2].is_none());
        assert!(w.sim.collected_owner_weaks_lost >= 1, "collection path did not clear the Weak entry");
        // Expired observation is impossible through a dead owner slot (must not dereference it);
        // teardown must stay safe from here.
        w.tear_down("weak collected-owner");
        assert!(w.sim.exists.iter().all(|e| !e));
    });
}

/// Deterministic Weak lifecycle through the model: create, observe live, collect target, observe expired.
#[test]
fn weak_observe_live_then_expired_through_the_model() {
    collector_test(TRACING, || unsafe {
        let mut w = World::new();
        w.new_node(); // 0 target (older)
        w.new_node(); // 1 owner (newer)
        w.new_node(); // 2 cycle partner for the target
        w.add_handle(2, 0);
        w.add_handle(0, 2); // cycle 0<->2, gate opens on the backward edge
        w.add_weak(1, 0);
        w.observe_weak(2);
        assert_eq!(w.stats.observed_live, 1);
        assert_eq!(w.sim.obs[0], 1);
        w.release_observation(w.observations.len() - 1);
        w.release_creator(0);
        w.release_creator(2);
        w.check("weak lifecycle garbage");
        w.force();
        w.check("weak lifecycle collected");
        assert!(!w.sim.exists[0]);
        // Owner 1 is alive (creator held): the Weak slot is live, the target is gone -> expired observation.
        w.observe_weak(2);
        assert_eq!(w.stats.observed_expired, 1);
        w.tear_down("weak lifecycle");
    });
}

#[test]
fn under_eager_every_safepoint_leaves_the_model_without_garbage() {
    let _lock = lock();
    for cfg in [EAGER, GcConfig::with_mode(GcMode::Rc, true), GcConfig::with_mode(GcMode::RcHybrid, true)] {
        for seed in 1..=60u64 {
            run(move || {
                with_config(cfg, || unsafe {
                    let mut w = World::new();
                    let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1);
                    for _ in 0..8 {
                        w.new_node();
                    }
                    for _ in 0..30 {
                        let live = w.live_vec();
                        if live.len() >= 2 {
                            let (from, to) = (live[rng.below(live.len())], live[rng.below(live.len())]);
                            if from != to {
                                w.add_handle(from, to);
                            }
                        }
                        let live = w.live_vec();
                        if !live.is_empty() {
                            let i = live[rng.below(live.len())];
                            if w.sim.creator[i] {
                                w.release_creator(i);
                            }
                        }
                        if w.sim.gate {
                            assert_eq!(flag(), 1, "EAGER keeps the flag up");
                            w.safepoint();
                            assert!(w.sim.garbage().is_empty());
                        }
                        w.check(&format!("{cfg:?} eager seed {seed}"));
                    }
                    w.tear_down(&format!("{cfg:?} eager seed {seed}"));
                })
            });
        }
    }
}

// ---- failures that abort: child processes --------------------------------------------------------------------------

const CHILD_ENV: &str = "BORK_COLLECTOR_CHILD";

fn child(case: &str, envs: &[(&str, &str)], audit: bool) -> std::process::Output {
    let name = module_path!().split_once("::").unwrap().1.to_owned() + "::child_body";
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"]).env(CHILD_ENV, case);
    // Never inherit: the result must not depend on the parent's environment.
    command
        .env_remove("BORK_ADAPTIVE_GC")
        .env_remove("BORK_ADAPTIVE_GC_EAGER")
        .env_remove("BORK_ADAPTIVE_GC_K")
        .env_remove("BORK_ADAPTIVE_GC_WORK")
        .env_remove("BORK_ADAPTIVE_GC_TIMING");
    for (k, v) in envs {
        command.env(k, v);
    }
    if audit {
        command.env("BORK_LEASE_AUDIT", "1");
    } else {
        command.env_remove("BORK_LEASE_AUDIT");
    }
    command.output().unwrap()
}

pub(super) fn assert_aborts(case: &str, envs: &[(&str, &str)], audit: bool, markers: &[&str]) -> String {
    let out = child(case, envs, audit);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(out.status.signal(), Some(6), "{case} must die by SIGABRT: {:?}\n{stderr}", out.status);
    }
    #[cfg(not(unix))]
    assert!(!out.status.success(), "{case} must abort\n{stderr}");
    for m in markers {
        assert!(stderr.contains(m), "{case}: missing {m:?} in\n{stderr}");
    }
    stderr
}

#[test]
fn unsupported_configuration_values_abort_at_the_first_runtime_use() {
    for (gc, eager) in [("RC", None), ("rc_hybrid", None), ("Tracing", None), ("", None), ("tracing", Some("2"))] {
        let mut envs = vec![("BORK_ADAPTIVE_GC", gc)];
        if let Some(e) = eager {
            envs.push(("BORK_ADAPTIVE_GC_EAGER", e));
        }
        assert_aborts("config", &envs, false, &["bork: gc config:"]);
    }
}

#[test]
fn a_second_owner_while_the_first_lives_aborts() {
    assert_aborts("overlap", &[], false, &["bork: gc config:", "single runtime domain"]);
}

#[test]
fn a_panic_after_the_work_batch_was_taken_aborts_in_both_entries() {
    for case in ["panic_poll", "panic_force"] {
        let stderr = assert_aborts(case, &[], false, &[collector::COLLECTOR_MARKER]);
        assert!(!stderr.contains("DROP-RAN"), "{case}: nothing may be destroyed after the panic\n{stderr}");
        assert!(!stderr.contains("SURVIVED"), "{case}: execution continued\n{stderr}");
    }
}

unsafe extern "C" fn announce_drop(_: *mut c_void) {
    eprintln!("DROP-RAN");
}

#[test]
fn child_body() {
    let Ok(case) = std::env::var(CHILD_ENV) else { return };
    match case.as_str() {
        "config" => {
            let _ = unsafe { dynamic() }; // the first runtime use reads the environment
            eprintln!("config accepted");
        }
        "overlap" => {
            let (up_tx, up_rx) = std::sync::mpsc::channel::<()>();
            let (down_tx, down_rx) = std::sync::mpsc::channel::<()>();
            let first = std::thread::spawn(move || {
                with_config(TRACING, || {
                    let _ = unsafe { dynamic() };
                    up_tx.send(()).unwrap();
                    down_rx.recv().ok();
                })
            });
            up_rx.recv().unwrap();
            std::thread::spawn(|| {
                with_config(TRACING, || {
                    let _ = unsafe { dynamic() };
                })
            })
            .join()
            .ok();
            down_tx.send(()).ok();
            first.join().ok();
        }
        "panic_poll" | "panic_force" => with_config(TRACING, || unsafe {
            let (a, _b) = make_garbage_by_strong_root();
            bork_arena_register_drop(a, object(a), Some(announce_drop));
            collector::PANIC_AFTER_TAKE.set(true);
            if case == "panic_poll" {
                bork_gc_poll();
            } else {
                collector::force_collect();
            }
            eprintln!("SURVIVED");
        }),
        case if case.starts_with("memo_") => super::memo_tests::child_case(case, announce_drop),
        case if case.starts_with("propagate_") => super::propagate_tests::child_case(case),
        case if case.starts_with("hint_") => super::hint_tests::child_case(case),
        case if case.starts_with("truncate_") => super::truncate_tests::child_case(case),
        #[cfg(feature = "debug-runtime")]
        other => debug_cases(other),
        #[cfg(not(feature = "debug-runtime"))]
        other => panic!("unknown case {other}"),
    }
}

// ---- debug-runtime: the hard TE+ preflight and the analysis errors abort before any destruction ---------------------

#[cfg(feature = "debug-runtime")]
use super::policy_tests::{add_extra_edge, with_drops};

/// A garbage cycle that announces its drops, plus the corruption chosen by `case`; then a forced collection.
#[cfg(feature = "debug-runtime")]
fn debug_cases(case: &str) {
    with_config(TRACING, || unsafe {
        let (a, _b) = make_garbage_by_strong_root();
        bork_arena_register_drop(a, object(a), Some(announce_drop));
        match case {
            // A Lexical or DomainRoot arena is not a member of D: `analyze` never looks at it, the global check must.
            "lexical_extra_edge" => {
                let owner = bork_arena_push();
                let target = dynamic();
                let slot = slot_in(owner);
                bork_ref_store_take_adaptive(slot, owner, bork_ref_create_adaptive(owner, target, object(target)));
                bork_arena_register_ref_drop(owner, slot);
                add_extra_edge(owner);
            }
            // The DomainRoot has no payload and so no slots: give it a trace entry that the ledger knows nothing about.
            "root_extra_edge" => {
                let entry = with_drops(a, |d| {
                    let e = &d[0];
                    DropEntry { value: e.value, drop_fn: e.drop_fn, kind: e.kind, trace: e.trace }
                });
                with_drops(bork_arena_root(), |d| d.push(entry));
            }
            // A DynamicScoped arena IS a member of D: the same corruption must be caught inside the snapshot too.
            "scoped_member_extra_edge" => {
                let lexical = bork_arena_push();
                let scoped = bork_arena_create_dynamic(lexical, 1);
                let free = dynamic();
                let slot = slot_in(scoped);
                bork_ref_store_take_adaptive(slot, scoped, bork_ref_create_adaptive(scoped, free, object(free)));
                bork_arena_register_ref_drop(scoped, slot);
                add_extra_edge(scoped);
            }
            "dynamic_member_extra_edge" => add_extra_edge(a),
            "scoped_garbage" => {
                let lexical = bork_arena_push();
                let free = dynamic();
                let scoped = bork_arena_create_dynamic(lexical, 1);
                let slot = slot_in(scoped);
                bork_ref_store_take_adaptive(slot, scoped, bork_ref_create_adaptive(scoped, free, object(free)));
                bork_arena_register_ref_drop(scoped, slot);
                let id = ArenaId::from_token(scoped);
                RUNTIME.with(|r| r.borrow_mut().controls.get_mut(&id).unwrap().strong_count = 0);
                debug::ledger::forget(scoped.addr());
            }
            other => panic!("unknown debug case {other}"),
        }
        collector::force_collect();
        eprintln!("SURVIVED");
    });
}

#[cfg(feature = "debug-runtime")]
#[test]
fn ledger_corruption_aborts_before_any_destruction_also_under_lease_audit() {
    for audit in [false, true] {
        for case in ["lexical_extra_edge", "root_extra_edge", "scoped_member_extra_edge", "dynamic_member_extra_edge"] {
            let stderr = assert_aborts(case, &[], audit, &[collector::COLLECTOR_MARKER]);
            assert!(!stderr.contains("DROP-RAN"), "{case} (audit={audit}): a drop ran before the abort\n{stderr}");
            assert!(!stderr.contains("SURVIVED"), "{case} (audit={audit}) continued\n{stderr}");
        }
    }
}

#[cfg(feature = "debug-runtime")]
#[test]
fn a_scoped_arena_that_would_be_garbage_aborts_the_collection() {
    let stderr = assert_aborts("scoped_garbage", &[], false, &[collector::COLLECTOR_MARKER, "ScopedGarbage"]);
    assert!(!stderr.contains("DROP-RAN"), "{stderr}");
}
