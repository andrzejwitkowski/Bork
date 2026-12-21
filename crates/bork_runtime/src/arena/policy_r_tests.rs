//! Policy R / R-hybrid tests (#392): candidate buffering, mode selection, overflow, budget accounting,
//! blocked-poll preservation, generation separation and the CAP+1 sole-coverage CI test.

use std::collections::BTreeSet;
use std::ffi::c_void;

use super::collector;
use super::collector_tests::{
    armed, assert_blocked_state_preserved, assert_untouched, blocked_snapshot, collector_test, flag, gated_pair, handle, pending,
    safepoint, settle, World, RC, RC_HYBRID,
};
use super::gc_config::{GcConfig, GcMode};
use super::policy::CANDIDATE_CAP;
use super::policy_tests::{alive, dynamic, object};
use super::*;
use crate::refs::*;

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

unsafe fn buffer_cap_plus_one() -> Vec<*mut c_void> {
    let mut keepers = Vec::with_capacity(CANDIDATE_CAP + 1);
    for _ in 0..=CANDIDATE_CAP {
        let k = dynamic();
        bork_arena_retain_strong(k);
        bork_arena_release_strong(k);
        keepers.push(k);
    }
    keepers
}

/// Arms an R policy with both a live candidate batch and a pending `full_requested` (overflow via CAP+1 arenas),
/// returning `(cycle_a, cycle_b, keepers)`.
unsafe fn armed_overflow() -> (*mut c_void, *mut c_void, Vec<*mut c_void>) {
    let (a, b) = armed();
    let keepers = buffer_cap_plus_one();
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
fn blocked_polls_preserve_pending_full_requested_and_budget() {
    for cfg in [RC, RC_HYBRID] {
        collector_test(cfg, move || unsafe {
            let (a, b) = gated_pair();
            if cfg == RC_HYBRID {
                // Establish nonzero `budget` (3) and `spent` (3) so a blocked poll resetting either is caught.
                assert_eq!(collector::force_collect(), 0);
                assert_eq!((budget(), spent()), (3, 0));
                bork_arena_retain_strong(b);
                bork_arena_release_strong(b);
                safepoint();
                assert_eq!((budget(), spent()), (3, 3));
            }
            bork_arena_register_strong_root(a, b);
            let keepers = buffer_cap_plus_one();
            let snap = blocked_snapshot();
            assert!(snap.full_requested);
            assert_eq!(snap.flag, 1);
            if cfg == RC_HYBRID {
                assert_eq!((snap.budget, snap.spent), (3, 3));
            }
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
            assert_blocked_state_preserved(a, b, &snap, &format!("{cfg:?} overflow"));
            assert_untouched(a, b, &format!("{cfg:?} overflow blocked"));
            safepoint();
            assert!(!alive(a) && !alive(b));
            assert!(!full_requested());
            assert!(cands().is_empty());
            if cfg == RC_HYBRID {
                // Overflow ran Full: |D| = 2 + (CAP+1), |E_D| = 2 (sampled before destroy_set).
                assert_eq!(spent(), 0);
                assert_eq!(budget(), CANDIDATE_CAP as u64 + 5);
            }
            release_keepers(&keepers);
        });
    }
}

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

/// 3b: A dead token remains buffered until the batch is analysed: `collect` filters it against D for Incremental.
#[test]
fn rc_dead_token_is_filtered_at_analysis() {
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
        // Over budget with an empty buffer: `has_pending()` stays false until the next event (or EAGER safepoint).
        assert_eq!(flag(), 0);
        assert!(!pending());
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

#[test]
fn rc_hybrid_eager_runs_full_on_next_safepoint_without_new_candidates() {
    collector_test(GcConfig { mode: GcMode::RcHybrid, eager: true }, || unsafe {
        let a = dynamic();
        let b = dynamic();
        handle(b, a); // gate opens; E2 buffers b
        safepoint();
        assert_eq!(spent(), 3, "first safepoint runs Incremental on {{b, a}} with edge b->a");
        assert_eq!(budget(), 0);
        assert!(cands().is_empty());
        safepoint();
        assert_eq!(budget(), 3, "second EAGER safepoint runs Full despite empty candidate buffer");
        assert_eq!(spent(), 0);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
    });
}
