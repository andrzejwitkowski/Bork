//! Liveness certificate tests (#500, RFC 0008 §9.6): the sparse baseline on its own, the poll that uses it, and its
//! equivalence with the ordinary poll. Candidate pruning (§9.7, `prune_tests`) is off here unless stated: it would settle
//! most of these generations before an analysis could certify anything. Every R collection here also passes the `Full` oracle in `collector`.

use std::collections::HashMap;
use std::ffi::c_void;

use super::collector::{self, collect_once, Entry, Outcome};
use super::collector_tests::{assert_aborts, collector_test, flag, handle, pending};
use super::epoch::{self, GraphEpochToken};
use super::gc_config::{GcConfig, GcMode, DEFAULT_K, DEFAULT_WORK};
use super::policy::{Memo, Miss, CANDIDATE_CAP, CERT_DELTA_CAP};
use super::policy_tests::{alive, dynamic, object, slot_in, Rng};
use super::*;
use crate::refs::*;

pub(super) const MODES: [GcMode; 2] = [GcMode::Rc, GcMode::RcHybrid];

pub(super) fn cfg(mode: GcMode, k: u64, work_threshold: u64) -> GcConfig {
    GcConfig { mode, eager: false, k, work_threshold, timing: false }
}

/// Runs `f` under both R policies with K=1, WORK=0; no collection may have escaped the oracle.
fn both(f: unsafe fn()) {
    for mode in MODES {
        collector_test(cfg(mode, 1, 0), move || {
            tests_hooks::PRUNE_DISABLED.set(true);
            // SAFETY: each scenario uses the runtime ABI as generated code does.
            unsafe { f() };
            assert_eq!(tests_hooks::ORACLE_SKIPPED.get(), 0);
            assert_relations();
        });
    }
}

pub(super) fn poll() -> Outcome {
    collect_once(Entry::PollTracked)
}

fn memo_state() -> (Result<GraphEpochToken, Miss>, usize, usize) {
    RUNTIME.with(|r| r.borrow_mut().policy.memo().expect("R policy").state())
}

pub(super) fn certified() -> bool {
    memo_state().0.is_ok_and(|t| t.is_current())
}

fn misses() -> [u64; 5] {
    collector::memo_stats().misses
}

/// The misses counted while `f` ran, in the order none, epoch, below, overflow, legacy.
fn missed(f: impl FnOnce()) -> [u64; 5] {
    let before = misses();
    f();
    let after = misses();
    std::array::from_fn(|i| after[i] - before[i])
}

/// R1 and R3-R5 of the telemetry contract.
fn assert_relations() {
    let (s, m) = (collector::stats(), collector::memo_stats());
    assert_eq!(s.collections, s.cause_forced + s.cause_eager + s.cause_active + s.cause_pressure + s.cause_pressure_empty, "{s:?}");
    assert_eq!(s.counted_polls, s.collections - s.cause_forced + m.noops() + collector::prune_stats().noops() + s.deferred, "{s:?} {m:?}");
    assert_eq!(s.collections - s.cause_forced - s.cause_eager, m.misses.iter().sum::<u64>(), "{s:?} {m:?}");
}

/// A net-zero lease change on `x`: publishes a candidate and changes nothing else.
pub(super) unsafe fn churn(x: *mut c_void) {
    bork_arena_retain_strong(x);
    bork_arena_release_strong(x);
    assert!(pending());
}

/// The live cycle `a <-> b`, held only by `b`'s creator count, with a valid certificate and nothing pending.
unsafe fn certified_cycle() -> (*mut c_void, *mut c_void) {
    let (a, b) = (dynamic(), dynamic());
    handle(a, b);
    handle(b, a);
    bork_arena_release_strong(a);
    // A certificate needs an analysis, and `b` would prove `a` without one.
    let was = tests_hooks::PROPAGATION_DISABLED.replace(true);
    assert_eq!(poll(), Outcome::Collected(0));
    tests_hooks::PROPAGATION_DISABLED.set(was);
    assert!(certified() && !pending() && flag() == 0);
    (a, b)
}

// ---- the sparse baseline alone ------------------------------------------------------------------------------------

fn id(n: usize) -> ArenaId {
    ArenaId::from_token(n as *mut c_void)
}

fn at_epoch(value: u64) -> GraphEpochToken {
    epoch::set_value(value);
    GraphEpochToken::from_parts(1, value)
}

fn memo_at(value: u64) -> (Memo, GraphEpochToken) {
    let token = at_epoch(value);
    let mut memo = Memo::default();
    memo.certify(token);
    (memo, token)
}

/// Applies the counts in order to one arena and returns `(entries, below)` after each step.
fn walk(counts: &[usize]) -> Vec<(usize, usize)> {
    let (mut memo, token) = memo_at(7);
    counts
        .windows(2)
        .map(|w| {
            memo.note_rc(id(5), w[0], w[1]);
            let (_, entries, below) = memo.state();
            assert_eq!(memo.check(token), if w[1] < counts[0] { Err(Miss::Below) } else { Ok(()) });
            (entries, below)
        })
        .collect()
}

#[test]
fn the_baseline_is_the_count_at_certification() {
    assert_eq!(walk(&[3, 4, 3]), [(1, 0), (0, 0)]);
    assert_eq!(walk(&[3, 2, 3]), [(1, 1), (0, 0)]);
    assert_eq!(walk(&[3, 2]), [(1, 1)]);
    assert_eq!(walk(&[3, 4]), [(1, 0)]);
    assert_eq!(walk(&[3, 3]), [(0, 0)]);
    assert_eq!(walk(&[3, 4, 2, 5, 3]), [(1, 0), (1, 1), (1, 0), (0, 0)]);
}

#[test]
fn below_counts_exactly_the_arenas_in_deficit() {
    let (mut memo, token) = memo_at(3);
    let mut rng = Rng(0x5eed);
    let base: Vec<usize> = (0..40).map(|i| 5 + i % 7).collect();
    let mut now = base.clone();
    for _ in 0..5000 {
        let i = rng.below(base.len());
        let after = if now[i] > 1 && rng.below(2) == 0 { now[i] - 1 } else { now[i] + 1 };
        memo.note_rc(id(i + 2), now[i], after);
        now[i] = after;
        let deficit = now.iter().zip(&base).filter(|(n, b)| n < b).count();
        let changed = now.iter().zip(&base).filter(|(n, b)| n != b).count();
        assert_eq!(memo.state(), (Ok(token), changed, deficit));
        assert_eq!(memo.check(token).is_ok(), deficit == 0);
    }
}

#[test]
fn the_limit_counts_changed_arenas_and_overflow_lasts_until_the_next_certificate() {
    let (mut memo, token) = memo_at(3);
    for n in 0..CERT_DELTA_CAP {
        memo.note_rc(id(n + 2), 3, 4);
    }
    assert_eq!(memo.check(token), Ok(()), "exactly the limit still holds");
    memo.note_rc(id(2), 4, 5); // an arena that is already tracked needs no new entry
    assert_eq!(memo.check(token), Ok(()));
    memo.note_rc(id(CERT_DELTA_CAP + 2), 3, 4);
    assert_eq!(memo.check(token), Err(Miss::Overflow));
    for n in 0..CERT_DELTA_CAP {
        memo.note_rc(id(n + 2), 4, 3);
    }
    assert_eq!(memo.check(token), Err(Miss::Overflow), "a later decrease does not bring it back");
    memo.certify(token);
    assert_eq!(memo.state(), (Ok(token), 0, 0));
    assert_eq!(memo.check(token), Ok(()));
    println!("memo bytes: struct={} max_entries={CERT_DELTA_CAP} table_slots={}", std::mem::size_of::<Memo>(), memo.baseline_capacity());
}

#[test]
fn a_changed_epoch_drops_the_certificate_whatever_the_baseline_holds() {
    for changes in [&[][..], &[(3, 4)], &[(3, 2)]] {
        for noted in [false, true] {
            let (mut memo, _) = memo_at(3);
            for &(b, a) in changes {
                memo.note_rc(id(9), b, a);
            }
            let now = at_epoch(4);
            if noted {
                memo.note_rc(id(8), 2, 3);
                assert_eq!(memo.state().0, Err(Miss::Epoch));
            }
            assert_eq!(memo.check(now), Err(Miss::Epoch), "check notices without an earlier note");
            memo.certify(now);
            assert_eq!(memo.check(now), Ok(()));
        }
    }
}

#[test]
fn nothing_but_a_current_certificate_hits() {
    let token = at_epoch(3);
    let mut memo = Memo::default();
    assert_eq!(memo.check(token), Err(Miss::None));
    memo.note_rc(id(4), 3, 4);
    assert_eq!(memo.state(), (Err(Miss::None), 0, 0), "nothing is stored without a certificate");
    memo.certify(token);
    memo.invalidate();
    assert_eq!(memo.check(token), Err(Miss::None));
    memo.certify(token);
    assert_eq!(memo.check(GraphEpochToken::from_parts(2, 3)), Err(Miss::Epoch), "another domain");
}

// ---- the tracked poll ---------------------------------------------------------------------------------------------

#[test]
fn net_zero_churn_is_settled_without_an_analysis() {
    both(|| unsafe {
        let (a, b) = certified_cycle();
        let before = collector::stats();
        for i in 0..50 {
            churn(if i % 2 == 0 { a } else { b });
            assert_eq!(poll(), Outcome::CertifiedNoop);
            assert!(!pending() && flag() == 0);
        }
        assert_eq!(collector::stats().collections, before.collections);
        // The proof is not a one-way door: losing the root still collects at the first safepoint.
        bork_arena_release_strong(b);
        assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(2))), [0, 0, 1, 0, 0]);
        assert!(!alive(a) && !alive(b));
    });
}

#[test]
fn a_no_op_never_moves_the_baseline() {
    both(|| unsafe {
        let (a, b) = certified_cycle();
        bork_arena_retain_strong(b);
        churn(a);
        assert_eq!(poll(), Outcome::CertifiedNoop); // at base + 1
        bork_arena_release_strong(b);
        assert_eq!(poll(), Outcome::CertifiedNoop, "back at the baseline, not below a raised one");
        assert_eq!(memo_state().1, 0);
    });
}

#[test]
fn a_deficit_is_analysed_and_gives_a_new_baseline() {
    both(|| unsafe {
        let (a, b) = (dynamic(), dynamic());
        handle(a, b);
        handle(b, a);
        bork_arena_retain_strong(b);
        bork_arena_release_strong(a);
        assert_eq!(poll(), Outcome::Collected(0)); // certified with two external leases on b
        bork_arena_release_strong(b);
        assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(0))), [0, 0, 1, 0, 0], "still live, but not provably");
        churn(b);
        assert_eq!(poll(), Outcome::CertifiedNoop);
        bork_arena_release_strong(b);
        assert_eq!(poll(), Outcome::Collected(2));
    });
}

#[test]
fn a_lease_that_becomes_an_edge_without_a_count_change_is_a_miss() {
    both(|| unsafe {
        let (a, b) = (dynamic(), dynamic());
        handle(b, a);
        bork_arena_release_strong(a);
        assert_eq!(poll(), Outcome::Collected(0));
        bork_arena_register_strong_root(a, b); // E2: the counts stay, the cycle is dead
        assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(2))), [0, 1, 0, 0, 0]);
    });
}

/// Leases of lexical owners change counts but no edge, so the epoch stays: only the notes can see them. The release runs
/// inside `bork_arena_pop`, with a destruction in progress.
#[test]
fn leases_of_a_lexical_owner_are_noted_and_keep_the_certificate() {
    both(|| unsafe {
        let (a, b) = certified_cycle();
        for owner_kind in 0..3 {
            let lexical = bork_arena_push();
            match owner_kind {
                0 => bork_arena_root_strong_if_dynamic(lexical, b),
                1 => {
                    let slot = slot_in(lexical);
                    bork_ref_store_take_adaptive(slot, lexical, bork_ref_create_adaptive(lexical, b, object(b)));
                    bork_arena_register_ref_drop(lexical, slot);
                }
                _ => {
                    let slot = bork_arena_alloc(lexical, std::mem::size_of::<RefObservation>(), 8).cast::<RefObservation>();
                    let r = bork_ref_create_adaptive(lexical, b, object(b));
                    slot.write(bork_ref_observe(r));
                    bork_arena_register_observation_drop(lexical, slot);
                    bork_ref_drop_value(r);
                }
            }
            assert_eq!(memo_state().1, 1, "the lease is noted");
            bork_arena_pop(lexical);
            assert_eq!(memo_state().1, 0, "and so is its release");
            assert!(certified() && pending());
            assert_eq!(poll(), Outcome::CertifiedNoop);
        }
        // The same lease, held at certification: its end is a deficit, and here the end of the cycle.
        let lexical = bork_arena_push();
        bork_arena_root_strong_if_dynamic(lexical, b);
        bork_arena_release_strong(b);
        assert_eq!(poll(), Outcome::CertifiedNoop, "one external lease replaced another");
        bork_arena_pop(lexical);
        assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(2))), [0, 0, 1, 0, 0]);
        assert!(!alive(a));
    });
}

#[test]
fn observations_weak_upgrades_clones_and_rehomes_are_covered() {
    both(|| unsafe {
        let (a, b) = certified_cycle();
        let lexical = bork_arena_push();
        let r = bork_ref_create_adaptive(lexical, b, object(b));
        bork_arena_retain_weak(b);
        let weak = RefHandle { control: b, object: object(b), kind: RefKind::Weak };
        let steps: [&dyn Fn(); 5] = [
            &|| bork_ref_release_observation(bork_ref_observe(r)),
            &|| bork_ref_release_observation(bork_ref_observe(weak)),
            &|| bork_ref_drop_value(bork_ref_clone_same_owner(r)),
            &|| {
                assert!(bork_arena_weak_upgrade(b));
                bork_arena_release_strong(b);
            },
            &|| bork_ref_drop_value(bork_ref_rehome_adaptive(lexical, weak)),
        ];
        for step in steps {
            let entries = memo_state();
            step();
            assert_eq!(memo_state(), entries, "a net-zero step leaves the baseline as it was");
            assert_eq!(poll(), Outcome::CertifiedNoop);
        }
        // Into a dynamic owner the same handle is an edge.
        let into = bork_ref_rehome_adaptive(a, r);
        bork_ref_drop_value(into);
        assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(0))), [0, 1, 0, 0, 0]);
        bork_arena_release_weak(b);
        bork_ref_drop_value(r);
        bork_arena_pop(lexical);
    });
}

#[test]
fn a_retargeted_edge_and_a_replaced_arena_are_misses() {
    both(|| unsafe {
        let (a, b) = certified_cycle();
        let c = dynamic();
        let slot = handle(a, c);
        churn(b);
        assert_eq!(poll(), Outcome::Collected(0));
        bork_ref_store_take_adaptive(slot, a, bork_ref_create_adaptive(a, b, object(b))); // a -> c becomes a -> b
        assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(0))), [0, 1, 0, 0, 0]);
        bork_arena_release_strong(c); // dies by counts
        let d = dynamic();
        assert_ne!(ArenaId::from_token(c), ArenaId::from_token(d), "an ArenaId is never reused");
        churn(b);
        assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(0))), [0, 1, 0, 0, 0]);
        churn(b);
        assert_eq!(poll(), Outcome::CertifiedNoop);
    });
}

#[test]
fn a_dead_cycle_beside_a_large_live_graph_is_collected_alone() {
    both(|| unsafe {
        let ring: Vec<_> = (0..300).map(|_| dynamic()).collect();
        for i in 0..ring.len() {
            handle(ring[i], ring[(i + 1) % ring.len()]);
        }
        let (a, b) = (dynamic(), dynamic());
        handle(a, b);
        handle(b, a);
        bork_arena_release_strong(a);
        assert_eq!(poll(), Outcome::Collected(0));
        churn(ring[7]);
        assert_eq!(poll(), Outcome::CertifiedNoop);
        churn(ring[7]);
        bork_arena_release_strong(b);
        assert_eq!(poll(), Outcome::Collected(2));
        assert!(!alive(a) && !alive(b) && ring.iter().all(|&n| alive(n)));
    });
}

#[test]
fn work_created_by_a_destruction_is_a_generation_of_its_own() {
    both(|| unsafe {
        let (a, b) = certified_cycle();
        let survivor = dynamic();
        handle(b, survivor);
        churn(b);
        assert_eq!(poll(), Outcome::Collected(0));
        bork_arena_release_strong(b);
        assert_eq!(poll(), Outcome::Collected(2));
        assert!(!alive(a) && alive(survivor) && pending(), "G2: the garbage released its lease on the survivor");
        assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(0))), [1, 0, 0, 0, 0], "never settled by the old certificate");
        churn(survivor);
        assert_eq!(poll(), Outcome::CertifiedNoop);
    });
}

#[test]
fn overflow_keeps_the_pending_work_and_the_garbage_is_still_found() {
    both(|| unsafe {
        let many: Vec<_> = (0..CERT_DELTA_CAP + 1).map(|_| dynamic()).collect();
        let (a, b) = certified_cycle();
        many[..CERT_DELTA_CAP].iter().for_each(|&n| bork_arena_retain_strong(n));
        churn(many[0]);
        assert_eq!(poll(), Outcome::CertifiedNoop, "{CERT_DELTA_CAP} changed arenas still fit");
        churn(many[0]);
        let candidates = RUNTIME.with(|r| r.borrow().policy.candidates());
        bork_arena_retain_strong(many[CERT_DELTA_CAP]);
        assert_eq!(memo_state().0, Err(Miss::Overflow));
        assert_eq!(RUNTIME.with(|r| r.borrow().policy.candidates()), candidates);
        bork_arena_release_strong(b);
        assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(2))), [0, 0, 0, 1, 0]);
        assert!(!alive(a));
        churn(many[0]);
        assert_eq!(poll(), Outcome::Collected(0));
        churn(many[0]);
        assert_eq!(poll(), Outcome::CertifiedNoop, "a real analysis certifies again");
    });
}

#[test]
fn an_empty_batch_may_certify_and_be_settled() {
    for mode in MODES {
        collector_test(cfg(mode, u64::MAX, 1), || unsafe {
            let (a, _b) = {
                let (a, b) = (dynamic(), dynamic());
                handle(a, b);
                handle(b, a);
                handle(dynamic(), dynamic()); // the owner hint (#512) names this edge
                bork_arena_retain_strong(b);
                bork_arena_release_strong(b);
                assert_eq!(poll(), Outcome::PrunedNoop); // `b` leaves the buffer, so nothing proves `a` below
                bork_arena_release_strong(a);
                (a, b)
            };
            assert_eq!(poll(), Outcome::Collected(0));
            for _ in 0..3 {
                bork_arena_alloc(a, 5000, 8);
                assert!(!pending() && flag() == 1);
                assert_eq!(poll(), Outcome::CertifiedNoop);
                assert_eq!(flag(), 0, "the pressure is consumed");
            }
            assert_eq!(collector::memo_stats().noop_pressure_empty, 3);
            dynamic();
            bork_arena_alloc(a, 5000, 8);
            assert_eq!(poll(), Outcome::Collected(0)); // an empty Incremental batch: CI alone proves it
            assert_eq!(collector::stats().cause_pressure_empty, 1);
            assert!(certified());
            assert_relations();
        });
    }
}

/// Certificates that every change voids stop being taken; a graph that rests costs one more analysis, and a hit restores
/// the ordinary behaviour.
#[test]
fn certificates_nobody_uses_are_not_taken_until_the_graph_rests() {
    both(|| unsafe {
        let (a, b) = certified_cycle();
        let mutate = || {
            bork_ref_drop(handle(a, b)); // the graph changes, nothing dies
            assert_eq!(poll(), Outcome::Collected(0));
            certified()
        };
        let taken: Vec<bool> = (0..60).map(|_| mutate()).collect();
        assert!(taken[..7].iter().all(|&c| c), "{taken:?}");
        assert_eq!(taken[7..].iter().filter(|&&c| c).count(), 3, "only the probes (analyses 16, 32 and 48): {taken:?}");
        if !certified() {
            churn(b);
            assert_eq!(poll(), Outcome::Collected(0), "the graph is seen unchanged");
        }
        for _ in 0..3 {
            churn(b);
            assert_eq!(poll(), Outcome::CertifiedNoop);
        }
        assert!(mutate(), "back to normal after a hit");
        bork_arena_release_strong(b);
        assert_eq!(poll(), Outcome::Collected(2));
    });
}

// ---- entry points -------------------------------------------------------------------------------------------------

#[test]
fn forced_and_ordinary_collections_analyse_and_drop_the_certificate() {
    both(|| unsafe {
        let (a, b) = certified_cycle();
        for _ in 0..3 {
            assert_eq!(missed(|| assert_eq!(collector::force_collect(), 0)), [0; 5], "a forced collection is not a miss");
            assert!(!certified());
            churn(b);
            assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(0))), [1, 0, 0, 0, 0]);
            churn(b);
            assert_eq!(missed(|| assert_eq!(collect_once(Entry::Poll), Outcome::Collected(0))), [0, 0, 0, 0, 1]);
            assert!(!certified(), "an ordinary poll neither keeps nor takes one");
            churn(b);
            assert_eq!(missed(|| assert_eq!(poll(), Outcome::Collected(0))), [1, 0, 0, 0, 0]);
        }
        bork_arena_release_strong(b);
        assert_eq!(missed(|| assert_eq!(collect_once(Entry::Poll), Outcome::Collected(2))), [0, 0, 0, 0, 1]);
        assert!(!alive(a));
    });
}

#[test]
fn eager_always_analyses_and_never_certifies() {
    for mode in MODES {
        collector_test(GcConfig { eager: true, ..cfg(mode, 1, 0) }, || unsafe {
            let (a, b) = (dynamic(), dynamic());
            handle(a, b);
            handle(b, a);
            for _ in 0..3 {
                assert_eq!(poll(), Outcome::Collected(0));
                assert!(!certified());
            }
            assert_eq!(misses(), [0; 5]);
            bork_arena_release_strong(a);
            bork_arena_release_strong(b);
            assert_eq!(poll(), Outcome::Collected(2));
            assert_relations();
        });
    }
}

#[test]
fn tracing_has_no_certificate() {
    collector_test(cfg(GcMode::Tracing, 1, 0), || unsafe {
        let (a, b) = (dynamic(), dynamic());
        handle(a, b);
        handle(b, a);
        for _ in 0..3 {
            churn(a);
            assert_eq!(poll(), Outcome::Collected(0));
        }
        assert!(RUNTIME.with(|r| r.borrow_mut().policy.memo().is_none()));
        assert_eq!(collector::memo_stats(), collector::MemoStats::default());
    });
}

#[test]
fn a_blocked_poll_consumes_nothing_and_keeps_the_certificate() {
    both(|| unsafe {
        let (_a, b) = certified_cycle();
        churn(b);
        RUNTIME.with(|r| {
            let _held = r.borrow();
            assert_eq!(poll(), Outcome::Blocked);
        });
        IN_DESTRUCTION.set(true);
        assert_eq!(poll(), Outcome::Blocked);
        IN_DESTRUCTION.set(false);
        assert!(pending() && flag() == 1 && certified());
        assert_eq!(poll(), Outcome::CertifiedNoop);
    });
}

// ---- R-hybrid and the soft cap ------------------------------------------------------------------------------------

#[test]
fn a_no_op_leaves_the_hybrid_budget_and_the_next_analysis_is_full() {
    collector_test(cfg(GcMode::RcHybrid, 1, 0), || unsafe {
        let (_a, b) = certified_cycle();
        let account = || RUNTIME.with(|r| (r.borrow().policy.spent(), r.borrow().policy.budget()));
        let before = account();
        assert!(before.0 > before.1, "the first analysis is Incremental against a zero budget");
        for _ in 0..5 {
            churn(b);
            assert_eq!(poll(), Outcome::CertifiedNoop);
            assert_eq!(account(), before);
        }
        dynamic(); // the graph changes
        churn(b);
        assert_eq!(poll(), Outcome::Collected(0));
        let after = account();
        assert!(after.0 == 0 && after.1 > 0, "a Full ran: {after:?}");
    });
}

#[test]
fn a_no_op_consumes_the_soft_cap_request_with_its_generation() {
    both(|| unsafe {
        let many: Vec<_> = (0..CANDIDATE_CAP + 1).map(|_| dynamic()).collect();
        certified_cycle();
        many.iter().for_each(|&n| churn(n));
        assert!(RUNTIME.with(|r| r.borrow().policy.full_requested()));
        assert_eq!(poll(), Outcome::CertifiedNoop);
        assert!(!pending() && !RUNTIME.with(|r| r.borrow().policy.full_requested()));
    });
}

// ---- the same schedule and the same garbage as without the certificate -----------------------------------------------

/// What one poll did, with a certified no-op counted as the empty collection it stands for.
type Step = (i64, Vec<bool>, bool, u8, (u64, bool, Option<u64>, u64));

/// How much of pruning a random program runs with.
#[derive(Clone, Copy, PartialEq)]
enum Prune {
    Off,
    DirectRoots,
    Propagation,
}

/// One random program with the given poll entry and pruning: the observable state after every poll, the no-ops, the arenas destroyed
/// and what pruning did.
unsafe fn trace_of(seed: u64, entry: Entry, prune: Prune) -> (Vec<Step>, u64, collector::PruneStats, u64) {
    tests_hooks::PRUNE_DISABLED.set(prune == Prune::Off);
    tests_hooks::PROPAGATION_DISABLED.set(prune != Prune::Propagation);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut nodes: Vec<(*mut c_void, usize)> = Vec::new(); // token, external leases we hold
    let mut slots: HashMap<usize, Vec<*mut RefHandle>> = HashMap::new();
    let mut steps = Vec::new();
    for _ in 0..160 {
        let live: Vec<usize> = (0..nodes.len()).filter(|&i| nodes[i].1 > 0 && alive(nodes[i].0)).collect();
        match rng.below(20) {
            0..=2 if nodes.len() < 24 => nodes.push((dynamic(), 1)),
            3..=5 if live.len() >= 2 => {
                let (f, t) = (live[rng.below(live.len())], live[rng.below(live.len())]);
                if f != t {
                    slots.entry(f).or_default().push(handle(nodes[f].0, nodes[t].0));
                }
            }
            6 if !live.is_empty() => {
                let f = live[rng.below(live.len())];
                if let Some(slot) = slots.get_mut(&f).and_then(Vec::pop) {
                    bork_ref_drop(slot);
                }
            }
            7 if !live.is_empty() => {
                let i = live[rng.below(live.len())];
                bork_arena_retain_strong(nodes[i].0);
                nodes[i].1 += 1;
            }
            8..=9 if !live.is_empty() => {
                let i = live[rng.below(live.len())];
                nodes[i].1 -= 1;
                bork_arena_release_strong(nodes[i].0);
            }
            10..=12 if !live.is_empty() => {
                let i = live[rng.below(live.len())];
                bork_arena_retain_strong(nodes[i].0);
                bork_arena_release_strong(nodes[i].0);
            }
            13 if !live.is_empty() => {
                bork_arena_alloc(nodes[live[rng.below(live.len())]].0, 3000, 8);
            }
            _ => {
                let done = match collect_once(entry) {
                    Outcome::Collected(n) => n as i64,
                    Outcome::CertifiedNoop | Outcome::PrunedNoop => 0,
                    Outcome::Deferred => -1,
                    Outcome::Skipped => -2,
                    Outcome::PreGate => -3,
                    Outcome::NotOwner => -4, // no arena yet, so no runtime
                    other => panic!("{other:?}"),
                };
                let trigger = RUNTIME.with(|r| {
                    let t = &r.borrow().trigger;
                    (t.safepoints, t.active, t.pending_since, t.work())
                });
                steps.push((done, nodes.iter().map(|n| alive(n.0)).collect(), pending(), flag(), trigger));
            }
        }
    }
    assert_eq!(tests_hooks::ORACLE_SKIPPED.get(), 0);
    assert_relations();
    (steps, collector::memo_stats().noops(), collector::prune_stats(), collector::stats().arenas_destroyed)
}

/// P1-P5: under every trigger configuration the ordinary poll, the certificate, pruning by direct roots and pruning with propagation reclaim the
/// same arenas at the same safepoint and leave the same generation behind.
#[test]
fn the_certificate_and_pruning_change_neither_what_is_reclaimed_nor_when() {
    for mode in MODES {
        let mut propagated = 0;
        for (k, work) in [(1, 0), (256, 64), (3, 2), (5, 0), (DEFAULT_K, DEFAULT_WORK)] {
            let (mut noops, mut destroyed, mut pruned) = (0, 0, 0);
            for seed in 1..=60u64 {
                let run = |entry: Entry, prune: Prune| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    // SAFETY: the script uses the runtime ABI as generated code does.
                    collector_test(cfg(mode, k, work), move || tx.send(unsafe { trace_of(seed, entry, prune) }).unwrap());
                    rx.recv().unwrap()
                };
                let (ordinary, none, _, _) = run(Entry::Poll, Prune::Propagation);
                let (tracked, hits, off, freed) = run(Entry::PollTracked, Prune::Off);
                assert_eq!((none, off), (0, Default::default()));
                let (direct, _, d, _) = run(Entry::PollTracked, Prune::DirectRoots);
                assert_eq!((d.seeds.propagated, d.seeds.units), (0, 0));
                let (full, _, p, _) = run(Entry::PollTracked, Prune::Propagation);
                for (what, steps) in [("certificate", tracked), ("direct roots", direct), ("propagation", full)] {
                    assert_eq!(ordinary, steps, "{what}: {mode:?} K={k} WORK={work} seed {seed}");
                }
                pruned += d.noops();
                propagated += p.seeds.propagated;
                noops += hits;
                destroyed += freed;
            }
            // K=256 with few polls reaches a collection through pressure only, and rarely.
            assert!((noops > 0 && pruned > 0 && destroyed > 0) || k == 256, "{mode:?} K={k} WORK={work}: noops={noops} pruned={pruned} destroyed={destroyed}");
        }
        assert!(propagated > 0, "{mode:?}: the programs never use the propagation");
    }
}

/// The K-th counted safepoint, with and without a certificate in between.
#[test]
fn a_dead_cycle_waits_exactly_k_safepoints() {
    for mode in MODES {
        for (k, work) in [(1, 0), (3, u64::MAX), (256, 64)] {
            for entry in [Entry::Poll, Entry::PollTracked] {
                collector_test(cfg(mode, k, work), move || unsafe {
                    tests_hooks::PRUNE_DISABLED.set(true);
                    let (a, b) = (dynamic(), dynamic());
                    handle(a, b);
                    handle(b, a);
                    bork_arena_release_strong(a);
                    // (safepoints, arenas destroyed, settled by the certificate)
                    let settle = |what: &str| {
                        for n in 1..=k {
                            match collect_once(entry) {
                                Outcome::Deferred => {}
                                Outcome::Collected(d) => return (n, d, false),
                                Outcome::CertifiedNoop => return (n, 0, true),
                                other => panic!("{what}: {other:?}"),
                            }
                        }
                        panic!("{what}: not settled within K={k}");
                    };
                    let expected = if work == 0 { 1 } else { k };
                    assert_eq!(settle("build"), (expected, 0, false));
                    churn(b);
                    assert_eq!(settle("churn"), (expected, 0, entry == Entry::PollTracked));
                    bork_arena_release_strong(b);
                    assert_eq!(settle("root loss"), (expected, 2, false), "{mode:?} K={k} {entry:?}");
                    assert!(!alive(a));
                });
            }
        }
    }
}

// ---- telemetry ----------------------------------------------------------------------------------------------------

fn record(line: &str) -> HashMap<String, String> {
    let body = line.strip_prefix("bork gc memo: ").expect("prefix");
    body.split(' ').map(|kv| kv.split_once('=').expect("key=value")).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn a_no_op_has_its_own_clock_and_is_no_pause() {
    for timing in [false, true] {
        for mode in MODES {
            collector_test(GcConfig { timing, ..cfg(mode, 1, 0) }, move || unsafe {
                tests_hooks::PRUNE_DISABLED.set(true);
                let (_a, b) = certified_cycle();
                let (t0, c0) = (collector::timing_summary(), collector::stats().collections);
                collector::TIMING_PROBE.set(Some(collector::TimingProbe::new(|_| 0)));
                for _ in 0..4 {
                    churn(b);
                    assert_eq!(poll(), Outcome::CertifiedNoop);
                }
                let calls = collector::TIMING_PROBE.take().unwrap().calls;
                // Per no-op: the generation stamp, the start and the end.
                assert_eq!(calls, if timing { 12 } else { 0 });
                let t1 = collector::timing_summary();
                assert_eq!(collector::stats().collections, c0);
                assert_eq!((t1.pause_n, t1.analysis_ns, t1.coll_before_first_destroy), (t0.pause_n, t0.analysis_ns, t0.coll_before_first_destroy));
                assert_eq!(t1.gen_n, t0.gen_n + if timing { 4 } else { 0 });
                let r = record(&collector::memo_line("exit", timing));
                assert_eq!(r["certified_noop"], "4");
                assert_eq!(r["noop_active"], "4");
                assert_eq!(r["miss_none"], "1");
                assert_eq!(r["certified_ns"] == "none", !timing);
                assert_eq!(r["certified_max_ns"] == "none", !timing);
            });
        }
    }
}

// ---- the oracle notices ---------------------------------------------------------------------------------------------

#[test]
fn the_oracle_aborts_on_a_false_hit_and_on_a_lost_arena() {
    for policy in ["rc", "rc-hybrid"] {
        let hit = assert_aborts(&format!("memo_missed_release:{policy}"), &[], false, &[collector::COLLECTOR_MARKER, "garbage oracle: certified no-op"]);
        assert!(!hit.contains("SURVIVED"), "{hit}");
        for entry in ["poll", "tracked"] {
            let lost = assert_aborts(&format!("memo_lost_arena:{policy}:{entry}"), &[], false, &[collector::COLLECTOR_MARKER, "garbage oracle: analysis"]);
            assert!(!lost.contains("SURVIVED") && !lost.contains("DROP-RAN"), "{lost}");
        }
    }
}

/// Body of the child process of the test above.
pub(super) fn child_case(case: &str, announce: DropFn) {
    let mode = if case.contains("rc-hybrid") { GcMode::RcHybrid } else { GcMode::Rc };
    super::gc_config::with_config(cfg(mode, 1, 0), || unsafe {
        let (a, b) = certified_cycle();
        bork_arena_register_drop(a, object(a), Some(announce));
        if case.starts_with("memo_missed_release") {
            tests_hooks::RELEASE_NOTE_DISABLED.set(true);
        } else {
            tests_hooks::LOSE_ONE_GARBAGE.set(true);
        }
        bork_arena_release_strong(b); // the last root
        collect_once(if case.ends_with(":poll") { Entry::Poll } else { Entry::PollTracked });
        eprintln!("SURVIVED");
    });
}

// ---- cost (run with --release --ignored --nocapture) -------------------------------------------------------------------

/// ns per operation of the paths the certificate adds. The oracle is excluded: only `Memo` and the retain/release pair run.
#[test]
#[ignore = "measurement, not a check"]
fn memo_costs() {
    const N: u32 = 200_000;
    let per_op = |mut f: Box<dyn FnMut()>| {
        let mut runs: Vec<f64> = (0..11)
            .map(|_| {
                let t = std::time::Instant::now();
                (0..N).for_each(|_| f());
                t.elapsed().as_nanos() as f64 / f64::from(N)
            })
            .collect();
        runs.sort_by(f64::total_cmp);
        runs[5]
    };
    // A whole no-op by batch size, without the oracle that `collect_once` adds in a test build.
    for batch in [1usize, 32, 256, CANDIDATE_CAP + 1] {
        collector_test(cfg(GcMode::Rc, 1, 0), move || unsafe {
            let many: Vec<_> = (0..batch).map(|_| dynamic()).collect();
            certified_cycle();
            let mut runs: Vec<f64> = (0..201)
                .map(|_| {
                    many.iter().for_each(|&n| churn(n));
                    let token = epoch::stable_token().unwrap();
                    let t = std::time::Instant::now();
                    RUNTIME.with(|r| collector::settle_certified(&mut r.borrow_mut(), token)).expect("a hit");
                    t.elapsed().as_nanos() as f64
                })
                .collect();
            runs.sort_by(f64::total_cmp);
            println!("batch={batch}: settle {:.0} ns", runs[100]);
        });
    }
    for filled in [0usize, 32, CERT_DELTA_CAP - 1] {
        let (mut memo, token) = memo_at(3);
        (0..filled).for_each(|n| memo.note_rc(id(n + 10), 3, 4));
        println!("map={filled}: check {:.1} ns", per_op(Box::new(move || assert!(std::hint::black_box(&mut memo).check(token).is_ok()))));
        let (mut memo, _) = memo_at(3);
        (0..filled).for_each(|n| memo.note_rc(id(n + 10), 3, 4));
        println!(
            "map={filled}: net-zero note pair {:.1} ns",
            per_op(Box::new(move || {
                std::hint::black_box(&mut memo).note_rc(id(5), 3, 4);
                std::hint::black_box(&mut memo).note_rc(id(5), 4, 3);
            }))
        );
        let (mut memo, token) = memo_at(3);
        println!(
            "map={filled}: fill and rebaseline {:.1} ns",
            {
                let mut runs: Vec<f64> = (0..101)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        (0..filled).for_each(|n| memo.note_rc(id(n + 10), 3, 4));
                        memo.certify(token);
                        t.elapsed().as_nanos() as f64
                    })
                    .collect();
                runs.sort_by(f64::total_cmp);
                runs[50]
            }
        );
    }
}
