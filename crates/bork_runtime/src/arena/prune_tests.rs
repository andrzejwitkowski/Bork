//! Candidate pruning by a direct external root (#501, RFC 0008 §9.7): the bound `internal_max` on its own, and the poll that
//! uses it. Every collection here also passes the `Full` oracle and `check_internal_max` in `collector`.

use std::ffi::c_void;

use super::collector::{self, collect_once, Entry, Outcome};
use super::collector_tests::{collector_test, gated_pair, handle, pending};
use super::epoch_tests::register_enum;
use super::gc_config::{GcConfig, GcMode};
use super::memo_tests::{certified, cfg, churn, poll, MODES};
use super::policy::{Pruned, CANDIDATE_CAP};
use super::policy_tests::{alive, dynamic, object, slot_in};
use super::*;
use crate::refs::*;

fn both(f: unsafe fn()) {
    for mode in MODES {
        collector_test(cfg(mode, 1, 0), move || {
            // SAFETY: each scenario uses the runtime ABI as generated code does.
            unsafe { f() };
            assert_eq!(check_internal_max(), Ok(()));
            assert_eq!(tests_hooks::ORACLE_SKIPPED.get(), 0);
        });
    }
}

/// R-pure only: in R-hybrid a `Full` that the budget makes due comes before any pruning.
fn pure(f: unsafe fn()) {
    collector_test(cfg(GcMode::Rc, 1, 0), move || {
        // SAFETY: as in `both`.
        unsafe { f() };
        assert_eq!(check_internal_max(), Ok(()));
    });
}

/// `(strong_count, internal_max)`.
fn counts(a: *mut c_void) -> (usize, Option<usize>) {
    with_control(a, |c| (c.strong_count, c.internal_max.get()))
}

fn seeds() -> Pruned {
    collector::prune_stats().seeds
}

// ---- the bound ----------------------------------------------------------------------------------------------------

#[test]
fn unknown_is_sticky_and_an_underflow_becomes_unknown() {
    let mut m = InternalMax::ZERO;
    m.add();
    m.sub();
    assert_eq!(m.get(), Some(0));
    m.sub();
    assert_eq!(m, InternalMax::UNKNOWN);
    m.add();
    m.sub();
    assert_eq!(m, InternalMax::UNKNOWN);
    let mut m = InternalMax(u32::MAX - 1);
    m.add();
    m.sub();
    assert_eq!(m, InternalMax::UNKNOWN, "saturation is not left again");
}

/// A stored and then registered slot is one lease; overwriting, clearing and the owner's death take exactly it away.
#[test]
fn stores_and_registrations_are_counted_once() {
    both(|| unsafe {
        let (a, t, u) = (dynamic(), dynamic(), dynamic());
        assert_eq!(counts(t), (1, Some(0)));
        let slot = handle(a, t);
        assert_eq!(counts(t), (2, Some(1)));
        handle(a, t);
        assert_eq!(counts(t), (3, Some(2)), "parallel edges count apart");
        bork_ref_store_take_adaptive(slot, a, bork_ref_create_adaptive(a, u, object(u)));
        assert_eq!((counts(t), counts(u)), ((2, Some(1)), (2, Some(1))), "retargeted");
        bork_ref_store_take_adaptive(slot, a, bork_ref_create_adaptive(a, u, object(u)));
        assert_eq!(counts(u), (2, Some(1)), "overwritten with the same target");
        handle(u, t); // newer to older: opens the gate
        assert_eq!(counts(t), (3, Some(2)));
        bork_ref_store_take_adaptive(slot, a, RefHandle::none());
        assert_eq!(counts(u), (1, Some(0)));
        bork_arena_release_strong(a);
        assert!(!alive(a));
        assert_eq!(counts(t), (2, Some(1)), "a's own edge went with it, u's stays");
    });
}

/// E2: a registration alone turns a handle in flight into an edge, without a count change.
#[test]
fn a_registration_without_a_store_is_counted() {
    both(|| unsafe {
        let (a, b) = gated_pair();
        let t = dynamic();
        let slot = slot_in(b);
        *slot = bork_ref_clone_same_owner(bork_ref_create_adaptive(b, t, object(t)));
        assert_eq!(counts(t), (3, Some(0)), "two handles in flight");
        bork_arena_register_ref_drop(b, slot);
        assert_eq!(counts(t), (3, Some(1)));
        // The key of the last store names another target, so it does not hide this one.
        let other = slot_in(b);
        bork_ref_store_take_adaptive(other, b, bork_ref_create_adaptive(b, a, object(a)));
        bork_ref_store_take_adaptive(other, b, RefHandle::none());
        *other = bork_ref_create_adaptive(b, a, object(a));
        let before = counts(a).1.unwrap();
        bork_arena_register_ref_drop(b, other);
        assert_eq!(counts(a).1, Some(before + 1), "the counted store was undone before the registration");
    });
}

#[test]
fn roots_count_only_with_an_owner_in_d() {
    both(|| unsafe {
        let (_a, b) = gated_pair();
        let lexical = bork_arena_push();
        let t = dynamic();
        bork_arena_register_strong_root(lexical, t);
        assert_eq!(counts(t), (1, Some(0)));
        bork_arena_root_strong_if_dynamic(lexical, t);
        assert_eq!(counts(t), (2, Some(0)));
        bork_arena_root_strong_if_dynamic(b, t);
        assert_eq!(counts(t), (3, Some(1)));
        let s = dynamic();
        bork_arena_register_strong_root(b, s);
        assert_eq!(counts(s), (1, Some(1)));
        bork_arena_pop(lexical);
        assert_eq!(counts(t), (1, Some(1)));
        bork_arena_release_strong(b);
        assert!(!alive(b) && !alive(s) && !alive(t));
    });
}

/// The owner of a slot is unknown when a handle is moved or dropped by address: the bound may only stay too high.
#[test]
fn moves_and_drops_by_address_leave_the_bound() {
    both(|| unsafe {
        let (_a, b) = gated_pair();
        let t = dynamic();
        let (x, y) = (handle(b, t), handle(b, t));
        assert_eq!(counts(t), (3, Some(2)));
        let mut moved = bork_ref_move(x);
        assert_eq!(counts(t), (3, Some(2)));
        bork_ref_drop(&mut moved);
        bork_ref_drop(y);
        assert_eq!(counts(t), (1, Some(2)));
        poll();
        assert!(alive(t), "too high a bound proves nothing");
    });
}

/// The life of the key `last_edge` (§9.7): a registration may skip its count only for a lease that is still in the bound.
#[test]
fn a_registration_is_skipped_only_for_a_lease_still_in_the_bound() {
    both(|| unsafe {
        let (_a, b) = gated_pair();
        let store = |slot, t: *mut c_void| bork_ref_store_take_adaptive(slot, b, bork_ref_create_adaptive(b, t, object(t)));
        let register = |slot| bork_arena_register_ref_drop(b, slot);
        let bound = |t| counts(t).1.unwrap();

        // Stored, moved out, and the same handle adopted by another slot: the key names the first slot.
        let (t, s1, s2) = (dynamic(), slot_in(b), slot_in(b));
        store(s1, t);
        *s2 = bork_ref_move(s1);
        register(s2);
        assert_eq!(bound(t), 2, "one edge, one left over from the move");
        // Moved back and registered there: the left-over count is the one the key would have stood for.
        *s1 = bork_ref_move(s2);
        register(s1);
        assert_eq!(bound(t), 3);
        assert_eq!(check_internal_max(), Ok(()));

        // Stored, moved out, another handle of the same target moved in: the key stands, and so does its count.
        let (t, s) = (dynamic(), slot_in(b));
        store(s, t);
        let mut out = bork_ref_move(s);
        *s = bork_ref_create_adaptive(b, t, object(t));
        register(s);
        assert_eq!(bound(t), 1);
        assert_eq!(check_internal_max(), Ok(()));
        bork_ref_drop(&mut out);

        // A handle on its way (rehome, create) sets no key, whoever owns it.
        let (t, s) = (dynamic(), slot_in(b));
        let first = bork_ref_create_adaptive(b, t, object(t));
        *s = bork_ref_rehome_adaptive(b, first);
        bork_ref_drop_value(first);
        register(s);
        assert_eq!((counts(t).0, bound(t)), (2, 1));

        // A later store replaces the key.
        let (t, u, s1, s2) = (dynamic(), dynamic(), slot_in(b), slot_in(b));
        store(s1, t);
        store(s2, u);
        register(s2);
        register(s1);
        assert_eq!((bound(t), bound(u)), (2, 1), "t's key was replaced: counted again, never too few");
    });
}

/// A decrement of the target ends the key, also when it comes from another slot or from a dying owner.
#[test]
fn any_decrement_of_the_target_ends_the_key() {
    both(|| unsafe {
        let (_a, b) = gated_pair();
        for dying_owner in [false, true] {
            let (t, short, s) = (dynamic(), dynamic(), slot_in(b));
            let other = handle(if dying_owner { short } else { b }, t);
            bork_ref_store_take_adaptive(s, b, bork_ref_create_adaptive(b, t, object(t)));
            if dying_owner {
                bork_arena_release_strong(short);
            } else {
                bork_ref_store_take_adaptive(other, b, RefHandle::none());
            }
            bork_arena_register_ref_drop(b, s);
            assert_eq!(counts(t), (2, Some(2)), "dying_owner={dying_owner}");
            assert_eq!(check_internal_max(), Ok(()));
        }
    });
}

/// Enum glue: a payload is stored, then the enum is registered. Only the last stored payload matches the key; the generated
/// drop does not know its owner, so what it releases stays in the bound.
#[test]
fn enum_payloads_are_never_counted_too_low() {
    both(|| unsafe {
        let (_a, b) = gated_pair();
        let (owner, t) = (dynamic(), dynamic());
        let (s1, s2) = (slot_in(owner), slot_in(owner));
        handle(owner, b); // the gate is open and `owner` is in D
        for s in [s1, s2] {
            bork_ref_store_take_adaptive(s, owner, bork_ref_create_adaptive(owner, t, object(t)));
        }
        register_enum(owner, s2);
        assert_eq!(counts(t), (3, Some(2)));
        register_enum(owner, s1);
        assert_eq!(counts(t), (3, Some(3)), "not the last stored payload: counted again");
        assert_eq!(check_internal_max(), Ok(()));
        bork_arena_release_strong(owner);
        assert!(!alive(owner));
        assert_eq!(counts(t), (1, Some(3)));
    });
}

/// `BufGrow`: the new buffer is registered empty, then the handles move within one owner. The stored slot is counted once
/// and the registration ends its key.
#[test]
fn a_growing_buffer_keeps_its_counts() {
    pure(|| unsafe {
        let (_a, b) = gated_pair();
        let t = dynamic();
        let buffer = |cap: usize| {
            let slots = bork_arena_alloc(b, cap * std::mem::size_of::<RefHandle>(), 8).cast::<RefHandle>();
            std::ptr::write_bytes(slots.cast::<u8>(), 0, cap * std::mem::size_of::<RefHandle>());
            let header = bork_arena_alloc(b, 16, 8).cast::<BufHeader>();
            header.write(BufHeader { ptr: slots, cap });
            bork_arena_register_glue(b, header.cast(), GlueKind::BufRefs as u32, Some(bork_buf_drop_refs), None);
            slots
        };
        let old = buffer(2);
        for i in 0..2 {
            bork_ref_store_take_adaptive(old.add(i), b, bork_ref_create_adaptive(b, t, object(t)));
        }
        let new = buffer(4);
        let bytes = 2 * std::mem::size_of::<RefHandle>();
        std::ptr::copy_nonoverlapping(old, new, 2);
        std::ptr::write_bytes(old.cast::<u8>(), 0, bytes);
        #[cfg(feature = "debug-runtime")]
        debug::ledger::relocate(new.addr(), old.addr(), bytes);
        assert_eq!(counts(t), (3, Some(2)));
        assert_eq!(check_internal_max(), Ok(()));
        bork_ref_store_take_adaptive(new.add(1), b, RefHandle::none());
        assert_eq!(counts(t), (2, Some(1)));
        poll();
    });
}

// ---- the poll -----------------------------------------------------------------------------------------------------

#[test]
fn a_rooted_cycle_is_settled_without_an_analysis_until_its_last_root_goes() {
    both(|| unsafe {
        let (a, b) = (dynamic(), dynamic());
        handle(a, b);
        handle(b, a);
        // Both still have their creator count.
        assert_eq!(poll(), Outcome::PrunedNoop);
        let analyses = collector::stats().collections;
        for _ in 0..5 {
            churn(a);
            churn(b);
            assert_eq!(poll(), Outcome::PrunedNoop);
            assert!(!pending());
        }
        assert_eq!(collector::stats().collections, analyses);
        // The root moves: a new one first, then the old one goes.
        bork_arena_retain_strong(b);
        bork_arena_release_strong(b);
        bork_arena_release_strong(b);
        assert_eq!(poll(), Outcome::Collected(0), "b is held by a alone");
        bork_arena_release_strong(a);
        assert_eq!(counts(a), (1, Some(1)), "a dead cycle with a positive count");
        assert_eq!(poll(), Outcome::Collected(2));
        assert!(!alive(a) && !alive(b));
    });
}

/// The last root turns into an edge of the cycle itself: no count changes, E2 publishes the owner.
#[test]
fn an_internalized_last_root_is_not_a_witness() {
    both(|| unsafe {
        let (a, b) = (dynamic(), dynamic());
        handle(b, a);
        bork_arena_release_strong(a);
        poll();
        assert!(!pending());
        bork_arena_register_strong_root(a, b);
        assert_eq!(counts(b), (1, Some(1)));
        assert_eq!(poll(), Outcome::Collected(2));
    });
}

/// Rooted and dead candidates in one batch, sharing nothing or pointing at the live graph: only the dead are destroyed.
#[test]
fn a_dead_cycle_in_a_batch_with_a_large_live_graph() {
    for points_at_live in [false, true] {
        for mode in MODES {
            collector_test(cfg(mode, 1, 0), move || unsafe {
                let live: Vec<_> = (0..200).map(|_| dynamic()).collect();
                for i in 0..200 {
                    handle(live[i], live[(i + 1) % 200]);
                }
                poll();
                let (a, b) = (dynamic(), dynamic());
                handle(a, b);
                handle(b, a);
                if points_at_live {
                    handle(a, live[7]);
                }
                poll();
                let before = seeds();
                live.iter().for_each(|&x| churn(x));
                bork_arena_release_strong(a);
                bork_arena_release_strong(b);
                assert_eq!(poll(), Outcome::Collected(2));
                let now = seeds();
                assert_eq!((now.checked - before.checked, now.hits - before.hits), (202, 200));
                assert!(live.iter().all(|&x| alive(x)));
                // The dead owner's edge left the bound.
                assert_eq!(counts(live[7]), (2, Some(1)));
            });
        }
    }
}

/// A holder in D is no root: what it holds is analysed, live or dead. The holder is no candidate here; one that is, and has a root,
/// proves what it holds (`propagate_tests`).
#[test]
fn a_dynamic_holder_proves_nothing() {
    both(|| unsafe {
        let (holder, a, b) = (dynamic(), dynamic(), dynamic());
        handle(a, b);
        handle(b, a);
        handle(holder, a);
        handle(b, holder);
        assert_eq!(poll(), Outcome::PrunedNoop); // the holder leaves the buffer
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        assert_eq!(poll(), Outcome::Collected(0));
        churn(a);
        let hits = seeds().hits;
        poll();
        assert_eq!(seeds().hits, hits);
        bork_arena_release_strong(holder);
        assert_eq!(poll(), Outcome::Collected(3));
    });
}

#[test]
fn an_unknown_bound_falls_back_to_the_analysis() {
    pure(|| unsafe {
        let (a, b) = gated_pair();
        poll();
        with_control_mut(b, |c| c.internal_max = InternalMax::UNKNOWN);
        // The certificate would settle it first.
        RUNTIME.with(|r| r.borrow_mut().policy.memo().unwrap().invalidate());
        churn(b);
        assert_eq!(poll(), Outcome::Collected(0));
        assert_eq!(seeds().unknown, 1);
        assert!(alive(a) && alive(b));
    });
}

/// A `Full` that is due runs, whatever the candidates: 1024 are pruned, 1025 are not looked at.
#[test]
fn the_soft_cap_still_runs_full() {
    pure(|| unsafe {
        gated_pair();
        let xs: Vec<_> = (0..CANDIDATE_CAP + 1).map(|_| dynamic()).collect();
        for n in [CANDIDATE_CAP - 1, CANDIDATE_CAP, CANDIDATE_CAP + 1] {
            // A new arena changes the graph, so no certificate can settle it.
            dynamic();
            poll();
            xs[..n].iter().for_each(|&x| churn(x));
            let before = seeds().hits;
            let expected = if n > CANDIDATE_CAP { Outcome::Collected(0) } else { Outcome::PrunedNoop };
            dynamic();
            assert_eq!(poll(), expected, "{n}");
            assert_eq!(seeds().hits - before, if n > CANDIDATE_CAP { 0 } else { n as u64 });
        }
    });
}

/// A dead cycle nobody reported (E2 withheld) is found by `Full` only. A batch of rooted candidates must not cancel that `Full`.
#[test]
fn a_full_that_is_due_finds_garbage_outside_the_batch() {
    collector_test(cfg(GcMode::Rc, 1, 0), || unsafe {
        let live = dynamic();
        let (a, b) = (dynamic(), dynamic());
        handle(b, a);
        bork_arena_release_strong(a);
        poll();
        tests_hooks::E2_DISABLED.set(true);
        bork_arena_register_strong_root(a, b);
        tests_hooks::E2_DISABLED.set(false);
        churn(live);
        assert_eq!(poll(), Outcome::PrunedNoop);
        assert!(alive(a));
        let xs: Vec<_> = (0..CANDIDATE_CAP + 1).map(|_| dynamic()).collect();
        xs.iter().for_each(|&x| churn(x));
        assert_eq!(poll(), Outcome::Collected(2));
        assert!(!alive(a) && xs.iter().all(|&x| alive(x)));
    });
}

/// Pruned generations cost nothing, so they do not bring the next `Full` nearer; one that is due is not cancelled either.
#[test]
fn hybrid_accounts_only_for_analyses_that_ran() {
    collector_test(cfg(GcMode::RcHybrid, 1, 0), || unsafe {
        let (a, b) = gated_pair();
        let budget = || RUNTIME.with(|r| (r.borrow().policy.spent(), r.borrow().policy.budget()));
        churn(b);
        dynamic();
        assert_eq!(poll(), Outcome::Collected(0), "a Full was due since the pair was settled");
        let start = budget();
        assert_eq!(start.0, 0);
        churn(b);
        dynamic();
        assert_eq!(poll(), Outcome::PrunedNoop);
        assert_eq!(budget(), start);
        // `a` is held by `b` alone: real Incrementals until `spent > budget`.
        while budget().0 <= budget().1 {
            churn(a);
            dynamic();
            assert_eq!(poll(), Outcome::Collected(0));
        }
        churn(b);
        dynamic();
        assert_eq!(poll(), Outcome::Collected(0), "the due Full ran");
        assert_eq!(budget().0, 0);
        churn(b);
        dynamic();
        assert_eq!(poll(), Outcome::PrunedNoop);
    });
}

#[test]
fn only_tracked_polls_of_r_prune() {
    for (mode, eager, entry) in [
        (GcMode::Rc, false, Entry::Poll),
        (GcMode::Rc, false, Entry::Force),
        (GcMode::RcHybrid, true, Entry::PollTracked),
        (GcMode::Tracing, false, Entry::PollTracked),
    ] {
        collector_test(GcConfig { eager, ..cfg(mode, 1, 0) }, move || unsafe {
            let (a, b) = (dynamic(), dynamic());
            handle(b, a);
            churn(b);
            assert_eq!(collect_once(entry), Outcome::Collected(0), "{mode:?} {entry:?}");
            assert_eq!(collector::prune_stats(), Default::default());
        });
    }
}

/// A partly pruned batch covers every dead arena, so its analysis may certify; a fully pruned one certifies nothing.
#[test]
fn certificates_come_only_from_an_analysis() {
    pure(|| unsafe {
        let (a, b) = gated_pair();
        let rooted = dynamic();
        churn(rooted); // pruned, and it holds nothing
        churn(a); // held by `b` alone, which is no candidate
        let before = seeds();
        assert_eq!(poll(), Outcome::Collected(0));
        let now = seeds();
        assert_eq!((now.checked - before.checked, now.hits - before.hits, now.propagated), (2, 1, 0));
        assert!(certified());
        churn(a);
        assert_eq!(poll(), Outcome::CertifiedNoop);
        dynamic();
        churn(b);
        assert_eq!(poll(), Outcome::PrunedNoop);
        assert!(!certified());
        // The loss of the last root after both kinds of no-op.
        bork_arena_release_strong(b);
        assert!(!alive(b) && !alive(a));
    });
}

/// §17.6: a long-lived pair of arenas whose edges are rewritten for ever keeps an exact bound.
#[test]
fn the_bound_does_not_drift_under_churn() {
    pure(|| unsafe {
        let (hub, owner) = gated_pair();
        bork_arena_retain_strong(hub);
        let slot = handle(owner, hub);
        // The debug ledger makes the last step take minutes.
        for n in [1_000, 10_000, 100_000].into_iter().take(if cfg!(feature = "debug-runtime") { 2 } else { 3 }) {
            for i in 0..n {
                let short = dynamic();
                handle(short, hub);
                let target = if i % 2 == 0 { short } else { hub };
                bork_ref_store_take_adaptive(slot, owner, bork_ref_create_adaptive(owner, target, object(target)));
                bork_ref_store_take_adaptive(slot, owner, bork_ref_create_adaptive(owner, hub, object(hub)));
                bork_arena_release_strong(short);
                assert!(!alive(short));
                if i % 1000 == 0 {
                    assert_eq!(poll(), Outcome::PrunedNoop, "{i}");
                }
            }
            assert_eq!(counts(hub), (3, Some(2)));
        }
    });
}

/// The clock of pruning: two readings around it, for a settled and for an analysed batch, and none with timing off.
#[test]
fn pruning_has_its_own_clock() {
    for timing in [false, true] {
        collector_test(GcConfig { timing, ..cfg(GcMode::Rc, 1, 0) }, move || unsafe {
            let (a, b) = gated_pair();
            let before = collector::prune_stats();
            collector::reset_timing();
            collector::TIMING_PROBE.set(Some(collector::TimingProbe::new(|e| u64::from(e == "prune") * 7)));
            dynamic();
            churn(b);
            assert_eq!(poll(), Outcome::PrunedNoop);
            let calls = || collector::TIMING_PROBE.with_borrow_mut(|p| std::mem::take(&mut p.as_mut().unwrap().calls));
            // The generation stamp, the start of the pause, and pruning.
            assert_eq!(calls(), if timing { 4 } else { 0 });
            assert_eq!(collector::timing_summary().pause_n, 0, "a settled batch is no pause");
            dynamic();
            churn(a);
            assert_eq!(poll(), Outcome::Collected(0));
            collector::TIMING_PROBE.take();
            let p = collector::prune_stats();
            let line = collector::prune_line("exit", timing);
            if timing {
                assert_eq!((p.ns - before.ns, p.max_ns >= 7), (14, true));
                assert_eq!(collector::timing_summary().analysis_ns, 7, "counted once more only inside the pause it belongs to");
            } else {
                assert_eq!((p.ns, p.max_ns), (0, 0));
                assert!(line.ends_with(" prune_ns=none prune_max_ns=none"), "{line}");
            }
        });
    }
}
