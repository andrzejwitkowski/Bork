//! Propagation of liveness inside a batch (#511, RFC 0008 §9.7): what it proves, what it must not, and its budget. Every
//! collection here also passes the `Full` oracle, which checks each pruned candidate.

use std::ffi::c_void;

use super::collector::{self, Outcome};
use super::collector_tests::{assert_aborts, collector_test, handle, pending};
use super::epoch_tests::register_enum;
use super::gc_config::GcMode;
use super::memo_tests::{certified, cfg, churn, poll, MODES};
use super::policy::{Membership, Pruned, CANDIDATE_CAP, HINT_MAX_UNITS, PROPAGATION_BASE_BUDGET, PROPAGATION_BUDGET_PER_MISS};
use super::policy_tests::{alive, dynamic, object, slot_in, Rng};
use super::*;
use crate::refs::*;

type Arena = *mut c_void;

pub(super) fn run(mode: GcMode, f: impl FnOnce() + Send + 'static) {
    collector_test(cfg(mode, 1, 0), move || {
        f();
        assert_eq!(check_internal_max(), Ok(()));
        assert_eq!(tests_hooks::ORACLE_SKIPPED.get(), 0);
    });
}

pub(super) fn both(f: fn()) {
    MODES.into_iter().for_each(|mode| run(mode, f));
}

/// What one poll did and what its pruning added. Checks the bound of this generation, against the slots really visited too.
pub(super) fn step() -> (Outcome, Pruned) {
    let a = collector::prune_stats().seeds;
    let mut outcome = Outcome::Skipped;
    let (entries, slots) = traced(|| outcome = poll());
    let b = collector::prune_stats().seeds;
    let d = Pruned {
        original: b.original - a.original,
        checked: b.checked - a.checked,
        hits: b.hits - a.hits,
        unknown: b.unknown - a.unknown,
        propagated: b.propagated - a.propagated,
        units: b.units - a.units,
        propagations: b.propagations - a.propagations,
        propagation_misses: b.propagation_misses - a.propagation_misses,
        hint_attempts: b.hint_attempts - a.hint_attempts,
        hint_hits: b.hint_hits - a.hint_hits,
        hint_units: b.hint_units - a.hint_units,
        hint_misses: std::array::from_fn(|i| b.hint_misses[i] - a.hint_misses[i]),
    };
    // The hint and the scan share one budget (#512).
    let unproven = d.checked - d.hits;
    assert!(d.hint_units + d.units <= if unproven == 0 { 0 } else { PROPAGATION_BASE_BUDGET as u64 + PROPAGATION_BUDGET_PER_MISS as u64 * unproven }, "{d:?}");
    assert!(d.hint_attempts == d.hint_hits + d.hint_misses.iter().sum::<u64>() && d.hint_units <= HINT_MAX_UNITS as u64 * d.hint_attempts, "{d:?}");
    let limit = if d.propagations == 0 { 0 } else { PROPAGATION_BASE_BUDGET as u64 + PROPAGATION_BUDGET_PER_MISS as u64 * d.propagation_misses };
    assert!(d.propagations <= 1 && d.units <= limit, "{d:?}");
    assert!(entries.max(slots) as u64 <= d.units, "traced more than was paid: {d:?}");
    (outcome, d)
}

/// The entries the propagation traced during `f`, and the slots it visited in them.
pub(super) fn traced(f: impl FnOnce()) -> (usize, usize) {
    let a = tests_hooks::PROPAGATION_TRACED.get();
    f();
    let b = tests_hooks::PROPAGATION_TRACED.get();
    (b.0 - a.0, b.1 - a.1)
}

pub(super) unsafe fn release(x: Arena) {
    bork_arena_release_strong(x);
}

/// `n` empty registered slots.
pub(super) unsafe fn pad(x: Arena, n: usize) {
    (0..n).for_each(|_| bork_arena_register_ref_drop(x, slot_in(x)));
}

/// A registered buffer of `cap` slots; the last one holds `target`.
pub(super) unsafe fn buffer(owner: Arena, cap: usize, target: Option<Arena>) -> *mut RefHandle {
    let slots = bork_arena_alloc(owner, cap * std::mem::size_of::<RefHandle>(), 8).cast::<RefHandle>();
    std::ptr::write_bytes(slots.cast::<u8>(), 0, cap * std::mem::size_of::<RefHandle>());
    let header = bork_arena_alloc(owner, 16, 8).cast::<BufHeader>();
    header.write(BufHeader { ptr: slots, cap });
    bork_arena_register_glue(owner, header.cast(), GlueKind::BufRefs as u32, Some(bork_buf_drop_refs), None);
    if let Some(t) = target {
        bork_ref_store_take_adaptive(slots.add(cap - 1), owner, bork_ref_create_adaptive(owner, t, object(t)));
    }
    slots
}

/// Opens the gate with a rooted pair that is no candidate afterwards.
pub(super) unsafe fn open() {
    let (a, b) = (dynamic(), dynamic());
    handle(b, a);
    assert_eq!(poll(), Outcome::PrunedNoop);
}

/// Settles what building left behind while everything still has its creator count, so the next batch is what the test makes it.
pub(super) unsafe fn settle() {
    if pending() {
        assert_eq!(poll(), Outcome::PrunedNoop);
    }
}

/// Points the owner hint (#512) at an edge between two rooted arenas, by a real store, so that what follows is about the scan alone.
pub(super) unsafe fn decoy() {
    handle(dynamic(), dynamic());
    settle();
}

/// Buffers exactly `xs`, in this order.
pub(super) unsafe fn batch(xs: &[Arena]) {
    assert!(!pending());
    xs.iter().for_each(|&x| churn(x));
}

/// `n` arenas, each held by the one before; all still have their creator count, and nothing is buffered.
pub(super) unsafe fn chain(n: usize) -> Vec<Arena> {
    let xs: Vec<Arena> = (0..n).map(|_| dynamic()).collect();
    xs.windows(2).for_each(|w| {
        handle(w[0], w[1]);
    });
    settle();
    xs
}

// ---- Membership ---------------------------------------------------------------------------------------------------

#[test]
fn membership_stays_exact_under_any_sequence() {
    let id = |n: usize| ArenaId::from_token(n as *mut c_void);
    let mut rng = Rng(0x511);
    for _ in 0..50 {
        let (mut m, mut model): (Membership, Vec<ArenaId>) = Default::default();
        for _ in 0..200 {
            match rng.below(4) {
                0 | 1 => {
                    let x = id(rng.below(64) + 1);
                    if !model.contains(&x) {
                        m.insert(x);
                        model.push(x);
                    }
                }
                2 if !model.is_empty() => {
                    let (i, j) = (rng.below(model.len()), rng.below(model.len()));
                    m.swap(i, j);
                    model.swap(i, j);
                }
                _ => {
                    let x = id(rng.below(64) + 1);
                    m.remove(x);
                    if let Some(i) = model.iter().position(|&y| y == x) {
                        model.swap_remove(i);
                    }
                }
            }
            assert!(m.is_exact());
            assert_eq!(m.ids(), &model[..]);
        }
    }
}

// ---- what is proven -------------------------------------------------------------------------------------------------

#[test]
fn one_root_proves_a_chain_of_candidates_in_any_order() {
    both(|| unsafe {
        open();
        let xs = chain(9);
        xs[1..].iter().for_each(|&x| release(x));
        let (outcome, d) = step();
        assert_eq!((outcome, d.hits, d.propagated), (Outcome::Collected(0), 0, 0), "the root is no candidate");
        let mut rng = Rng(9);
        for round in 0..12 {
            let mut order = xs.clone();
            match round {
                0 => {}
                1 => order.reverse(),
                _ => (1..order.len()).rev().for_each(|i| order.swap(i, rng.below(i + 1))),
            }
            dynamic(); // no certificate settles it
            batch(&order);
            let (outcome, d) = step();
            if outcome == Outcome::Collected(0) && d == Pruned::default() {
                continue; // R-hybrid: a Full was due
            }
            assert_eq!((outcome, d.hits, d.propagated, d.propagations), (Outcome::PrunedNoop, 1, 8, 1), "{round}");
        }
        assert!(xs.iter().all(|&x| alive(x)));
    });
}

#[test]
fn a_mixed_batch_keeps_only_what_is_dead() {
    both(|| unsafe {
        open();
        let v: Vec<Arena> = (0..9).map(|_| dynamic()).collect();
        let [r1, r2, a, b, c, d, dead1, dead2, dead3] = v[..] else { unreachable!() };
        // Two roots, a diamond into a live cycle, and a dead cycle with a tail that points at the live graph.
        for (f, t) in [(r1, a), (r1, b), (a, c), (b, c), (c, a), (r2, d), (r2, c), (dead1, dead2), (dead2, dead1), (dead2, dead3), (dead3, c)] {
            handle(f, t);
        }
        settle();
        [a, b, c, d, dead1, dead2, dead3].iter().for_each(|&x| release(x));
        churn(r1);
        churn(r2);
        let (outcome, p) = step();
        assert_eq!(outcome, Outcome::Collected(3));
        assert_eq!((p.checked, p.hits, p.propagated), (9, 2, 4));
        assert!([r1, r2, a, b, c, d].iter().all(|&x| alive(x)));
    });
}

// ---- what is not ----------------------------------------------------------------------------------------------------

#[test]
fn without_a_root_in_the_batch_nothing_is_scanned() {
    both(|| unsafe {
        open();
        let xs = chain(3);
        handle(xs[2], xs[1]);
        settle();
        release(xs[1]);
        release(xs[2]);
        let (outcome, d) = step();
        assert_eq!((outcome, d.checked, d.propagations, d.units), (Outcome::Collected(0), 2, 0, 0), "a cycle held from outside the batch");
        release(xs[0]);
        assert_eq!(step().0, Outcome::Collected(2), "a dead cycle with positive counts");
    });
}

#[test]
fn a_path_through_an_arena_outside_the_batch_proves_nothing() {
    both(|| unsafe {
        open();
        let xs = chain(3);
        decoy();
        release(xs[2]);
        churn(xs[0]);
        // `xs[1]` keeps its own root, but it is no candidate.
        let (outcome, d) = step();
        assert_eq!((outcome, d.hits, d.propagated, d.propagations), (Outcome::Collected(0), 1, 0, 1));
    });
}

#[test]
fn a_candidate_that_died_is_neither_proven_nor_in_the_way() {
    for first in [true, false] {
        for mode in MODES {
            run(mode, move || unsafe {
                open();
                let xs = chain(2);
                decoy();
                let gone = dynamic();
                if first {
                    churn(gone);
                }
                release(xs[1]);
                churn(xs[0]);
                if !first {
                    churn(gone);
                }
                release(gone);
                assert!(!alive(gone));
                let (outcome, d) = step();
                assert_eq!((outcome, d.original, d.checked, d.propagated), (Outcome::PrunedNoop, 3, 2, 1));
            });
        }
    }
}

// ---- the budget -----------------------------------------------------------------------------------------------------

/// The budget for one candidate without a root.
const ONE: usize = PROPAGATION_BASE_BUDGET + PROPAGATION_BUDGET_PER_MISS;

#[test]
fn a_buffer_is_read_only_if_the_budget_covers_all_of_it() {
    for (cap, units) in [(ONE, ONE), (ONE + 1, 1)] {
        for mode in MODES {
            run(mode, move || unsafe {
                open();
                let (r, v) = (dynamic(), dynamic());
                buffer(r, cap, Some(v));
                settle();
                decoy();
                release(v);
                churn(r);
                let seen = traced(|| {
                    let (outcome, d) = step();
                    let expected = if cap == ONE { Outcome::PrunedNoop } else { Outcome::Collected(0) };
                    assert_eq!((outcome, d.units), (expected, units as u64), "cap={cap}");
                });
                assert_eq!(seen, if cap == ONE { (1, ONE) } else { (0, 0) }, "cap={cap}");
            });
        }
    }
}

/// Entries cost, whatever is in them: empty slots, edges out of the batch, edges to what is proven already.
#[test]
fn every_entry_looked_at_is_paid() {
    for kind in 0..3 {
        for before in [ONE - 1, ONE] {
            for mode in MODES {
                run(mode, move || unsafe {
                    open();
                    let (r, q, outside, v) = (dynamic(), dynamic(), dynamic(), dynamic());
                    match kind {
                        0 => pad(r, before),
                        1 => (0..before).for_each(|_| {
                            handle(r, outside);
                        }),
                        _ => (0..before).for_each(|_| {
                            handle(r, q);
                        }),
                    }
                    handle(r, v);
                    settle();
                    decoy();
                    release(v);
                    churn(r);
                    churn(q);
                    let (outcome, d) = step();
                    let expected = if before < ONE { Outcome::PrunedNoop } else { Outcome::Collected(0) };
                    assert_eq!((outcome, d.units), (expected, ONE as u64), "kind={kind} before={before}");
                });
            }
        }
    }
}

#[test]
fn many_wide_candidates_share_one_budget() {
    both(|| unsafe {
        open();
        let v = dynamic();
        let wide: Vec<Arena> = (0..100).map(|_| dynamic()).collect();
        for &w in &wide {
            buffer(w, 200, None);
            pad(w, 3);
        }
        let outside = dynamic();
        handle(outside, v);
        settle();
        decoy();
        release(v);
        wide.iter().for_each(|&w| churn(w));
        let seen = traced(|| {
            let (outcome, d) = step();
            assert_eq!((outcome, d.hits, d.units), (Outcome::Collected(0), 100, ONE as u64));
        });
        assert!(seen.1 <= ONE, "no buffer was opened: {seen:?}");
    });
}

#[test]
fn an_enum_is_never_traced() {
    both(|| unsafe {
        open();
        let (r, v) = (dynamic(), dynamic());
        let field = slot_in(r);
        bork_ref_store_take_adaptive(field, r, bork_ref_create_adaptive(r, v, object(v)));
        register_enum(r, field);
        settle();
        release(v);
        churn(r);
        let seen = traced(|| {
            let (outcome, d) = step();
            assert_eq!((outcome, d.propagated, d.units), (Outcome::Collected(0), 0, 1));
        });
        assert_eq!(seen, (0, 0));
    });
}

#[test]
fn a_scan_cut_short_keeps_what_it_proved() {
    both(|| unsafe {
        open();
        let xs: Vec<Arena> = (0..4).map(|_| dynamic()).collect();
        for w in xs.windows(2) {
            pad(w[0], 60);
            handle(w[0], w[1]);
        }
        settle();
        decoy();
        xs[1..].iter().for_each(|&x| release(x));
        churn(xs[0]);
        // 64 + 3 * 32 = 160 units: two arenas of 61 entries, then the third runs out.
        let (outcome, d) = step();
        assert_eq!((outcome, d.propagated, d.units), (Outcome::Collected(0), 2, 160));
        assert!(xs.iter().all(|&x| alive(x)));
        assert!(certified(), "what is left was analysed, so it certifies");
    });
}

#[test]
fn the_largest_batch_below_the_soft_cap() {
    both(|| unsafe {
        open();
        let live: Vec<Arena> = (0..CANDIDATE_CAP - 2).map(|_| dynamic()).collect();
        live.iter().for_each(|&x| pad(x, 3));
        settle();
        let (a, b) = (dynamic(), dynamic());
        handle(a, b);
        handle(b, a);
        settle();
        decoy();
        release(a);
        release(b);
        live.iter().for_each(|&x| churn(x));
        let (outcome, d) = step();
        assert_eq!((outcome, d.original, d.units), (Outcome::Collected(2), CANDIDATE_CAP as u64, 128));
    });
}

// ---- later generations ------------------------------------------------------------------------------------------------

#[test]
fn a_root_lost_after_a_proof_is_found_at_the_next_safepoint() {
    both(|| unsafe {
        open();
        let xs = chain(4);
        handle(xs[3], xs[0]);
        settle();
        xs[1..].iter().for_each(|&x| release(x));
        churn(xs[0]);
        let (outcome, d) = step();
        assert_eq!((outcome, d.propagated), (Outcome::PrunedNoop, 3));
        assert!(!pending() && !certified());
        // An arena proven before is judged anew, without its root in the batch.
        churn(xs[2]);
        assert_eq!(step().0, Outcome::Collected(0));
        release(xs[0]);
        assert_eq!(step().0, Outcome::Collected(4), "E1");
        assert!(xs.iter().all(|&x| !alive(x)));
    });
}

#[test]
fn a_root_internalized_after_a_proof_is_found_at_the_next_safepoint() {
    both(|| unsafe {
        open();
        let (a, b) = (dynamic(), dynamic());
        handle(b, a);
        settle();
        release(a);
        churn(b);
        assert_eq!(step().0, Outcome::PrunedNoop);
        bork_arena_register_strong_root(a, b); // the last root becomes an edge of the cycle, no count changes
        assert_eq!(step().0, Outcome::Collected(2), "E2");
    });
}

#[test]
fn garbage_next_to_a_proven_chain_does_not_wait() {
    both(|| unsafe {
        open();
        let xs = chain(3);
        let (a, b) = (dynamic(), dynamic());
        handle(a, b);
        handle(b, a);
        settle();
        decoy();
        xs[1..].iter().for_each(|&x| release(x));
        churn(xs[0]);
        release(a);
        churn(b);
        let (outcome, d) = step();
        assert_eq!((outcome, d.propagated), (Outcome::PrunedNoop, 3), "b still holds a");
        churn(xs[1]);
        churn(xs[0]);
        release(b);
        let (outcome, d) = step();
        assert_eq!((outcome, d.propagated), (Outcome::Collected(2), 1));
    });
}

// ---- policies, Full and certificates --------------------------------------------------------------------------------------

#[test]
fn a_full_that_is_due_is_not_replaced() {
    run(GcMode::Rc, || unsafe {
        open();
        let xs = chain(2);
        let many: Vec<Arena> = (0..CANDIDATE_CAP - 1).map(|_| dynamic()).collect();
        release(xs[1]);
        churn(xs[0]);
        many.iter().for_each(|&x| churn(x));
        assert_eq!(step(), (Outcome::Collected(0), Pruned::default()), "soft cap");
    });
    run(GcMode::RcHybrid, || unsafe {
        open();
        let xs = chain(2);
        decoy();
        release(xs[1]);
        assert_eq!(step().0, Outcome::Collected(0));
        dynamic();
        batch(&xs);
        assert_eq!(step(), (Outcome::Collected(0), Pruned::default()), "spent > budget");
        dynamic();
        batch(&xs);
        assert_eq!(step().0, Outcome::PrunedNoop);
    });
}

#[test]
fn certificates_go_first_and_come_only_from_an_analysis() {
    run(GcMode::Rc, || unsafe {
        open();
        let (r, outside, u) = (dynamic(), dynamic(), dynamic());
        let v = dynamic();
        handle(r, v);
        handle(outside, u);
        settle();
        decoy();
        release(v);
        release(u);
        churn(r);
        let (outcome, d) = step();
        assert_eq!((outcome, d.propagated), (Outcome::Collected(0), 1));
        assert!(certified(), "partly pruned: the analysis of the rest certifies");
        batch(&[r, v, u]);
        assert_eq!(step(), (Outcome::CertifiedNoop, Pruned::default()));
        dynamic();
        batch(&[v, r]);
        assert_eq!(step().0, Outcome::PrunedNoop);
        assert!(!certified(), "no analysis, no certificate");
    });
}

// ---- the oracle notices -----------------------------------------------------------------------------------------------

/// The wrongly pruned arena is still reached from the other candidate, so the set destroyed would be right.
#[test]
fn the_oracle_aborts_on_a_wrong_proof_that_another_candidate_hides() {
    for policy in ["rc", "rc-hybrid"] {
        let err = assert_aborts(&format!("propagate_false_proof:{policy}"), &[], false, &[collector::COLLECTOR_MARKER, "garbage oracle: pruned as live but garbage"]);
        assert!(!err.contains("SURVIVED"), "{err}");
    }
}

pub(super) fn child_case(case: &str) {
    let mode = if case.contains("rc-hybrid") { GcMode::RcHybrid } else { GcMode::Rc };
    super::gc_config::with_config(cfg(mode, 1, 0), || unsafe {
        open();
        // All of a, b and c are dead. `a` is the one counted as proven, and `b` reaches it.
        let (r, a, b, c) = (dynamic(), dynamic(), dynamic(), dynamic());
        for (f, t) in [(b, a), (b, c), (c, b)] {
            handle(f, t);
        }
        settle();
        [b, a, c].iter().for_each(|&x| release(x));
        churn(r);
        tests_hooks::FALSE_PROOF.set(true);
        poll();
        eprintln!("SURVIVED");
    });
}

// ---- cost (run with --release --ignored --nocapture) -------------------------------------------------------------------

/// `prune` alone, without the oracle that `collect_once` adds in a test build, on the largest batches that no `Full` takes over.
#[test]
#[ignore = "measurement, not a check"]
fn propagation_costs() {
    type Build = unsafe fn() -> Vec<Arena>;
    unsafe fn rooted(n: usize, width: usize) -> Vec<Arena> {
        let xs: Vec<Arena> = (0..n).map(|_| dynamic()).collect();
        xs.iter().for_each(|&x| pad(x, width));
        xs
    }
    /// `n` arenas that only an arena outside the batch holds.
    unsafe fn held(n: usize) -> Vec<Arena> {
        let (holder, xs) = (dynamic(), (0..n).map(|_| dynamic()).collect::<Vec<_>>());
        for &x in &xs {
            handle(holder, x);
            release(x);
        }
        xs
    }
    let cases: [(&str, Build); 5] = [
        ("all proven: a chain of 1024", || unsafe {
            let xs = rooted(CANDIDATE_CAP, 1);
            for w in xs.windows(2) {
                handle(w[0], w[1]);
                release(w[1]);
            }
            xs
        }),
        ("nothing proven, smallest budget: 1022 wide roots, 2 held outside", || unsafe { [rooted(CANDIDATE_CAP - 2, 40), held(2)].concat() }),
        ("nothing proven, half and half: 512 wide roots, 512 held outside", || unsafe { [rooted(CANDIDATE_CAP / 2, 40), held(CANDIDATE_CAP / 2)].concat() }),
        ("nothing proven, largest budget: 1 root with 33000 slots, 1023 held outside", || unsafe { [rooted(1, 33_000), held(CANDIDATE_CAP - 1)].concat() }),
        ("nothing proven, small batch: 1 wide root, 1 held outside", || unsafe { [rooted(1, 100), held(1)].concat() }),
    ];
    for (what, build) in cases {
        collector_test(cfg(GcMode::Rc, u64::MAX, u64::MAX), move || unsafe {
            let (a, b) = (dynamic(), dynamic());
            handle(b, a);
            let xs = build();
            let prune = |propagate: bool| {
                RUNTIME.with(|r| r.borrow_mut().policy.consume_settled());
                xs.iter().for_each(|&x| churn(x));
                tests_hooks::PROPAGATION_DISABLED.set(!propagate);
                RUNTIME.with(|r| {
                    let RuntimeState { policy, controls, owner_hint, .. } = &mut *r.borrow_mut();
                    let t = std::time::Instant::now();
                    let p = policy.prune(controls, owner_hint);
                    (t.elapsed().as_nanos() as u64, p)
                })
            };
            for propagate in [false, true] {
                let (mut ns, mut last): (Vec<u64>, Pruned) = Default::default();
                for _ in 0..1000 {
                    let (t, p) = prune(propagate);
                    ns.push(t);
                    last = p;
                }
                ns.sort_unstable();
                println!("{what} | propagation={propagate} | p50={} p95={} p99={} max={} ns | hits={} propagated={} units={}", ns[500], ns[950], ns[990], ns[999], last.hits, last.propagated, last.units);
            }
        });
    }
}
