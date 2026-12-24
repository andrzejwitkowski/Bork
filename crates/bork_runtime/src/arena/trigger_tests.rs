//! Trigger, accounting, generation preservation, telemetry and reclamation latency tests (#394, RFC 0008 §12.1, §13).

use std::ffi::c_void;

use super::collector::{self, collect_once, nearest_rank_percentile, Entry, Outcome, TimingState, BYTES_PER_WORK};
use super::gc_config::{GcConfig, GcMode};
use super::policy::CANDIDATE_CAP;
use super::policy_tests::{alive, dynamic, slot_in};
use super::collector_tests::{collector_test, flag, handle, pending, safepoint};
use super::*;

fn cfg(mode: GcMode, eager: bool, k: u64, work_threshold: u64, timing: bool) -> GcConfig {
    GcConfig { mode, eager, k, work_threshold, timing }
}

fn trigger_snap() -> (u64, u64, u64, u64, bool, Option<u64>, bool) {
    RUNTIME.with(|r| {
        let t = &r.borrow().trigger;
        (t.decrements, t.alloc_bytes, t.safepoints, t.gen_events, t.active, t.pending_since, t.gen_t0.is_some())
    })
}

fn assert_cause_sum() {
    let s = collector::stats();
    assert_eq!(
        s.collections,
        s.cause_forced + s.cause_eager + s.cause_active + s.cause_pressure + s.cause_pressure_empty,
        "cause sum mismatch: {s:?}"
    );
}

fn alloc_bytes() -> u64 {
    RUNTIME.with(|r| r.borrow().trigger.alloc_bytes)
}

fn decrements() -> u64 {
    RUNTIME.with(|r| r.borrow().trigger.decrements)
}

/// Builds a live cycle `a <-> b` (gate open), drains initial generation, returns `(a, b)`.
unsafe fn drained_live_cycle() -> (*mut c_void, *mut c_void) {
    let a = dynamic();
    let b = dynamic();
    handle(a, b);
    handle(b, a);
    bork_arena_release_strong(a);
    // Drain any generation produced while building the cycle.
    for _ in 0..8 {
        if !pending() {
            break;
        }
        assert_ne!(collector::force_collect(), -2);
    }
    assert!(!pending(), "previous generation must be drained");
    assert!(alive(a) && alive(b), "b keeps the cycle live");
    (a, b)
}

// ---- B1: trigger decision table -----------------------------------------------------------------------------------

#[test]
fn k3_defers_twice_then_activates_and_collects() {
    for mode in [GcMode::Tracing, GcMode::Rc, GcMode::RcHybrid] {
        collector_test(cfg(mode, false, 3, u64::MAX, false), move || unsafe {
            let (a, b) = drained_live_cycle();
            let s0 = collector::stats();
            bork_arena_release_strong(b); // last external root dropped: 1 event, pending_since = sp0
            assert!(pending());
            assert_eq!(flag(), 1);
            assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
            assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
            assert!(alive(a) && alive(b), "{mode:?}: must wait K=3 safepoints");
            assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
            assert!(!alive(a) && !alive(b));
            let s1 = collector::stats();
            assert_eq!(s1.counted_polls - s0.counted_polls, 3, "{mode:?}");
            assert_eq!(s1.deferred - s0.deferred, 2, "{mode:?}");
            assert_eq!(s1.activations - s0.activations, 1, "{mode:?}");
            assert_eq!(s1.cause_active - s0.cause_active, 1, "{mode:?}");
            assert!(!RUNTIME.with(|r| r.borrow().trigger.active), "active clears once empty");
            assert_eq!(flag(), 0);
            assert_cause_sum();
        });
    }
}

#[test]
fn pressure_before_k_collects_without_activating_active_drain() {
    for mode in [GcMode::Tracing, GcMode::Rc, GcMode::RcHybrid] {
        collector_test(cfg(mode, false, 10, 1, false), move || unsafe {
            let (a, b) = drained_live_cycle();
            let s0 = collector::stats();
            bork_arena_release_strong(b); // E1 bumps decrements to 1 >= work_threshold(1)
            assert_eq!(flag(), 1);
            assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
            assert!(!alive(a) && !alive(b));
            let s1 = collector::stats();
            assert_eq!(s1.activations - s0.activations, 0, "{mode:?}: pressure before K must not activate drain");
            assert_eq!(s1.cause_pressure - s0.cause_pressure, 1, "{mode:?}");
            assert_eq!(alloc_bytes(), 0);
            assert_eq!(decrements(), 0);
            assert_cause_sum();
        });
    }
}

#[test]
fn pressure_without_pending_collects_as_pressure_empty() {
    for mode in [GcMode::Tracing, GcMode::Rc, GcMode::RcHybrid] {
        collector_test(cfg(mode, false, 100, 1, false), move || unsafe {
            let (a, b) = drained_live_cycle();
            assert!(!pending());
            let s0 = collector::stats();
            // Allocate 4096 bytes in a dynamic arena: work = 1 >= threshold(1) with no pending work.
            let _ = bork_arena_alloc(a, BYTES_PER_WORK as usize, 8);
            assert!(!pending());
            assert_eq!(flag(), 1, "pressure alone must raise bork_gc_pending");
            assert_eq!(collect_once(Entry::Poll), Outcome::Collected(0));
            let s1 = collector::stats();
            assert_eq!(s1.cause_pressure_empty - s0.cause_pressure_empty, 1, "{mode:?}");
            assert_eq!(s1.activations - s0.activations, 0);
            assert_eq!(flag(), 0);
            assert_eq!(alloc_bytes(), 0);
            assert_cause_sum();
            bork_arena_release_strong(b);
        });
    }
}

#[test]
fn progress_and_pressure_together_activate_before_collecting() {
    collector_test(cfg(GcMode::Tracing, false, 1, 1, false), || unsafe {
        let (a, b) = drained_live_cycle();
        let s0 = collector::stats();
        bork_arena_release_strong(b); // E1: decrements=1 (pressure) and pending_since=sp0
        // At K=1, the first counted safepoint hits both progress (age=1>=1) and pressure (1>=1).
        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
        let s1 = collector::stats();
        assert_eq!(s1.activations - s0.activations, 1, "must activate before collecting");
        assert_eq!(s1.cause_active - s0.cause_active, 1, "active has higher priority than pressure");
        assert_eq!(s1.cause_pressure - s0.cause_pressure, 0);
        assert_cause_sum();
        assert!(!alive(a) && !alive(b));
    });
}

#[test]
fn work_zero_never_triggers_empty_pressure_and_skips_when_polled() {
    collector_test(cfg(GcMode::Tracing, false, 10, 0, false), || unsafe {
        let (a, b) = drained_live_cycle();
        let _ = bork_arena_alloc(a, 16_384, 8);
        assert!(!pending());
        assert_eq!(flag(), 0);
        let s0 = collector::stats();
        assert_eq!(collect_once(Entry::Poll), Outcome::Skipped);
        let s1 = collector::stats();
        assert_eq!(s1.skipped - s0.skipped, 1);
        assert_eq!(s1.counted_polls - s0.counted_polls, 0);
        assert_eq!(s1.collections - s0.collections, 0);
        bork_arena_release_strong(b);
        // WORK=0 with pending still collects immediately (historical pending-driven behavior).
        assert_eq!(flag(), 1);
        let s2 = collector::stats();
        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
        let s3 = collector::stats();
        assert_eq!(s3.cause_pressure - s2.cause_pressure, 1);
        assert_eq!(s3.activations - s2.activations, 0);
        assert!(!alive(a) && !alive(b));
    });
}

#[test]
fn eager_takes_priority_over_pressure_and_active() {
    collector_test(cfg(GcMode::Tracing, true, 1, 1, false), || unsafe {
        let (a, b) = drained_live_cycle();
        let s0 = collector::stats();
        bork_arena_release_strong(b);
        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
        let s1 = collector::stats();
        assert_eq!(s1.activations - s0.activations, 1, "progress still activates");
        assert_eq!(s1.cause_eager - s0.cause_eager, 1, "eager has priority over active and pressure");
        assert_cause_sum();
        assert!(!alive(a) && !alive(b));
    });
}

#[test]
fn stamp_is_immutable_within_generation_and_cleared_on_take() {
    collector_test(cfg(GcMode::Rc, false, 5, u64::MAX, true), || unsafe {
        let (a, b) = drained_live_cycle();
        bork_arena_release_strong(b); // event 1
        assert_eq!(collect_once(Entry::Poll), Outcome::Deferred); // sp advances by 1
        let snap1 = trigger_snap();
        assert_eq!(snap1.3, 1, "gen_events == 1");
        assert!(snap1.5.is_some() && snap1.6, "both pending_since and gen_t0 stamped");
        // Second event on already-buffered arena `b` still bumps gen_events, never resets stamp!
        bork_arena_retain_strong(b);
        bork_arena_release_strong(b);
        let snap2 = trigger_snap();
        assert_eq!(snap2.3, 2, "accepted duplicate candidate still increments gen_events");
        assert_eq!(snap2.5, snap1.5, "pending_since must not reset");
        assert!(snap2.6);
        let sp_before = snap2.2;
        assert_eq!(collector::force_collect(), 2);
        let snap3 = trigger_snap();
        assert_eq!((snap3.0, snap3.1, snap3.3, snap3.5, snap3.6), (0, 0, 0, None, false));
        assert_eq!(snap3.2, sp_before, "safepoint clock must not reset on take_generation");
        assert!(!alive(a) && !alive(b));
    });
}

#[test]
fn force_collect_pre_gate_blocked_and_does_not_activate_drain() {
    collector_test(cfg(GcMode::Tracing, false, 10, u64::MAX, false), || unsafe {
        let a = dynamic();
        assert_eq!(collector::force_collect(), -1);
        let b = dynamic();
        handle(b, a);
        bork_arena_release_strong(a);
        assert!(collector::force_collect() >= 0);
        assert!(!RUNTIME.with(|r| r.borrow().trigger.active), "force must not activate active drain");
        // Blocked force does not touch trigger state.
        bork_arena_retain_strong(b);
        bork_arena_release_strong(b);
        let snap = trigger_snap();
        RUNTIME.with(|r| {
            let _shared = r.borrow();
            assert_eq!(collector::force_collect(), -2);
            assert_eq!(collect_once(Entry::Poll), Outcome::Blocked);
        });
        assert_eq!(trigger_snap(), snap, "blocked entries must not mutate trigger state");
        bork_arena_release_strong(b);
    });
    // Forced collection while active drain is armed clears active once pending drains and counts cause_forced.
    collector_test(cfg(GcMode::Tracing, false, 1, u64::MAX, false), || unsafe {
        let (a, b) = drained_live_cycle();
        let survivor = dynamic();
        handle(a, survivor);
        assert_ne!(collector::force_collect(), -2);
        bork_arena_release_strong(b);
        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
        assert!(RUNTIME.with(|r| r.borrow().trigger.active), "active stays armed for G2");
        assert!(pending());
        let s0 = collector::stats();
        assert_eq!(collector::force_collect(), 0);
        let s1 = collector::stats();
        assert_eq!(s1.cause_forced - s0.cause_forced, 1);
        assert!(!pending());
        assert!(!RUNTIME.with(|r| r.borrow().trigger.active), "active clears once drained");
        bork_arena_release_strong(survivor);
    });
}

/// An event for an arena that is Alive and dynamic but missing from D. The policy trusts the control (#518) and would accept it; `check_member` stops the
/// event before that, so the broken D is noticed and the policy has done nothing. The ordinary runtime, without the check, queues the arena.
#[test]
fn rejected_event_outside_d_counts_pressure_without_creating_generation() {
    collector_test(cfg(GcMode::Rc, false, 5, 100, true), || unsafe {
        let (a, b) = drained_live_cycle();
        // Create an arena whose id is deliberately removed from D (simulates outside-D target for R).
        let outside = dynamic();
        let out_id = ArenaId::from_token(outside);
        bork_arena_retain_strong(outside);
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().remove(out_id));
        let before = trigger_snap();
        #[cfg(feature = "debug-runtime")]
        debug::ledger::release_raw(outside.addr());
        // E1 on outside-D arena, through the function behind the ABI: that one aborts on a panic.
        let panic = std::panic::catch_unwind(|| release_strong_internal(outside)).expect_err("a D that lost a live arena must be noticed");
        assert!(panic.downcast_ref::<String>().is_some_and(|m| m.contains("D and the control of arena")), "{panic:?}");
        let after = trigger_snap();
        assert_eq!(after.0, before.0 + 1, "rejected E1 still counts toward pressure decrements");
        assert_eq!(after.3, before.3, "rejected E1 must not increment gen_events");
        assert_eq!(after.5, before.5, "rejected E1 must not set pending_since");
        assert_eq!(after.6, before.6, "rejected E1 must not set gen_t0");
        assert!(!pending(), "rejected E1 must not create pending work");
        // Restore membership before cleanup.
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().insert(out_id));
        bork_arena_release_strong(outside);
        bork_arena_release_strong(b);
        let _ = collector::force_collect();
        assert!(!alive(a) && !alive(b));
    });
}

/// The rejection that a program can reach: E2 of an owner outside D, a lexical arena.
#[test]
fn an_internalization_outside_d_creates_no_generation() {
    for mode in [GcMode::Rc, GcMode::RcHybrid] {
        collector_test(cfg(mode, false, 5, 100, true), || unsafe {
            let (_a, b) = drained_live_cycle();
            let lexical = bork_arena_push();
            let slot = slot_in(lexical);
            let before = trigger_snap();
            crate::refs::bork_arena_register_ref_drop(lexical, slot);
            assert_eq!(trigger_snap(), before, "no pressure, no event, no stamp");
            assert!(!pending() && flag() == 0);
            bork_arena_pop(lexical);
            bork_arena_release_strong(b);
        });
    }
}

// ---- B2: generation preservation & pressure before progress -------------------------------------------------------

#[test]
fn pressure_before_k_creating_new_generation_never_loses_work() {
    for mode in [GcMode::Tracing, GcMode::Rc, GcMode::RcHybrid] {
        collector_test(cfg(mode, false, 3, 2, true), move || unsafe {
            let (a, b) = drained_live_cycle();
            let survivor = dynamic();
            handle(a, survivor); // destroying `a` emits E1 on survivor into G2
            // Drain setup work (store_take_adaptive drops its temporary incoming handle = 1 E1).
            assert_ne!(collector::force_collect(), -2);
            assert!(!pending());
            bork_arena_release_strong(b); // E1: decrements=1, pending_since=sp0
            assert_eq!(collect_once(Entry::Poll), Outcome::Deferred); // sp=1
            // Push pressure to threshold=2 via allocation before K=3.
            let _ = bork_arena_alloc(survivor, BYTES_PER_WORK as usize, 8);
            assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2)); // sp=2: pressure collects G1
            assert!(!alive(a) && !alive(b), "{mode:?}: original dead cohort reclaimed at pressure");
            assert!(alive(survivor));
            // G2 from destroy_set must survive and be stamped at sp=2.
            assert!(pending(), "{mode:?}: G2 must remain pending");
            assert_eq!(flag(), 1);
            let g2_stamp = trigger_snap().5;
            assert_eq!(g2_stamp, Some(2), "{mode:?}: G2 stamped at sp=2");
            // With WORK=2 and no new pressure, G2 waits K=3 counted safepoints (sp 3,4 deferred; sp 5 collects).
            assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
            assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
            assert_eq!(collect_once(Entry::Poll), Outcome::Collected(0));
            assert!(!pending());
            assert_eq!(flag(), 0);
            bork_arena_release_strong(survivor);
        });
    }
}

#[test]
fn active_drain_stays_armed_when_destroy_set_produces_new_generation() {
    for mode in [GcMode::Tracing, GcMode::Rc, GcMode::RcHybrid] {
        collector_test(cfg(mode, false, 2, u64::MAX, false), move || unsafe {
            let (a, b) = drained_live_cycle();
            let survivor = dynamic();
            handle(a, survivor);
            bork_arena_release_strong(b);
            assert_eq!(collect_once(Entry::Poll), Outcome::Deferred); // sp=1
            assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2)); // sp=2: active drain starts
            assert!(RUNTIME.with(|r| r.borrow().trigger.active), "{mode:?}: active must stay on for G2");
            assert!(pending() && flag() == 1);
            // Next single safepoint immediately drains G2 (no waiting another K!).
            assert_eq!(collect_once(Entry::Poll), Outcome::Collected(0));
            assert!(!RUNTIME.with(|r| r.borrow().trigger.active), "{mode:?}: active clears once drained");
            assert!(!pending() && flag() == 0);
            bork_arena_release_strong(survivor);
        });
    }
}

#[test]
fn r_hybrid_overflow_and_full_transition_preserve_candidates_with_triggers() {
    collector_test(cfg(GcMode::RcHybrid, false, 3, u64::MAX, false), || unsafe {
        let (a, b) = drained_live_cycle();
        let mut keepers = Vec::with_capacity(CANDIDATE_CAP + 1);
        for _ in 0..=CANDIDATE_CAP {
            let k = dynamic();
            bork_arena_retain_strong(k);
            bork_arena_release_strong(k);
            keepers.push(k);
        }
        assert!(RUNTIME.with(|r| r.borrow().policy.full_requested()));
        bork_arena_release_strong(b);
        assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
        assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
        assert!(!alive(a) && !alive(b));
        assert!(keepers.iter().all(|&k| alive(k)));
        assert!(!RUNTIME.with(|r| r.borrow().policy.full_requested()));
        for k in keepers {
            bork_arena_release_strong(k);
        }
    });
}

// ---- B2: accounting (§22.4) ---------------------------------------------------------------------------------------

unsafe fn open_gate_quiet() -> (*mut c_void, *mut c_void) {
    let a = dynamic();
    let b = dynamic();
    handle(b, a);
    for _ in 0..4 {
        if !pending() {
            break;
        }
        let _ = collector::force_collect();
    }
    RUNTIME.with(|r| {
        let _ = r.borrow_mut().trigger.take_generation();
    });
    (a, b)
}

#[test]
fn accounting_small_paged_grow_align_and_promotion_match_allocator() {
    // Small mode (force_paged = false), independent of BORK_ARENA_PAGED in the process environment.
    collector_test(cfg(GcMode::Tracing, false, 100, u64::MAX, false), || unsafe {
        struct ResetForcePaged(Option<bool>);
        impl Drop for ResetForcePaged {
            fn drop(&mut self) {
                FORCE_PAGED_OVERRIDE.set(self.0);
            }
        }
        let _force_small = ResetForcePaged(FORCE_PAGED_OVERRIDE.replace(Some(false)));
        let (a, b) = open_gate_quiet();
        assert_eq!(alloc_bytes(), 0);

        // 1. Zero-sized alloc (0 in release, MIN_CLASS=16 in debug-runtime).
        let _z = bork_arena_alloc(a, 0, 1);
        let z_expected = block_size(storage_size(0)) as u64;
        assert_eq!(alloc_bytes(), z_expected, "zero-sized alloc");

        // 2. Small alloc.
        let p = bork_arena_alloc(a, 24, 8);
        assert_eq!(alloc_bytes(), z_expected + 24, "small alloc");

        // 3. Grow Small in place (24 -> 32 within class 32).
        let p2 = bork_arena_grow(a, p, 24, 32, 8);
        assert_eq!(p2, p);
        assert_eq!(alloc_bytes(), z_expected + 32, "grow small in place delta");

        // 4. Grow Small with move (32 -> 64 moves to class 64: counts full new block).
        let p3 = bork_arena_grow(a, p2, 32, 64, 8);
        assert_ne!(p3, p2);
        assert_eq!(alloc_bytes(), z_expected + 32 + 64, "grow small moving counts full new block");

        // 5. Promotion via alloc (size > LARGE_THRESHOLD): counts block_size(storage_size(size)).
        let before = alloc_bytes();
        let big = bork_arena_alloc(a, 3000, 8);
        assert_eq!(alloc_bytes(), before + 3000, "promotion via alloc");

        // 6. Paged grow in place (3000 -> 3500 inside same page).
        let before = alloc_bytes();
        let big2 = bork_arena_grow(a, big, 3000, 3500, 8);
        assert_eq!(big2, big);
        assert_eq!(alloc_bytes(), before + 500, "paged grow in place delta");

        // 7. Realloc large block + increased alignment moving large grow.
        let before = alloc_bytes();
        let lg = bork_arena_alloc(a, 8192, 16);
        assert_eq!(alloc_bytes(), before + 8192);
        let before = alloc_bytes();
        let lg2 = bork_arena_grow(a, lg, 8192, 12288, 16);
        assert_eq!(alloc_bytes(), before + 4096, "large realloc counts delta");
        let before = alloc_bytes();
        let _lg3 = bork_arena_grow(a, lg2, 12288, 16384, 4096);
        assert_eq!(alloc_bytes(), before + 16384, "stricter align moving grow counts full new block");

        // 8. Promotion via grow on a recycled Paged arena must NOT count historical allocated_total!
        let rec = dynamic();
        let _ = bork_arena_alloc(rec, 3000, 8); // promote -> allocated_total = 3000
        bork_arena_release_strong(rec); // returns Paged arena (allocated_total = 3000) to pool.free
        let victim = dynamic();
        let s = bork_arena_alloc(victim, 32, 8);
        let before = alloc_bytes();
        let _ = bork_arena_grow(victim, s, 32, 3000, 8); // promotes using recycled arena!
        assert_eq!(alloc_bytes(), before + 3000, "promotion via grow must not include historical allocated_total");

        // 9. Lexical allocation does NOT count.
        let before = alloc_bytes();
        let lex = bork_arena_push();
        let _ = bork_arena_alloc(lex, 4096, 8);
        assert_eq!(alloc_bytes(), before, "lexical alloc must not be charged");
        bork_arena_pop(lex);

        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        bork_arena_release_strong(victim);
    });
}

#[test]
fn accounting_sums_small_allocs_before_division_and_ignores_pre_gate_and_off() {
    collector_test(cfg(GcMode::Tracing, false, 100, 1, false), || unsafe {
        // Pre-gate dynamic allocations must not be charged.
        let pre = dynamic();
        let _ = bork_arena_alloc(pre, 8192, 8);
        assert_eq!(alloc_bytes(), 0);
        let (_a, _b) = open_gate_quiet();
        assert_eq!(flag(), 0);
        // Many small allocations summing to 4095 bytes: still work = 0, flag stays 0.
        for _ in 0..255 {
            let _ = bork_arena_alloc(pre, 16, 8);
        }
        let _ = bork_arena_alloc(pre, 15, 8); // block_size(15) = 16 -> total 4096!
        assert_eq!(alloc_bytes(), 4096);
        assert_eq!(flag(), 1, "exact boundary crossing flips flag");
        bork_arena_release_strong(pre);
    });
    // Sub-boundary check: 255 * 16 = 4080 bytes < 4096 -> work 0, flag stays 0.
    collector_test(cfg(GcMode::Tracing, false, 100, 1, false), || unsafe {
        let (a, b) = open_gate_quiet();
        for _ in 0..255 {
            let _ = bork_arena_alloc(a, 16, 8);
        }
        assert_eq!(alloc_bytes(), 4080);
        assert_eq!(RUNTIME.with(|r| r.borrow().trigger.work()), 0);
        assert_eq!(flag(), 0);
        let _ = bork_arena_alloc(a, 16, 8);
        assert_eq!(alloc_bytes(), 4096);
        assert_eq!(flag(), 1);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
    });
    // Off mode does zero accounting even after gate opens.
    collector_test(cfg(GcMode::Off, false, 1, 1, false), || unsafe {
        let a = dynamic();
        let b = dynamic();
        handle(b, a);
        let _ = bork_arena_alloc(a, 8192, 8);
        bork_arena_retain_strong(a);
        bork_arena_release_strong(a);
        assert_eq!((alloc_bytes(), decrements()), (0, 0));
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
    });
}

// ---- B2: telemetry & reclamation latency (§22.5, §22.6) -----------------------------------------------------------

#[test]
fn timing_percentiles_empty_none_and_overflow_flag() {
    assert_eq!(nearest_rank_percentile(&[], 50), None);
    let mut t = TimingState::default();
    let empty = collector::TimingSummary::from_state(&t);
    assert_eq!(empty.pause_p50_ns, None);
    assert_eq!(empty.pause_max_ns, None);
    assert_eq!(empty.gen_age_sp_max, None);
    assert_eq!(empty.rlat_sp, None);
    assert!(!empty.samples_overflow);

    for v in [10, 20, 30, 40, 50, 60, 70, 80, 90, 100] {
        t.push_pause(v, 10);
    }
    let s = collector::TimingSummary::from_state(&t);
    assert_eq!(s.pause_n, 10);
    assert_eq!(s.pause_p50_ns, Some(50));
    assert_eq!(s.pause_p95_ns, Some(100));
    assert_eq!(s.pause_p99_ns, Some(100));
    assert_eq!(s.pause_max_ns, Some(100));
    assert!(!s.samples_overflow);

    t.push_pause(999, 10);
    let s2 = collector::TimingSummary::from_state(&t);
    assert!(s2.samples_overflow, "overflow must be flagged, never silently dropped");
    assert_eq!(s2.pause_n, 10);
    assert_eq!(s2.pause_max_ns, Some(999));
}

#[test]
fn timing_disabled_records_no_samples_and_reclamation_latency_validates_clean_case() {
    // Timing disabled: zero samples collected.
    collector_test(cfg(GcMode::Tracing, false, 1, u64::MAX, false), || unsafe {
        let (a, b) = drained_live_cycle();
        bork_arena_release_strong(b);
        safepoint();
        assert!(!alive(a) && !alive(b));
        let t = collector::timing_summary();
        assert_eq!(t.pause_n, 0);
        assert_eq!(t.gen_n, 0);
        assert_eq!(t.rlat_sp, None);
    });
    // Timing enabled: positive reclamation latency case for K=3.
    collector_test(cfg(GcMode::Tracing, false, 3, u64::MAX, true), || unsafe {
        let (_a, b) = drained_live_cycle();
        bork_arena_release_strong(b);
        assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
        assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
        let t = collector::timing_summary();
        assert_eq!(t.prev_left_pending, 0);
        assert_eq!(t.first_gen_events, 1);
        assert_eq!(t.first_destroyed, 2);
        assert_eq!(t.rlat_sp, Some(3));
        assert!(t.rlat_ns.is_some());
        assert_eq!(t.pause_n, t.gen_n as usize);
        assert!(t.reclaim_ns <= t.destroy_ns);
        assert_cause_sum();
    });
    // Negative case: extra E1 event makes first_gen_events == 2.
    collector_test(cfg(GcMode::Tracing, false, 2, u64::MAX, true), || unsafe {
        let (a, b) = drained_live_cycle();
        bork_arena_release_strong(b);
        bork_arena_retain_strong(a);
        bork_arena_release_strong(a); // extra E1 event
        assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
        let t = collector::timing_summary();
        assert_eq!(t.first_gen_events, 2, "validator must see extra event");
    });
}

#[cfg(feature = "debug-runtime")]
#[test]
fn backward_lease_counters_match_debug_ledger_in_off_and_on_modes() {
    for mode in [GcMode::Off, GcMode::Tracing, GcMode::Rc] {
        collector_test(cfg(mode, false, 1, 0, false), move || unsafe {
            let a = dynamic();
            let b = dynamic();
            let c = dynamic();
            handle(b, a); // 1 adaptive backward
            bork_arena_root_strong_if_dynamic(c, a); // 1 hidden backward
            let (ab, hb) = RUNTIME.with(|r| {
                let st = r.borrow();
                (st.adaptive_backward, st.hidden_backward)
            });
            let lc = debug::ledger::counters();
            assert_eq!((ab, hb), (lc.adaptive_backward, lc.hidden_backward), "{mode:?}");
            // `handle` calls `create_adaptive` + `store_take_adaptive` (which calls `rehome`), attributing 2 backward leases.
            assert_eq!((ab, hb), (2, 1), "{mode:?}");
            bork_arena_release_strong(a);
            bork_arena_release_strong(b);
            bork_arena_release_strong(c);
            let _ = collector::force_collect();
        });
    }
}

#[test]
fn snapshot_prints_without_timing_and_does_not_enter_collector() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["arena::trigger_tests::snapshot_child_body", "--exact", "--nocapture"])
        .env("BORK_TRIGGER_SNAPSHOT_CHILD", "1")
        .env("BORK_ARENA_SNAPSHOT_ON", "1001,1002")
        .env("BORK_ADAPTIVE_GC", "tracing")
        .env("BORK_ADAPTIVE_GC_TIMING", "0")
        .env_remove("BORK_ADAPTIVE_GC_EAGER")
        .env_remove("BORK_ADAPTIVE_GC_K")
        .env_remove("BORK_ADAPTIVE_GC_WORK")
        .env("BORK_ARENA_STATS", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("bork arena snapshot: marker=1001 "), "{stderr}");
    assert!(stderr.contains("bork arena snapshot: marker=1002 "), "{stderr}");
    assert!(!stderr.contains("bork gc timing:"), "snapshot must not enable timing:\n{stderr}");
    assert!(stderr.contains("timing=0"), "{stderr}");
    assert!(stderr.contains("polls=0 "), "{stderr}");
    assert!(stderr.contains("collections=0 "), "{stderr}");
}

#[test]
fn snapshot_child_body() {
    if std::env::var_os("BORK_TRIGGER_SNAPSHOT_CHILD").is_none() {
        return;
    }
    unsafe {
        let a = dynamic();
        crate::bork_println_i64(1001);
        let _ = bork_arena_alloc(a, 64, 8);
        crate::bork_println_i64(1002);
        bork_arena_release_strong(a);
    }
}

#[test]
fn invalid_k_and_work_abort_in_child_process() {
    for (var, bad) in [
        ("BORK_ADAPTIVE_GC_K", "0"),
        ("BORK_ADAPTIVE_GC_K", "-1"),
        ("BORK_ADAPTIVE_GC_K", "0x10"),
        ("BORK_ADAPTIVE_GC_K", "18446744073709551616"),
        ("BORK_ADAPTIVE_GC_WORK", " 1"),
        ("BORK_ADAPTIVE_GC_WORK", "+1"),
        ("BORK_ADAPTIVE_GC_WORK", "1e3"),
        ("BORK_ADAPTIVE_GC_TIMING", "2"),
    ] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["arena::trigger_tests::config_child_body", "--exact", "--nocapture"])
            .env("BORK_TRIGGER_CONFIG_CHILD", "1")
            .env("BORK_ADAPTIVE_GC", "tracing")
            .env_remove("BORK_ADAPTIVE_GC_EAGER")
            .env_remove("BORK_ADAPTIVE_GC_K")
            .env_remove("BORK_ADAPTIVE_GC_WORK")
            .env_remove("BORK_ADAPTIVE_GC_TIMING")
            .env_remove("BORK_ARENA_SNAPSHOT_ON")
            .env(var, bad)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{var}={bad} must abort");
        assert!(stderr.contains(&format!("bork: gc config: {var}=")), "{var}={bad}: {stderr}");
    }
}

#[test]
fn timing_child_body() {
    if std::env::var_os("BORK_TRIGGER_TIMING_CHILD").is_none() {
        return;
    }
    unsafe {
        let (a, b) = drained_live_cycle();
        bork_arena_release_strong(b);
        safepoint();
        assert!(!alive(a) && !alive(b));
    }
}

#[test]
fn timing_enabled_reaches_teardown_and_prints_summary() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["arena::trigger_tests::timing_child_body", "--exact", "--nocapture"])
        .env("BORK_TRIGGER_TIMING_CHILD", "1")
        .env("BORK_ADAPTIVE_GC", "tracing")
        .env("BORK_ADAPTIVE_GC_TIMING", "1")
        .env_remove("BORK_ADAPTIVE_GC_EAGER")
        .env_remove("BORK_ADAPTIVE_GC_K")
        .env_remove("BORK_ADAPTIVE_GC_WORK")
        .env_remove("BORK_ARENA_SNAPSHOT_ON")
        .env("BORK_ARENA_STATS", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "timing teardown must not abort:\n{stderr}");
    assert!(stderr.contains("bork gc timing: status=ok "), "missing timing line:\n{stderr}");
    assert!(stderr.contains("timing=1"), "{stderr}");
}

#[test]
fn config_child_body() {
    if std::env::var_os("BORK_TRIGGER_CONFIG_CHILD").is_none() {
        return;
    }
    let _ = unsafe { dynamic() };
}

// ---- Deterministic timing boundary contract tests (#394) -----------------------------------------------------------

pub(super) struct ProbeGuard;

impl ProbeGuard {
    pub(super) fn install(step_ns: impl Fn(&'static str) -> u64 + 'static) -> Self {
        collector::TIMING_PROBE.with(|slot| {
            *slot.borrow_mut() = Some(collector::TimingProbe::new(step_ns));
        });
        Self
    }

    fn take(&self) -> (usize, Vec<(&'static str, u64)>) {
        collector::TIMING_PROBE.with(|slot| {
            let p = slot.borrow_mut().take().expect("probe installed");
            (p.calls, p.events)
        })
    }

    fn reset(&self) {
        collector::TIMING_PROBE.with(|slot| {
            if let Some(p) = slot.borrow_mut().as_mut() {
                p.calls = 0;
                p.events.clear();
            }
        });
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        collector::TIMING_PROBE.with(|slot| {
            let _ = slot.borrow_mut().take();
        });
    }
}

fn phase_step(name: &'static str) -> u64 {
    match name {
        "take_work" => 11,
        "take_generation" => 13,
        "analyze_with" => 17,
        "charge" => 19,
        "destroy_set_enter" => 23,
        "reclaim_loop" => 29,
        "destroy_set_exit" => 31,
        "destroy_set_empty" => 37,
        _ => 0,
    }
}

#[test]
fn timing_boundaries_cover_take_work_through_destroy_set_deterministically() {
    // Non-empty garbage collection: clock placement and exact summed durations.
    collector_test(cfg(GcMode::Tracing, false, 1, u64::MAX, true), || unsafe {
        let (_a, b) = drained_live_cycle();
        collector::reset_timing();
        let probe = ProbeGuard::install(phase_step);
        bork_arena_release_strong(b); // records gen_t0 via clock
        let (gen_calls, gen_events) = collector::TIMING_PROBE.with(|s| {
            let p = s.borrow();
            let p = p.as_ref().unwrap();
            (p.calls, p.events.clone())
        });
        assert_eq!(gen_calls, 1, "gen_t0 must be stamped once");
        let gen_t0 = gen_events[0].1;
        probe.reset();

        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
        let (calls, events) = probe.take();
        let names: Vec<&'static str> = events.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            vec![
                "clock",             // pause_t0 BEFORE take_work
                "take_work",
                "take_generation",
                "analyze_with",
                "charge",
                "clock",             // destroy_t0 BEFORE destroy_set_timed
                "destroy_set_enter",
                "clock",             // reclaim_t0 BEFORE Phase 4 loop
                "reclaim_loop",
                "clock",             // reclaim_end AFTER Phase 4 loop
                "destroy_set_exit",
                "clock",             // destroy_end AFTER destroy_set_timed
            ],
            "clock ordering contract violated: {events:?}"
        );
        assert_eq!(calls, 5, "exactly 5 clock calls for a non-empty timed collection");
        let t = collector::timing_summary();
        let expected_analysis = 11 + 13 + 17 + 19;
        let expected_reclaim = 29;
        let expected_destroy = 23 + 29 + 31;
        let expected_pause = expected_analysis + expected_destroy;
        assert_eq!(t.analysis_ns, expected_analysis);
        assert_eq!(t.reclaim_ns, expected_reclaim);
        assert_eq!(t.destroy_ns, expected_destroy);
        assert!(t.reclaim_ns <= t.destroy_ns);
        assert_eq!(t.pause_max_ns, Some(expected_pause));
        assert_eq!(t.pause_p50_ns, Some(expected_pause));
        let pause_t0 = events[0].1;
        assert_eq!(t.gen_age_ns_max, Some(pause_t0 - gen_t0));
        assert_eq!(t.rlat_ns, Some((pause_t0 - gen_t0) + expected_analysis + 23 + expected_reclaim));
    });
}

#[test]
fn timing_boundaries_empty_garbage_set_records_zero_reclaim_and_covers_analysis_and_destroy() {
    collector_test(cfg(GcMode::Tracing, false, 100, 1, true), || unsafe {
        let (a, b) = drained_live_cycle();
        collector::reset_timing();
        let probe = ProbeGuard::install(phase_step);
        let _ = bork_arena_alloc(a, BYTES_PER_WORK as usize, 8);
        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(0));
        let (calls, events) = probe.take();
        let names: Vec<&'static str> = events.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            vec![
                "clock",
                "take_work",
                "take_generation",
                "analyze_with",
                "charge",
                "clock",
                "destroy_set_empty",
                "clock",
            ],
            "empty garbage clock ordering violated: {events:?}"
        );
        assert_eq!(calls, 3, "empty destroy_set must not read clock for reclaim");
        let t = collector::timing_summary();
        assert_eq!(t.analysis_ns, 11 + 13 + 17 + 19);
        assert_eq!(t.reclaim_ns, 0);
        assert_eq!(t.destroy_ns, 37);
        assert_eq!(t.pause_max_ns, Some(11 + 13 + 17 + 19 + 37));
        bork_arena_release_strong(b);
    });
}

#[test]
fn timing_false_and_non_collecting_polls_make_zero_clock_calls() {
    // timing=false: zero clock calls across note_event + full collection + destroy_set.
    collector_test(cfg(GcMode::Tracing, false, 1, u64::MAX, false), || unsafe {
        let (_a, b) = drained_live_cycle();
        let probe = ProbeGuard::install(phase_step);
        bork_arena_release_strong(b);
        assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2));
        let (calls, events) = probe.take();
        assert_eq!(calls, 0, "timing=false must never read clock: {events:?}");
        assert!(events.iter().all(|(n, _)| !n.ends_with("clock")));
    });
    // timing=true: pre-gate, skipped, deferred, and blocked polls must not read clock.
    collector_test(cfg(GcMode::Tracing, false, 3, u64::MAX, true), || unsafe {
        let a = dynamic();
        let probe = ProbeGuard::install(phase_step);
        assert_eq!(collect_once(Entry::Poll), Outcome::PreGate);
        let (calls, events) = collector::TIMING_PROBE.with(|s| {
            let p = s.borrow();
            let p = p.as_ref().unwrap();
            (p.calls, p.events.len())
        });
        assert_eq!((calls, events), (0, 0), "pre-gate poll must not read clock");
        drop(probe);

        let b = dynamic();
        handle(a, b);
        handle(b, a);
        bork_arena_release_strong(a);
        for _ in 0..8 {
            if !pending() {
                break;
            }
            assert_ne!(collector::force_collect(), -2);
        }
        let probe = ProbeGuard::install(phase_step);
        assert_eq!(collect_once(Entry::Poll), Outcome::Skipped);
        bork_arena_release_strong(b); // 1 clock call for gen_t0
        let gen_calls = collector::TIMING_PROBE.with(|s| s.borrow().as_ref().unwrap().calls);
        assert_eq!(gen_calls, 1);
        probe.reset();

        assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
        RUNTIME.with(|r| {
            let _shared = r.borrow();
            assert_eq!(collect_once(Entry::Poll), Outcome::Blocked);
        });
        let (calls, events) = probe.take();
        assert_eq!(calls, 0, "skipped/deferred/blocked polls must not read clock: {events:?}");
        assert!(events.iter().all(|(n, _)| !n.ends_with("clock")), "{events:?}");
    });
}

// ---- M9a: analysis-work telemetry (#498) --------------------------------------------------------------------------

/// What `BORK_ARENA_STATS` or a snapshot marker does at construction (timing does it too).
fn count_work() {
    RUNTIME.with(|r| r.borrow_mut().count_work = true);
}

/// Re-arms an incremental candidate on the live cycle held through `b`, then collects.
unsafe fn one_live_analysis(b: *mut c_void) {
    bork_arena_retain_strong(b);
    bork_arena_release_strong(b);
    assert_eq!(collect_once(Entry::Poll), Outcome::Collected(0));
}

#[test]
fn work_counts_each_real_analysis_of_a_live_cycle() {
    for (mode, kind) in [(GcMode::Rc, collector::WORK_INCREMENTAL), (GcMode::Tracing, collector::WORK_FULL)] {
        collector_test(cfg(mode, false, 1, u64::MAX, false), move || unsafe {
            count_work();
            let (_a, b) = drained_live_cycle();
            collector::reset_work();
            for _ in 0..3 {
                one_live_analysis(b);
            }
            let totals = collector::work_totals();
            let w = totals[kind];
            assert_eq!((w.analyses, w.members, w.edges, w.no_garbage_analyses, w.empty_analyzed_sets), (3, 6, 6, 3, 0), "{mode:?}");
            assert_eq!(w.seeds, if mode == GcMode::Rc { 3 } else { 0 }, "{mode:?}");
            assert_eq!(totals[1 - kind], collector::WorkTotals::default(), "{mode:?}");
            assert_eq!(collector::timing_work().0, [collector::TimingWork::default(); 2], "timing off records no timing work");
        });
    }
}

#[test]
fn polls_without_an_analysis_add_no_work() {
    let none = [collector::WorkTotals::default(); 2];
    collector_test(cfg(GcMode::Off, false, 1, 0, false), move || unsafe {
        count_work();
        let a = dynamic();
        let b = dynamic();
        handle(b, a);
        safepoint();
        collect_once(Entry::Poll);
        assert_eq!(collector::work_totals(), none);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
    });
    collector_test(cfg(GcMode::Rc, false, 1, u64::MAX, false), move || unsafe {
        count_work();
        let a = dynamic();
        assert_eq!(collect_once(Entry::Poll), Outcome::PreGate);
        assert_eq!(collector::work_totals(), none);
        bork_arena_release_strong(a);
    });
    collector_test(cfg(GcMode::Rc, false, 3, u64::MAX, false), move || unsafe {
        count_work();
        let (_a, b) = drained_live_cycle();
        collector::reset_work();
        assert_eq!(collect_once(Entry::Poll), Outcome::Skipped);
        bork_arena_retain_strong(b);
        bork_arena_release_strong(b);
        assert_eq!(collect_once(Entry::Poll), Outcome::Deferred);
        RUNTIME.with(|r| {
            let _held = r.borrow();
            assert_eq!(collect_once(Entry::Poll), Outcome::Blocked);
        });
        assert_eq!(collector::work_totals(), none);
    });
}

#[test]
fn work_totals_separate_empty_from_no_garbage_and_never_wrap() {
    let mut w = collector::WorkTotals::default();
    w.record(&policy::Stats::default(), 0, 0);
    w.record(&policy::Stats { members: 5, ..Default::default() }, 0, 0);
    assert_eq!((w.analyses, w.empty_analyzed_sets, w.no_garbage_analyses, w.members), (2, 1, 2, 5));
    w.members = u64::MAX - 1;
    w.record(&policy::Stats { members: 5, ..Default::default() }, 0, 1);
    assert_eq!(w.members, u64::MAX);
    assert!(w.overflowed());
}

fn set(tag: u64, members: usize) -> (policy::Stats, Option<policy::SetIdentity>) {
    let identity = Some(policy::SetIdentity { members, hash_lo: tag, hash_hi: !tag });
    (policy::Stats { members, edges: 2 * members, ..Default::default() }, identity)
}

/// `TimingState::record_analysis` for a synthetic `set`.
fn rec(t: &mut TimingState, kind: usize, (stats, identity): (policy::Stats, Option<policy::SetIdentity>), garbage: usize, analysis_ns: u64, destroy_ns: u64, cap: usize) {
    t.record_analysis(kind, stats, identity, garbage, analysis_ns, destroy_ns, cap);
}

#[test]
fn revisited_sets_are_classified_and_capped() {
    let (full, inc) = (collector::WORK_FULL, collector::WORK_INCREMENTAL);
    let mut t = TimingState::default();
    for tag in [1, 2, 1, 2] {
        rec(&mut t, full, set(tag, 3), 0, 10, 1, 8);
    }
    let w = t.work[full];
    assert_eq!((w.new_set_observations, w.revisited_sets, w.revisited_members, w.revisited_edges), (2, 2, 6, 12));
    assert_eq!((w.analysis_ns, w.destroy_ns), (40, 4));
    // A set first seen by Full and repeated by Incremental is an Incremental revisit.
    rec(&mut t, inc, set(1, 3), 0, 0, 0, 8);
    assert_eq!(t.work[inc].revisited_sets, 1);
    rec(&mut t, inc, (policy::Stats::default(), None), 0, 0, 0, 8);
    assert_eq!(t.work[inc].empty_sets, 1);

    let mut t = TimingState::default();
    for tag in [1, 2, 1] {
        rec(&mut t, full, set(tag, 3), 0, 0, 0, 1);
    }
    // A set with garbage cannot recur, so it needs no slot even at the cap.
    rec(&mut t, full, set(9, 3), 1, 0, 0, 1);
    let w = t.work[full];
    assert_eq!((w.new_set_observations, w.unidentified_sets, w.revisited_sets), (2, 1, 1));
    assert_eq!(w.empty_sets + w.new_set_observations + w.revisited_sets + w.unidentified_sets, 4);
}

#[test]
fn set_identity_ignores_order_and_only_exists_with_timing() {
    for timing in [false, true] {
        collector_test(cfg(GcMode::Rc, false, 1, u64::MAX, timing), move || unsafe {
            let (a, b) = drained_live_cycle();
            let (c, d) = drained_live_cycle();
            let identity = |roots: &[*mut c_void]| {
                let mut batch = policy::Membership::default();
                for &p in roots {
                    batch.insert(ArenaId::from_token(p));
                }
                policy::analyze_with(policy::Batch::Incremental(batch)).unwrap().identity
            };
            assert_eq!(identity(&[a, c]), identity(&[c, a]));
            assert_eq!(identity(&[a]).is_some(), timing);
            if timing {
                assert_eq!(identity(&[a]), identity(&[b]), "same closed set {{a, b}}");
                assert_ne!(identity(&[a]), identity(&[d]), "another set of the same size");
            }
        });
    }
}

#[test]
fn diagnostics_change_no_collection_result() {
    type Seen = (Vec<Outcome>, collector::CollectorStats, [collector::WorkTotals; 2], u64, u64);
    for mode in [GcMode::Tracing, GcMode::Rc, GcMode::RcHybrid] {
        let runs: std::sync::Arc<std::sync::Mutex<Vec<Seen>>> = Default::default();
        // Plain run, counting only (stats/snapshot), timing.
        for (timing, counting) in [(false, false), (false, true), (true, false)] {
            let runs = runs.clone();
            collector_test(cfg(mode, false, 2, u64::MAX, timing), move || unsafe {
                if counting {
                    count_work();
                }
                let (_a, b) = drained_live_cycle();
                let mut outcomes = Vec::new();
                for i in 0..12 {
                    bork_arena_retain_strong(b);
                    bork_arena_release_strong(b);
                    if i == 9 {
                        bork_arena_release_strong(b);
                    }
                    outcomes.push(collect_once(Entry::Poll));
                    if i == 9 {
                        break;
                    }
                }
                let (spent, budget) = RUNTIME.with(|r| (r.borrow().policy.spent(), r.borrow().policy.budget()));
                runs.lock().unwrap().push((outcomes, collector::stats(), collector::work_totals(), spent, budget));
            });
        }
        let runs = runs.lock().unwrap();
        for other in &runs[1..] {
            assert_eq!((&runs[0].0, runs[0].1, runs[0].3, runs[0].4), (&other.0, other.1, other.3, other.4), "{mode:?}");
        }
        assert_eq!(runs[0].2, [collector::WorkTotals::default(); 2], "{mode:?}: a plain run counts nothing");
        assert_eq!(runs[1].2, runs[2].2, "{mode:?}");
        assert!(runs[1].2.iter().any(|w| w.analyses > 0), "{mode:?}");
    }
}

#[test]
fn pause_histogram_matches_a_sorted_vec_beyond_a_million_samples() {
    let empty = collector::TimingSummary::from_state(&TimingState::default());
    assert_eq!((empty.pause_n, empty.pause_p99_ns), (0, None));
    let shapes: [fn(u64) -> u64; 4] = [|_| 7, |i| i % 13, |i| if i % 100 == 0 { i } else { i % 50 }, |i| i.wrapping_mul(2_654_435_761) % 1_000_003];
    for (shape, f) in shapes.into_iter().enumerate() {
        let mut t = TimingState::default();
        let mut oracle: Vec<u64> = (0..1_200_000).map(f).collect();
        for &v in &oracle {
            t.push_pause(v, collector::MAX_TIMING_SAMPLES * 2);
        }
        oracle.sort_unstable();
        let s = collector::TimingSummary::from_state(&t);
        assert_eq!((s.pause_n, s.samples_dropped, s.samples_overflow), (1_200_000, 0, false), "shape {shape}");
        for (got, p) in [(s.pause_p50_ns, 50), (s.pause_p95_ns, 95), (s.pause_p99_ns, 99)] {
            assert_eq!(got, nearest_rank_percentile(&oracle, p), "shape {shape} p{p}");
        }
        assert_eq!(s.pause_max_ns, oracle.last().copied());
    }
}

#[test]
fn full_pause_histogram_keeps_counting_known_values_and_reports_drops() {
    let mut t = TimingState::default();
    for v in [5, 6, 5, 7, 6] {
        t.push_pause(v, 2);
    }
    let s = collector::TimingSummary::from_state(&t);
    assert_eq!((s.samples_total, s.pause_n, s.samples_dropped, s.distinct_samples), (5, 4, 1, 2));
    assert!(s.samples_overflow);
}

/// The env switches, end to end: a child process per switch, with real collections.
#[test]
fn work_is_counted_only_under_a_diagnostic_env() {
    for (var, counted) in [(None, false), (Some(("BORK_ARENA_STATS", "1")), true), (Some(("BORK_ARENA_SNAPSHOT_ON", "7")), true)] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["arena::trigger_tests::work_env_child_body", "--exact", "--nocapture"])
            .env("BORK_WORK_ENV_CHILD", if counted { "1" } else { "0" })
            .env("BORK_ADAPTIVE_GC", "rc")
            .env_remove("BORK_ADAPTIVE_GC_EAGER")
            .env_remove("BORK_ADAPTIVE_GC_K")
            .env_remove("BORK_ADAPTIVE_GC_WORK")
            .env_remove("BORK_ADAPTIVE_GC_TIMING")
            .env_remove("BORK_ARENA_STATS")
            .env_remove("BORK_ARENA_SNAPSHOT_ON");
        if let Some((key, value)) = var {
            child.env(key, value);
        }
        let out = child.output().unwrap();
        assert!(out.status.success(), "{var:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn work_env_child_body() {
    let Ok(expect) = std::env::var("BORK_WORK_ENV_CHILD") else { return };
    unsafe {
        let a = dynamic();
        let b = dynamic();
        handle(a, b);
        handle(b, a);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        safepoint();
    }
    assert!(collector::stats().collections > 0, "the child must really collect");
    let analyses: u64 = collector::work_totals().iter().map(|w| w.analyses).sum();
    assert_eq!(analyses, if expect == "1" { collector::stats().collections } else { 0 });
}
