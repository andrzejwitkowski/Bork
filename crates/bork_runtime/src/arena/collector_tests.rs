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
use super::policy::{CyclePolicy, CANDIDATE_CAP};
use super::policy_tests::{alive, dynamic, object, run, slot_in, Rng};
use super::*;
use crate::refs::*;

/// Collection ownership is process-unique, so every test that enables it runs under this lock.
static COLLECTOR_LOCK: Mutex<()> = Mutex::new(());

const OFF: GcConfig = GcConfig { mode: GcMode::Off, eager: false };
const TRACING: GcConfig = GcConfig { mode: GcMode::Tracing, eager: false };
const EAGER: GcConfig = GcConfig { mode: GcMode::Tracing, eager: true };
const RC: GcConfig = GcConfig { mode: GcMode::Rc, eager: false };
const RC_HYBRID: GcConfig = GcConfig { mode: GcMode::RcHybrid, eager: false };

fn cands() -> BTreeSet<usize> {
    RUNTIME.with(|r| r.borrow().policy.candidates().expect("R policy").into_iter().map(|id| id.as_usize()).collect())
}

fn full_requested() -> bool {
    RUNTIME.with(|r| r.borrow().policy.full_requested())
}

fn spent() -> u64 {
    RUNTIME.with(|r| r.borrow().policy.spent())
}

fn budget() -> u64 {
    RUNTIME.with(|r| r.borrow().policy.budget())
}

/// Deliberately violates CI (E2 hook disabled) so a dead cycle is invisible to Incremental and visible only to Full.
/// Used solely to prove mode selection (Full vs Incremental), never to test CI.
unsafe fn x_hidden() -> (*mut c_void, *mut c_void) {
    let (a, b) = gated_pair();
    tests_hooks::E2_DISABLED.set(true);
    bork_arena_register_strong_root(a, b);
    tests_hooks::E2_DISABLED.set(false);
    (a, b)
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    COLLECTOR_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` on a fresh thread (fresh runtime) whose domain has configuration `cfg`.
fn collector_test(cfg: GcConfig, f: impl FnOnce() + Send + 'static) {
    let _lock = lock();
    run(move || with_config(cfg, f));
}

fn flag() -> u8 {
    bork_gc_pending.load(Relaxed)
}

fn pending() -> bool {
    RUNTIME.with(|r| CyclePolicy::has_pending(&r.borrow().policy))
}

/// The code the compiler emits at a `CollectionSafepoint`.
fn safepoint() {
    if bork_gc_pending.load(Relaxed) != 0 {
        bork_gc_poll();
    }
}

/// Ordinary safepoints until the flag clears (bounded): what a running program does.
fn settle() {
    for _ in 0..8 {
        if flag() == 0 {
            return;
        }
        bork_gc_poll();
    }
    assert_eq!(flag(), 0, "pending work did not settle");
}

/// A counted handle `from -> to` stored in a registered slot of `from`.
unsafe fn handle(from: *mut c_void, to: *mut c_void) -> *mut RefHandle {
    let slot = slot_in(from);
    bork_ref_store_take_adaptive(slot, from, bork_ref_create_adaptive(from, to, object(to)));
    bork_arena_register_ref_drop(from, slot);
    slot
}

/// `a` older, `b` newer; `b -Back-> a` opens the gate; `a`'s creator count is released, `b` keeps its own. A settled
/// poll finds nothing: `b` is held from outside.
unsafe fn gated_pair() -> (*mut c_void, *mut c_void) {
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

unsafe extern "C" fn no_trace(_: *mut c_void, _: *mut c_void) {}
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
unsafe fn armed() -> (*mut c_void, *mut c_void) {
    let (a, b) = make_garbage_by_strong_root();
    assert_eq!(flag(), 1);
    (a, b)
}

fn assert_untouched(a: *mut c_void, b: *mut c_void, what: &str) {
    assert!(alive(a) && alive(b), "{what}: nothing may be destroyed");
    assert_eq!(flag(), 1, "{what}: the flag must stay up");
    assert!(pending(), "{what}: the work batch must not be consumed");
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BlockedSnapshot {
    cands: Option<BTreeSet<usize>>,
    full_requested: bool,
    spent: u64,
    budget: u64,
    flag: u8,
    pending: bool,
    collections: u64,
}

fn blocked_snapshot() -> BlockedSnapshot {
    let (cands, full_requested, spent, budget) = RUNTIME.with(|r| {
        let p = &r.borrow().policy;
        (p.candidates().map(|v| v.into_iter().map(|id| id.as_usize()).collect()), p.full_requested(), p.spent(), p.budget())
    });
    BlockedSnapshot { cands, full_requested, spent, budget, flag: flag(), pending: pending(), collections: collector::stats().collections }
}

/// Arms an R policy with both a live candidate batch and a pending `full_requested` (overflow via CAP+1 arenas),
/// returning `(cycle_a, cycle_b, keepers)`.
unsafe fn armed_overflow() -> (*mut c_void, *mut c_void, Vec<*mut c_void>) {
    let (a, b) = armed();
    let mut keepers = Vec::with_capacity(CANDIDATE_CAP + 1);
    for _ in 0..=CANDIDATE_CAP {
        let k = dynamic();
        bork_arena_retain_strong(k);
        bork_arena_release_strong(k);
        keepers.push(k);
    }
    assert!(full_requested(), "CAP+1 candidates must raise full_requested");
    assert_eq!(flag(), 1);
    (a, b, keepers)
}

unsafe fn release_keepers(keepers: &[*mut c_void]) {
    for &k in keepers {
        if alive(k) {
            bork_arena_release_strong(k);
        }
    }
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

#[test]
fn destruction_in_progress_an_undrained_queue_and_awaiting_children_block_the_poll() {
    for cfg in [TRACING, RC, RC_HYBRID] {
        collector_test(cfg, move || unsafe {
            let (a, b) = armed();
            let snap = blocked_snapshot();
            IN_DESTRUCTION.set(true);
            bork_gc_poll();
            assert_eq!(collector::force_collect(), -2);
            IN_DESTRUCTION.set(false);
            assert_untouched(a, b, &format!("{cfg:?} IN_DESTRUCTION"));
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} IN_DESTRUCTION mutated policy state");
            PENDING.with(|q| q.borrow_mut().push_back(Task::Finalize(ArenaId::new(usize::MAX / 2))));
            bork_gc_poll();
            assert_eq!(collector::force_collect(), -2);
            PENDING.with(|q| q.borrow_mut().clear());
            assert_untouched(a, b, &format!("{cfg:?} PENDING"));
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} PENDING mutated policy state");
            AWAITING.set(1);
            bork_gc_poll();
            assert_eq!(collector::force_collect(), -2);
            AWAITING.set(0);
            assert_untouched(a, b, &format!("{cfg:?} AWAITING"));
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} AWAITING mutated policy state");
            safepoint();
            assert!(!alive(a) && !alive(b));
        });
    }
}

#[test]
fn blocked_polls_preserve_pending_full_requested_and_budget() {
    for cfg in [RC, RC_HYBRID] {
        collector_test(cfg, move || unsafe {
            let (a, b, keepers) = armed_overflow();
            let snap = blocked_snapshot();
            assert!(snap.full_requested);
            RUNTIME.with(|r| {
                let _shared = r.borrow();
                bork_gc_poll();
                assert_eq!(collector::force_collect(), -2);
            });
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} shared borrow with overflow");
            RUNTIME.with(|r| {
                let _exclusive = r.borrow_mut();
                bork_gc_poll();
                assert_eq!(collector::force_collect(), -2);
            });
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} exclusive borrow with overflow");
            IN_DESTRUCTION.set(true);
            bork_gc_poll();
            assert_eq!(collector::force_collect(), -2);
            IN_DESTRUCTION.set(false);
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} IN_DESTRUCTION with overflow");
            PENDING.with(|q| q.borrow_mut().push_back(Task::Finalize(ArenaId::new(usize::MAX / 2))));
            bork_gc_poll();
            PENDING.with(|q| q.borrow_mut().clear());
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} PENDING with overflow");
            AWAITING.set(1);
            bork_gc_poll();
            AWAITING.set(0);
            assert_eq!(blocked_snapshot(), snap, "{cfg:?} AWAITING with overflow");
            assert_untouched(a, b, &format!("{cfg:?} overflow blocked"));
            safepoint();
            assert!(!alive(a) && !alive(b));
            assert!(!full_requested());
            assert!(cands().is_empty());
            release_keepers(&keepers);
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

// ---- Policy R and R-hybrid deterministic tests (#392, step 3a-3h & Annex v6 §11.3) -------------------------------

/// 3a: Incremental mode collects a candidate cycle without seeing the hidden cycle X.
#[test]
fn rc_incremental_collects_candidate_closure_without_seeing_hidden_cycle() {
    collector_test(RC, || unsafe {
        let (xa, xb) = x_hidden();
        let c = dynamic();
        let d = dynamic();
        handle(d, c);
        handle(c, d);
        bork_arena_release_strong(d);
        assert!(cands().contains(&c.addr()) && cands().contains(&d.addr()));
        safepoint();
        assert!(alive(c) && alive(d), "c still holds its creator count");
        bork_arena_release_strong(c);
        assert_eq!(cands(), BTreeSet::from([c.addr()]));
        safepoint();
        assert!(!alive(c) && !alive(d), "Incremental collected the candidate cycle");
        assert!(alive(xa) && alive(xb), "X must survive Incremental: proves mode was Incremental");
        assert_eq!(collector::force_collect(), 2, "only Full finds X");
    });
}

/// Completeness across multiple disconnected seeds: a live candidate buffered before an unrooted cycle must not hide it.
#[test]
fn rc_incremental_processes_all_seeds_in_batch() {
    collector_test(RC, || unsafe {
        let mut w = World::new();
        w.new_node(); // 0: live bystander, buffered first
        w.new_node(); // 1: dead cycle
        w.new_node(); // 2: dead cycle
        w.add_handle(1, 2);
        w.add_handle(2, 1);
        w.safepoint();
        assert!(cands().is_empty());
        // Buffer node 0 first (unrelated live node).
        bork_arena_retain_strong(w.nodes[0]);
        bork_arena_release_strong(w.nodes[0]);
        // Then make disconnected cycle {1, 2} unreachable (buffered after node 0).
        w.release_creator(1);
        w.release_creator(2);
        assert_eq!(cands().len(), 3);
        w.safepoint();
        assert!(w.sim.exists[0] && !w.sim.exists[1] && !w.sim.exists[2]);
        w.tear_down("multi-seed incremental");
    });
}

/// 3b: A dead token remains buffered until `take_work` filters it against D.
#[test]
fn rc_dead_token_is_filtered_at_take_work() {
    collector_test(RC, || unsafe {
        let _pair = gated_pair();
        let x = dynamic();
        bork_arena_retain_strong(x);
        bork_arena_release_strong(x);
        assert!(cands().contains(&x.addr()));
        bork_arena_release_strong(x); // 1 -> 0: destroyed by RC
        assert!(!alive(x));
        assert!(cands().contains(&x.addr()), "dead token stays in buffer until take_work");
        assert!(pending());
        assert_eq!(flag(), 1);
        let y = dynamic();
        assert!(y.addr() > x.addr());
        assert!(!cands().contains(&y.addr()));
        let before = collector::stats();
        safepoint();
        let after = collector::stats();
        assert_eq!(after.collections, before.collections + 1);
        assert_eq!(after.arenas_destroyed, before.arenas_destroyed);
        assert!(cands().is_empty());
        assert_eq!(flag(), 0);
        assert!(alive(y));
        bork_arena_release_strong(y);
    });
}

/// 3d: Deduplication within a generation; candidates emitted during destruction survive into the next generation.
#[test]
fn rc_deduplicates_within_generation_and_preserves_candidates_from_destruction() {
    collector_test(RC, || unsafe {
        let (a, b) = gated_pair();
        let survivor = dynamic();
        handle(a, survivor);
        bork_arena_register_strong_root(a, b); // E2 buffers a
        bork_arena_retain_strong(survivor);
        bork_arena_release_strong(survivor); // E1 buffers survivor
        let buffered = cands();
        assert!(buffered.contains(&a.addr()) && buffered.contains(&survivor.addr()));
        bork_gc_poll();
        assert!(!alive(a) && !alive(b) && alive(survivor));
        assert_eq!(cands(), BTreeSet::from([survivor.addr()]), "drop of a produced E1 on survivor in the new generation");
        assert_eq!(flag(), 1);
        bork_gc_poll();
        assert!(cands().is_empty());
        assert_eq!(flag(), 0);
        bork_arena_release_strong(survivor);
    });
}

/// 3e: Overflow selects Full (proven by X), consumes `full_requested`, and leaves live arenas intact.
#[test]
fn rc_overflow_requests_full_without_dropping_candidates() {
    collector_test(RC, || unsafe {
        let (xa, xb) = x_hidden();
        let mut keepers = Vec::with_capacity(CANDIDATE_CAP + 1);
        for _ in 0..CANDIDATE_CAP {
            let k = dynamic();
            bork_arena_retain_strong(k);
            bork_arena_release_strong(k);
            keepers.push(k);
        }
        assert_eq!(cands().len(), CANDIDATE_CAP);
        assert!(!full_requested());
        // Re-buffering an existing candidate deduplicates and stays at CAP.
        bork_arena_retain_strong(keepers[0]);
        bork_arena_release_strong(keepers[0]);
        assert_eq!(cands().len(), CANDIDATE_CAP);
        assert!(!full_requested());
        // CAP+1 triggers full_requested without dropping any entry.
        let extra = dynamic();
        bork_arena_retain_strong(extra);
        bork_arena_release_strong(extra);
        keepers.push(extra);
        assert_eq!(cands().len(), CANDIDATE_CAP + 1);
        assert!(full_requested());
        let before = collector::stats().arenas_destroyed;
        safepoint();
        // Mode: X is collected (Incremental cannot see X).
        assert!(!alive(xa) && !alive(xb), "overflow must run Full");
        // Consumption: request and buffer cleared.
        assert!(!full_requested());
        assert!(cands().is_empty());
        assert_eq!(flag(), 0);
        // Outcome: every keeper survived, exactly X destroyed.
        assert!(keepers.iter().all(|&k| alive(k)));
        assert_eq!(collector::stats().arenas_destroyed, before + 2);
        release_keepers(&keepers);
    });
}

/// 3f: `force_collect` always runs Full and consumes any pending `full_requested`.
#[test]
fn rc_force_collect_runs_full_and_consumes_full_requested() {
    // Variant 1: after CAP+1 candidates, force_collect consumes full_requested and clears the buffer.
    collector_test(RC, || unsafe {
        let (_a, _b, keepers) = armed_overflow();
        assert_eq!(collector::force_collect(), 2);
        assert!(!full_requested());
        assert!(cands().is_empty());
        assert!(!pending());
        let collections = collector::stats().collections;
        safepoint();
        assert_eq!(collector::stats().collections, collections);
        release_keepers(&keepers);
    });
    // Variant 2: hidden X with only one live candidate buffered; force_collect still runs Full and finds X.
    collector_test(RC, || unsafe {
        let (xa, xb) = x_hidden();
        let l = dynamic();
        bork_arena_retain_strong(l);
        bork_arena_release_strong(l);
        assert!(!full_requested());
        assert_eq!(collector::force_collect(), 2);
        assert!(!alive(xa) && !alive(xb));
        assert!(alive(l));
        bork_arena_release_strong(l);
    });
}

/// 3g: R-hybrid budget starts at 0, triggers first automatic Full, enforces strict `>`, and resets `spent`.
#[test]
fn rc_hybrid_budget_start_strict_threshold_and_reset() {
    collector_test(RC_HYBRID, || unsafe {
        let l = dynamic();
        let m = dynamic();
        handle(l, m); // forward edge before the gate: ignored
        let (a, b) = gated_pair(); // D = {l, m, a, b}; settle() ran Incr on {a, b} with edge b->a (cost 3)
        assert_eq!(budget(), 0, "start budget is 0");
        assert_eq!(spent(), 3, "settle charged |S| + |E_S| = 2 + 1");
        // poll A: 3 > 0 -> first automatic Full: D = 4, edges l->m and b->a (cost 6), spent reset to 0.
        bork_arena_retain_strong(l);
        bork_arena_release_strong(l);
        safepoint();
        assert_eq!(budget(), 6, "only Full sets budget");
        assert_eq!(spent(), 0);
        assert!(alive(a) && alive(b) && alive(l) && alive(m));
        // Hide X = {a, b} (edge a->b added).
        tests_hooks::E2_DISABLED.set(true);
        bork_arena_register_strong_root(a, b);
        tests_hooks::E2_DISABLED.set(false);
        // poll 1: 0 > 6? no -> Incr on seed {l}, S = {l, m}, E_S = {l->m}, cost 3.
        bork_arena_retain_strong(l);
        bork_arena_release_strong(l);
        safepoint();
        assert!(alive(a) && alive(b), "poll 1 is Incremental");
        assert_eq!(spent(), 3);
        // poll 2: 3 > 6? no -> Incr, spent == budget == 6.
        bork_arena_retain_strong(l);
        bork_arena_release_strong(l);
        safepoint();
        assert!(alive(a) && alive(b), "poll 2 is Incremental");
        assert_eq!(spent(), 6);
        // poll 3: 6 > 6? no (strict >) -> Incr, spent == 9.
        bork_arena_retain_strong(l);
        bork_arena_release_strong(l);
        safepoint();
        assert!(alive(a) && alive(b), "poll 3 must still be Incremental (strict >)");
        assert_eq!(spent(), 9);
        // poll 4: 9 > 6 -> Full, X collected, reset spent = 0, budget = 4 + 3 = 7.
        bork_arena_retain_strong(l);
        bork_arena_release_strong(l);
        safepoint();
        assert!(!alive(a) && !alive(b), "poll 4 must be Full");
        assert_eq!(spent(), 0);
        assert_eq!(budget(), 7, "D = 4 (l, m, a, b) + 3 edges (l->m, b->a, a->b); charge runs before destroy_set");
        // poll 5: 0 > 7? no -> Incr, spent == 3.
        bork_arena_retain_strong(l);
        bork_arena_release_strong(l);
        safepoint();
        assert_eq!(spent(), 3);
        assert!(alive(l) && alive(m));
        bork_arena_release_strong(l);
        bork_arena_release_strong(m);
    });
    // Same sequence under RC-pure: never charges, never runs Full automatically.
    collector_test(RC, || unsafe {
        let l = dynamic();
        let m = dynamic();
        handle(l, m);
        let (a, b) = gated_pair();
        assert_eq!((spent(), budget()), (0, 0));
        bork_arena_retain_strong(l);
        bork_arena_release_strong(l);
        safepoint();
        assert_eq!((spent(), budget()), (0, 0));
        tests_hooks::E2_DISABLED.set(true);
        bork_arena_register_strong_root(a, b);
        tests_hooks::E2_DISABLED.set(false);
        for _ in 0..5 {
            bork_arena_retain_strong(l);
            bork_arena_release_strong(l);
            safepoint();
            assert!(alive(a) && alive(b), "R-pure never switches to Full on budget");
            assert_eq!((spent(), budget()), (0, 0));
        }
        assert_eq!(collector::force_collect(), 2);
        bork_arena_release_strong(l);
        bork_arena_release_strong(m);
    });
}

/// 3h: Gate flip under R seeds nothing (Theorem G2) and pre-gate cycles are collected once their roots drop.
#[test]
fn rc_gate_flip_does_not_seed_and_collects_pre_gate_ring() {
    for cfg in [RC, RC_HYBRID] {
        // Part 1: in-flight Back handle opens the gate without seeding.
        collector_test(cfg, || unsafe {
            let a = dynamic();
            let b = dynamic();
            let mut in_flight = bork_ref_create_adaptive(b, a, object(a));
            assert!(backward_seen());
            assert!(!pending());
            assert!(!full_requested());
            assert_eq!(flag(), 0);
            assert!(cands().is_empty());
            bork_ref_drop(&mut in_flight);
            bork_arena_release_strong(a);
            bork_arena_release_strong(b);
            settle();
            assert!(!alive(a) && !alive(b));
        });
        // Part 2: ring of 4 pre-gate arenas collected via Incremental after creators drop.
        collector_test(cfg, move || unsafe {
            let early: Vec<_> = (0..4).map(|_| dynamic()).collect();
            handle(early[0], early[1]);
            handle(early[1], early[2]);
            handle(early[2], early[3]);
            handle(early[3], early[0]);
            assert!(backward_seen());
            for &n in &early {
                bork_arena_release_strong(n);
            }
            settle();
            assert!(early.iter().all(|&n| !alive(n)));
            if cfg == RC_HYBRID {
                assert_eq!(budget(), 0, "collected via Incremental, not Full");
            }
        });
    }
}

/// Annex v6 §11.3: a new `full_requested` raised by destruction stays armed after the current Full finishes.
#[test]
fn rc_new_full_requested_during_destruction_survives_the_finished_collection() {
    for cfg in [RC, RC_HYBRID] {
        collector_test(cfg, || unsafe {
            let (a, b) = gated_pair();
            let mut survivors = Vec::with_capacity(CANDIDATE_CAP + 1);
            for _ in 0..=CANDIDATE_CAP {
                let s = dynamic();
                handle(a, s); // forward Strong edge: s has rc = 2 (creator + handle from a)
                survivors.push(s);
            }
            settle();
            assert!(cands().is_empty());
            // Close the dead cycle {a, b}.
            bork_arena_register_strong_root(a, b);
            // Overflow the current generation so the upcoming poll consumes a pending full_requested.
            for &s in &survivors {
                bork_arena_retain_strong(s);
                bork_arena_release_strong(s);
            }
            assert!(full_requested(), "current generation must overflow");
            let expected_next: BTreeSet<usize> = survivors.iter().map(|s| s.addr()).collect();
            let before = collector::stats().collections;
            bork_gc_poll();
            // Old collection finished: {a, b} destroyed, all survivors alive.
            assert_eq!(collector::stats().collections, before + 1);
            assert!(!alive(a) && !alive(b));
            assert!(survivors.iter().all(|&s| alive(s)));
            // Destruction of `a` released CAP+1 handles onto survivors (2 -> 1 each), overflowing the NEW generation.
            assert_eq!(cands(), expected_next, "new generation candidates must not be cleared");
            assert!(full_requested(), "new generation full_requested must survive the finished collection");
            assert!(pending());
            assert_eq!(flag(), 1);
            // The next poll executes the required collection and clears the new generation.
            bork_gc_poll();
            assert_eq!(collector::stats().collections, before + 2);
            assert!(cands().is_empty());
            assert!(!full_requested());
            assert!(!pending());
            assert_eq!(flag(), 0);
            assert!(survivors.iter().all(|&s| alive(s)));
            release_keepers(&survivors);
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
        collector_test(GcConfig { mode: GcMode::Off, eager }, move || unsafe {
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

struct Sim {
    exists: Vec<bool>,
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

struct World {
    nodes: Vec<*mut c_void>,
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
    sim: Sim,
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
    fn new() -> Self {
        Self { nodes: Vec::new(), slots: Vec::new(), objects: Vec::new(), weak_handles: Vec::new(), observations: Vec::new(), stats: WeakStats::default(), sim: Sim { exists: vec![], creator: vec![], obs: vec![], edges: vec![], weaks: vec![], rc_owner_weaks_lost: 0, collected_owner_weaks_lost: 0, gate: false } }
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

    unsafe fn new_node(&mut self) {
        self.nodes.push(dynamic());
        self.sim.exists.push(true);
        self.sim.creator.push(true);
        self.sim.obs.push(0);
        self.check("new_node");
    }

    unsafe fn add_handle(&mut self, from: usize, to: usize) {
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

    unsafe fn release_creator(&mut self, i: usize) {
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
    unsafe fn safepoint(&mut self) {
        for k in 0..4 {
            let was_up = flag() == 1;
            let before = collector::stats();
            safepoint();
            let after = collector::stats();
            if was_up {
                assert!(self.sim.gate, "the flag is never up before the gate");
                assert_eq!(after.blocked, before.blocked, "poll {k}: safepoint at stable boundary must not be blocked");
                assert_eq!(after.collections, before.collections + 1, "poll {k}: pending flag must execute exactly one collection");
                self.sim.collect();
                self.sync_weak_handles();
                // Completeness of the executed poll and CI for the next generation. (Does not unconditionally assert
                // `!full_requested()`: destruction may have overflowed the new generation; see Annex v6 §11.2.)
                self.check(&format!("poll {k}"));
            } else {
                assert_eq!(after.collections, before.collections, "poll {k}: no collection without pending flag");
            }
            if flag() == 0 {
                break;
            }
        }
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

    unsafe fn check(&self, what: &str) {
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
            let mut cov: BTreeSet<usize> = BTreeSet::new();
            let mut work: Vec<usize> = Vec::new();
            for id in tokens {
                if let Some(idx) = self.nodes.iter().position(|n| n.addr() == id.as_usize()) {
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
    unsafe fn tear_down(&mut self, what: &str) {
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
            82..=93 => w.safepoint(), // settles
            94..=99 => {
                let (_, executed) = w.force();
                if executed {
                    fulls.push((step, w.live_vec()));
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
    SeqRun { weak, ops, fulls, pre_gate_force_attempts, post_gate_collections }
}

fn assert_weak_coverage(label: &str, total: WeakStats) {
    assert!(total.created > 0, "{label}: no Weak was ever created in 300 seeds: {total:?}");
    assert!(total.observed_live > 0, "{label}: no successful Weak observation in 300 seeds: {total:?}");
    assert!(total.observed_expired > 0, "{label}: no expired Weak observation in 300 seeds: {total:?}");
    assert!(total.owner_rc_destroyed > 0, "{label}: no Weak owner destroyed by ordinary RC in 300 seeds: {total:?}");
    assert!(total.owner_collected > 0, "{label}: no Weak owner destroyed by collection in 300 seeds: {total:?}");
}

#[derive(Default, Debug)]
struct DiffCoverage {
    pre_gate_force_attempts: u64,
    post_gate_collections: u64,
    compared_fulls: u64,
    skipped_diverged: u64,
    weak: WeakStats,
}

impl DiffCoverage {
    fn add_weak(&mut self, s: WeakStats) {
        self.weak.created += s.created;
        self.weak.observed_live += s.observed_live;
        self.weak.observed_expired += s.observed_expired;
        self.weak.owner_rc_destroyed += s.owner_rc_destroyed;
        self.weak.owner_collected += s.owner_collected;
    }
}

#[test]
fn random_operation_sequences_match_the_independent_model() {
    let _lock = lock();
    let mut t_total = WeakStats::default();
    let mut rc_cov = DiffCoverage::default();
    let mut hyb_cov = DiffCoverage::default();
    for seed in 1..=300u64 {
        let t = run(move || with_config(TRACING, || unsafe { run_sequence(seed, 60) }));
        t_total.created += t.weak.created;
        t_total.observed_live += t.weak.observed_live;
        t_total.observed_expired += t.weak.observed_expired;
        t_total.owner_rc_destroyed += t.weak.owner_rc_destroyed;
        t_total.owner_collected += t.weak.owner_collected;
        for (label, cfg, cov) in [("rc", RC, &mut rc_cov), ("rc-hybrid", RC_HYBRID, &mut hyb_cov)] {
            let r = run(move || with_config(cfg, || unsafe { run_sequence(seed, 60) }));
            cov.add_weak(r.weak);
            cov.pre_gate_force_attempts += r.pre_gate_force_attempts;
            cov.post_gate_collections += r.post_gate_collections;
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
    eprintln!("level-B Weak coverage (tracing): {t_total:?}");
    eprintln!("level-B diff coverage (rc): {rc_cov:?}");
    eprintln!("level-B diff coverage (rc-hybrid): {hyb_cov:?}");
}

/// 4g: At CAP+1, the overflow token is the sole CI coverage of a dead cycle; overflow must keep it and run Full.
#[test]
fn rc_overflow_ci_token_cap_plus_one_is_sole_coverage() {
    collector_test(RC, || unsafe {
        let mut w = World::new();
        w.new_node(); // 0
        w.new_node(); // 1
        w.add_handle(0, 1);
        w.add_handle(1, 0); // gate opens; E2 buffers 0 and 1
        w.release_creator(0); // node 1 keeps its creator; cycle lives
        w.safepoint();
        assert!(cands().is_empty());
        let mut expected: BTreeSet<usize> = BTreeSet::new();
        for _ in 0..CANDIDATE_CAP {
            let idx = w.nodes.len();
            w.new_node();
            let n = w.nodes[idx];
            bork_arena_retain_strong(n);
            bork_arena_release_strong(n); // balanced; model unchanged
            expected.insert(n.addr());
        }
        assert_eq!(cands(), expected);
        assert!(!full_requested());
        w.check("at CAP");
        // Node 1 still has rc=1 via edge 0->1: E1 buffers node 1 as token CAP+1, the SOLE coverage of cycle {0, 1}.
        expected.insert(w.nodes[1].addr());
        w.release_creator(1);
        assert_eq!(cands(), expected);
        assert!(full_requested());
        w.safepoint();
        assert!(!w.sim.exists[0] && !w.sim.exists[1]);
        assert!(!full_requested());
        assert!(cands().is_empty());
        w.tear_down("overflow CAP+1 CI");
    });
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
                let live = w.live_vec();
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
    for cfg in [EAGER, GcConfig { mode: GcMode::Rc, eager: true }, GcConfig { mode: GcMode::RcHybrid, eager: true }] {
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
    command.env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_ADAPTIVE_GC_EAGER");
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

fn assert_aborts(case: &str, envs: &[(&str, &str)], audit: bool, markers: &[&str]) -> String {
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
