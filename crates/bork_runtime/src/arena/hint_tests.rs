//! The owner hint (#512, RFC 0008 §9.7): what it proves, what it must not, and its cost. Every collection here also passes the `Full`
//! oracle, which checks each pruned candidate. The hint has no invariant, so the tests also plant ones no `store` would leave.

use super::collector::{self, Outcome};
use super::collector_tests::{assert_aborts, collector_test, handle, pending};
use super::epoch_tests::register_enum;
use super::gc_config::{GcConfig, GcMode};
use super::memo_tests::{certified, churn, poll, MODES};
use super::policy::{HintMiss, OwnerHint, Pruned, CANDIDATE_CAP, HINT_ENTRY_CAP, HINT_MAX_UNITS};
use super::policy_tests::{alive, dynamic, object, slot_in};
use super::propagate_tests::{batch, both, buffer, chain, open, pad, release, run, settle, step, traced};
use super::*;
use crate::refs::*;

type Arena = *mut c_void;
const SLOT: usize = std::mem::size_of::<RefHandle>();

fn hint() -> OwnerHint {
    RUNTIME.with(|r| r.borrow().owner_hint)
}

fn plant(owner: Arena, slot: *const RefHandle, target: Arena) {
    let h = OwnerHint { owner: owner.addr(), slot: slot.addr(), target: target.addr() };
    RUNTIME.with(|r| r.borrow_mut().owner_hint = h);
}

/// Stores a counted handle on `t` into `slot` of `owner`, as `slotStore` does.
pub(super) unsafe fn put(slot: *mut RefHandle, owner: Arena, t: Arena) {
    bork_ref_store_take_adaptive(slot, owner, bork_ref_create_adaptive(owner, t, object(t)));
}

/// `BufGrow`: registers the new buffer, moves the handles bitwise and zeroes the old slots.
pub(super) unsafe fn grow(owner: Arena, old: *mut RefHandle, cap: usize, new_cap: usize) -> *mut RefHandle {
    let new = buffer(owner, new_cap, None);
    std::ptr::copy_nonoverlapping(old, new, cap);
    std::ptr::write_bytes(old.cast::<u8>(), 0, cap * SLOT);
    #[cfg(feature = "debug-runtime")]
    debug::ledger::relocate(new.addr(), old.addr(), cap * SLOT);
    new
}

/// A rooted holder with `x` in slot 0 of a buffer of 4. `x` is also in a cycle with a partner, so once the holder lets go it is garbage only R
/// finds. `x` is the one candidate.
unsafe fn held() -> (Arena, *mut RefHandle, Arena) {
    open();
    let h = dynamic();
    let slots = buffer(h, 4, None);
    let (x, y) = (dynamic(), dynamic());
    handle(x, y);
    handle(y, x);
    settle();
    release(y);
    churn(x);
    settle(); // x proves y; no analysis, so no R-hybrid budget is spent
    put(slots, h, x);
    release(x);
    (h, slots, x)
}

fn missed(d: Pruned, why: HintMiss) -> bool {
    d.hint_attempts == 1 && d.hint_hits == 0 && d.hint_misses[why as usize] == 1
}

/// The next generation is settled by the hint alone.
fn hit() -> Pruned {
    let (outcome, d) = step();
    assert_eq!((outcome, d.hint_hits), (Outcome::PrunedNoop, 1), "{d:?}");
    d
}

// ---- recording ------------------------------------------------------------------------------------------------------

#[test]
fn a_store_replaces_the_hint_unless_it_names_an_older_owner_of_the_same_target() {
    let mut h = OwnerHint::default();
    let mut record = |o, s, t| {
        h.record(o, s, t);
        (h.owner, h.slot, h.target)
    };
    assert_eq!(record(5, 1, 9), (5, 1, 9));
    assert_eq!(record(7, 2, 9), (5, 1, 9), "a newer owner of the same target");
    assert_eq!(record(5, 3, 9), (5, 3, 9), "the same owner, another slot");
    assert_eq!(record(4, 4, 9), (4, 4, 9), "an older owner");
    assert_eq!(record(8, 5, 6), (8, 5, 6), "another target");
    assert_eq!(std::mem::size_of::<OwnerHint>(), 24);
}

#[test]
fn only_a_store_of_an_owner_in_d_under_an_r_policy_records() {
    both(|| unsafe {
        let (a, b) = (dynamic(), dynamic());
        let slot = handle(a, b);
        assert_eq!(hint(), OwnerHint { owner: a.addr(), slot: slot.addr(), target: b.addr() });
        let before = hint();
        let lexical = bork_arena_push();
        handle(lexical, b);
        let mut clone = bork_ref_clone_same_owner(*slot);
        bork_ref_drop(&mut clone);
        bork_arena_retain_strong(b);
        release(b);
        assert_eq!(hint(), before, "a lexical owner, a clone, a drop and a raw retain leave it alone");
    });
    for config in [GcConfig::OFF, GcConfig::with_mode(GcMode::Tracing, false)] {
        collector_test(config, || unsafe {
            handle(dynamic(), dynamic());
            assert_eq!(hint(), OwnerHint::default());
        });
    }
}

// ---- what is proven -------------------------------------------------------------------------------------------------

#[test]
fn a_rooted_holder_outside_the_batch_proves_its_element() {
    both(|| unsafe {
        let (h, _, x) = held();
        let d = hit();
        assert_eq!((d.checked, d.hits, d.propagated, d.propagations, d.units), (1, 0, 0, 0, 0));
        assert_eq!(d.hint_units, 3, "the owner, one entry, the slot");
        assert!(!certified(), "no analysis, no certificate");
        assert!(alive(h) && alive(x));
        churn(x);
        hit(); // a hit keeps the hint
    });
}

#[test]
fn the_proven_element_starts_the_scan_of_the_batch() {
    both(|| unsafe {
        open();
        let h = dynamic();
        let slots = buffer(h, 200, None); // too wide to scan
        let xs = chain(5);
        put(slots.add(199), h, xs[0]);
        settle();
        xs.iter().for_each(|&x| release(x));
        let d = hit();
        assert_eq!((d.hits, d.propagated, d.propagations), (0, 4, 1));
    });
}

#[test]
fn the_order_of_the_back_link_and_the_push_does_not_matter() {
    for push_first in [false, true] {
        for mode in MODES {
            run(mode, move || unsafe {
                open();
                let h = dynamic();
                let slots = buffer(h, 40, None);
                let mut prev = dynamic();
                put(slots, h, prev);
                settle();
                for i in 1..40 {
                    let cur = dynamic();
                    handle(cur, prev); // cur.next
                    if push_first {
                        put(slots.add(i), h, cur);
                        handle(prev, cur);
                    } else {
                        handle(prev, cur); // p.back
                        put(slots.add(i), h, cur);
                    }
                    release(prev);
                    prev = cur;
                    release(cur);
                    bork_arena_retain_strong(cur); // the creator count again, for the next round
                    assert_eq!(step().0, Outcome::PrunedNoop, "push_first={push_first} {i}");
                }
                release(prev);
                hit();
                release(h);
                assert_eq!(step().0, Outcome::Collected(40), "and with the holder gone, all of it goes");
            });
        }
    }
}

#[test]
fn a_live_holder_next_to_a_dead_cycle() {
    both(|| unsafe {
        let (h, _, x) = held();
        let (a, b) = (dynamic(), dynamic());
        let kept = hint();
        handle(a, b);
        handle(b, a);
        RUNTIME.with(|r| r.borrow_mut().owner_hint = kept);
        release(a);
        release(b);
        let (outcome, d) = step();
        assert_eq!((outcome, d.checked, d.hint_hits), (Outcome::Collected(2), 3, 1));
        assert!(!pending());
        assert!(alive(h) && alive(x) && !alive(a) && !alive(b));
    });
}

#[test]
fn parallel_edges_stand_for_themselves() {
    for first in 0..2 {
        for mode in MODES {
            run(mode, move || unsafe {
                let (h, s, x) = held();
                put(s.add(1), h, x);
                assert_eq!(hint().slot, s.add(1).addr());
                hit();
                bork_ref_drop(s.add(first));
                let (outcome, d) = step();
                if first == 0 {
                    assert_eq!((outcome, d.hint_hits), (Outcome::PrunedNoop, 1), "the hinted one is left");
                } else {
                    assert!(outcome == Outcome::Collected(0) && missed(d, HintMiss::OtherTarget), "{d:?}");
                }
                bork_ref_drop(s.add(1 - first));
                assert_eq!(step().0, Outcome::Collected(2));
            });
        }
    }
}

#[test]
fn every_buffer_of_the_owner_is_found() {
    both(|| unsafe {
        // Segments never move; an old one is found behind the newer ones.
        let (h, _, x) = held();
        for k in 0..3 {
            buffer(h, 8 << k, None);
        }
        settle();
        churn(x);
        assert_eq!(hit().hint_units, 6, "the owner, three newer segments, this one, the slot");
    });
}

#[test]
fn many_holders_share_the_one_hint() {
    both(|| unsafe {
        open();
        let hs: Vec<(Arena, *mut RefHandle)> = (0..20).map(|_| dynamic()).map(|h| (h, buffer(h, 4, None))).collect();
        settle();
        for round in 0..4 {
            for &(h, s) in &hs {
                let x = dynamic();
                put(s.add(round), h, x);
                release(x);
                hit();
            }
        }
        for (h, _) in hs {
            release(h);
        }
        assert!(!pending(), "nothing backward here: counts free all of it");
    });
}

// ---- what is not ----------------------------------------------------------------------------------------------------

#[test]
fn an_owner_without_a_proof_proves_nothing() {
    both(|| unsafe {
        let (h, s, x) = held();
        hit();
        let outer = dynamic();
        let link = handle(outer, h);
        settle();
        plant(h, s, x);
        release(h); // live, through `outer` alone
        churn(x);
        let (outcome, d) = step();
        assert!(outcome == Outcome::Collected(0) && missed(d, HintMiss::OwnerUnproven), "{outcome:?} {d:?}");
        assert_eq!(d.hint_units, 1, "the registry is not looked at");
        assert_eq!(hint().target, x.addr(), "the edge may well be there: the hint stays");
        bork_ref_drop(link);
        assert!(!alive(h), "by count");
        assert_eq!(step().0, Outcome::Collected(2));
    });
}

/// Polls until nothing is pending, whatever the outcome.
unsafe fn settle_all() {
    while pending() {
        step();
    }
}

#[test]
fn a_dead_cycle_of_owner_and_target_is_collected() {
    both(|| unsafe {
        let (h, _, x) = held();
        hit();
        handle(x, h);
        settle_all();
        plant(h, std::ptr::null(), x);
        release(h);
        churn(x);
        let (outcome, d) = step();
        assert!(outcome == Outcome::Collected(3) && missed(d, HintMiss::OwnerUnproven), "{outcome:?} {d:?}");
    });
}

#[test]
fn a_cycle_of_hints_is_not_followed() {
    both(|| unsafe {
        open();
        let xs = chain(3);
        handle(xs[2], xs[0]);
        settle();
        xs.iter().for_each(|&x| release(x));
        let (outcome, d) = step();
        assert!(outcome == Outcome::Collected(3) && missed(d, HintMiss::OwnerUnproven), "{outcome:?} {d:?}");
    });
}

/// Every way an element leaves its slot. The hint still names the slot.
#[test]
fn an_edge_that_is_gone_is_no_proof() {
    unsafe fn pop(_: Arena, s: *mut RefHandle) {
        let mut taken = bork_ref_move(s);
        bork_ref_drop(&mut taken);
    }
    unsafe fn clear(_: Arena, s: *mut RefHandle) {
        bork_ref_drop(s);
    }
    unsafe fn set_none(h: Arena, s: *mut RefHandle) {
        bork_ref_store_take_adaptive(s, h, RefHandle::none());
    }
    /// `x` leaves; the same slot gets another target.
    unsafe fn set_other(h: Arena, s: *mut RefHandle) {
        let old = hint();
        let z = dynamic();
        put(s, h, z);
        RUNTIME.with(|r| r.borrow_mut().owner_hint = old);
    }
    for leave in [pop as unsafe fn(Arena, *mut RefHandle), clear, set_none, set_other] {
        for proven_before in [false, true] {
            for mode in MODES {
                run(mode, move || unsafe {
                    let (h, s, x) = held();
                    if proven_before {
                        hit();
                    }
                    leave(h, s);
                    let (outcome, d) = step();
                    assert!(outcome == Outcome::Collected(2) && missed(d, HintMiss::OtherTarget), "{outcome:?} {d:?}");
                    assert_eq!(hint(), OwnerHint::default(), "a hint without an edge is dropped");
                    assert!(alive(h) && !alive(x));
                });
            }
        }
    }
}

#[test]
fn growth_makes_the_hint_miss_and_the_edge_lives_on() {
    both(|| unsafe {
        let (h, s, x) = held();
        let new = grow(h, s, 4, 8);
        let (outcome, d) = step();
        assert!(outcome == Outcome::PrunedNoop && missed(d, HintMiss::OtherTarget), "the holder is a candidate and is scanned: {outcome:?} {d:?}");
        // The element leaves from the new address; another one takes its index.
        let z = dynamic();
        put(new, h, z);
        release(z);
        assert_eq!(step().0, Outcome::Collected(2));
        assert!(alive(h) && alive(z) && !alive(x));
    });
}

#[test]
fn a_destroyed_owner_is_not_looked_into_and_a_reused_block_not_read() {
    both(|| unsafe {
        let (h, s, x) = held();
        let keep = dynamic();
        let link = handle(keep, x);
        settle_all();
        plant(h, s, x);
        release(h); // by count; its blocks go back to the pool
        assert!(!alive(h));
        let h2 = dynamic();
        let s2 = buffer(h2, 4, None);
        let old = hint();
        put(s2, h2, x);
        bork_ref_drop(link);
        RUNTIME.with(|r| r.borrow_mut().owner_hint = old);
        let (outcome, d) = step();
        assert!(outcome == Outcome::PrunedNoop && missed(d, HintMiss::OwnerGone), "the new holder's scan finds it: {outcome:?} {d:?}");
        assert_eq!((d.hint_units, hint()), (1, OwnerHint::default()), "a dead owner does not block the next hint");
        bork_ref_drop(s2);
        assert_eq!(step().0, Outcome::Collected(2));
    });
}

/// A control block outlives its arena while a weak reference holds it, and a lexical arena is in the same table: neither is in D.
#[test]
fn an_owner_outside_d_is_gone() {
    run(GcMode::Rc, || unsafe {
        let (h, s, x) = held();
        hit();
        let keep = dynamic();
        handle(keep, x);
        bork_arena_retain_weak(h);
        release(h);
        assert_eq!(bork_arena_state(h), ArenaState::Dead);
        let lexical = bork_arena_push();
        settle_all();
        for owner in [h, lexical] {
            plant(owner, s, x);
            dynamic(); // no certificate settles it
            churn(x);
            let (_, d) = step();
            assert!(missed(d, HintMiss::OwnerGone), "{d:?}");
            assert_eq!(hint(), OwnerHint::default());
        }
        bork_arena_release_weak(h);
    });
}

#[test]
fn a_holder_that_lost_its_last_root_proves_nothing() {
    both(|| unsafe {
        let (h, _, x) = held();
        handle(x, h); // now the holder is in a cycle with its element
        settle_all();
        churn(x);
        plant(h, std::ptr::null(), x);
        release(h);
        assert_eq!(step().0, Outcome::Collected(3), "at the safepoint where it would have been");
    });
    both(|| unsafe {
        open();
        // By internalization, without a count change.
        let (x, h) = (dynamic(), dynamic());
        let s = buffer(h, 4, Some(x)).add(3);
        settle();
        release(x);
        hit();
        bork_arena_register_strong_root(x, h);
        churn(x);
        plant(h, s, x);
        assert_eq!(step().0, Outcome::Collected(2));
    });
}

#[test]
fn an_enum_is_a_miss_and_its_glue_is_not_run() {
    both(|| unsafe {
        open();
        let (h, x) = (dynamic(), dynamic());
        let field = slot_in(h);
        put(field, h, x);
        register_enum(h, field);
        settle();
        release(x);
        let seen = traced(|| {
            let (outcome, d) = step();
            assert!(outcome == Outcome::Collected(0) && missed(d, HintMiss::NotFound), "{outcome:?} {d:?}");
        });
        assert_eq!(seen, (0, 0));
        // Another variant is a new object; the old one stays registered and holds nothing.
        let other = slot_in(h);
        put(other, h, x);
        register_enum(h, other);
        bork_ref_drop(field);
        settle_all();
        plant(h, field, x);
        dynamic(); // no certificate settles it
        churn(x);
        assert!(missed(step().1, HintMiss::NotFound));
        assert!(alive(x));
    });
}

/// What the trace does not visit is not read, even if the bits there name the target.
#[test]
fn memory_outside_the_registered_slots_is_no_edge() {
    both(|| unsafe {
        let (h, s, x) = held();
        // A buffer of 2 in a block of 4, with a copy of the handle behind its end; and a slot nobody registered.
        let block = bork_arena_alloc(h, 4 * SLOT, 8).cast::<RefHandle>();
        std::ptr::write_bytes(block.cast::<u8>(), 0, 4 * SLOT);
        let header = bork_arena_alloc(h, 16, 8).cast::<BufHeader>();
        header.write(BufHeader { ptr: block, cap: 2 });
        bork_arena_register_glue(h, header.cast(), GlueKind::BufRefs as u32, Some(bork_buf_drop_refs), None);
        std::ptr::copy_nonoverlapping(s, block.add(2), 1);
        let loose = slot_in(h);
        std::ptr::copy_nonoverlapping(s, loose, 1);
        bork_ref_drop(s);
        settle_all();
        assert!(!alive(x));
        // An address inside a slot is not a slot.
        let (a, b) = dead_pair(h, std::ptr::null());
        plant(h, s.byte_add(8), a);
        let (outcome, d) = step();
        assert!(outcome == Outcome::Collected(2) && missed(d, HintMiss::NotFound), "{outcome:?} {d:?}");
        assert!(!alive(b));
        for (what, at) in [("past the end", block.add(2).cast_const()), ("unregistered", loose.cast_const()), ("null", std::ptr::null())] {
            let (a, b) = dead_pair(h, at);
            let (outcome, d) = step();
            assert!(outcome == Outcome::Collected(2) && missed(d, HintMiss::NotFound), "{what}: {outcome:?} {d:?}");
            assert!(!alive(a) && !alive(b), "{what}");
        }
    });
}

/// A dead pair whose first arena is the target of a hint into `h` at `at`; the bits at `at`, if any, are made to name it.
unsafe fn dead_pair(h: Arena, at: *const RefHandle) -> (Arena, Arena) {
    let (a, b) = (dynamic(), dynamic());
    handle(a, b);
    handle(b, a);
    if !at.is_null() && matches!((*at).kind, RefKind::Strong | RefKind::Back) {
        (*at.cast_mut()).control = a;
    }
    settle_all();
    release(a);
    release(b);
    plant(h, at, a);
    (a, b)
}

#[test]
fn a_strong_root_is_no_slot() {
    both(|| unsafe {
        open();
        let (h, x) = (dynamic(), dynamic());
        bork_arena_retain_strong(x);
        bork_arena_register_strong_root(h, x);
        settle();
        release(x);
        // The entry's value is a token. As an address it must be neither matched nor read.
        plant(h, x.cast(), x);
        let (outcome, d) = step();
        assert!(outcome == Outcome::Collected(0) && missed(d, HintMiss::NotFound), "{outcome:?} {d:?}");
    });
}

#[test]
fn a_target_that_needs_no_proof_or_is_no_candidate_is_no_attempt() {
    both(|| unsafe {
        let (h, _, x) = held();
        hit();
        churn(h);
        assert_eq!(step().1.hint_attempts, 0, "x is no candidate, h has a root");
        bork_arena_retain_strong(x);
        churn(x);
        let (outcome, d) = step();
        assert_eq!((outcome, d.hits, d.hint_attempts), (Outcome::PrunedNoop, 1, 0));
    });
}

// ---- the oracle notices -----------------------------------------------------------------------------------------------

/// The hint is taken for a proof. Its target is dead, and another candidate reaches it, so the set destroyed would be right.
#[test]
fn the_oracle_aborts_on_a_false_hint_that_another_candidate_hides() {
    for policy in ["rc", "rc-hybrid"] {
        let err = assert_aborts(&format!("hint_false:{policy}"), &[], false, &[collector::COLLECTOR_MARKER, "garbage oracle: pruned as live but garbage"]);
        assert!(!err.contains("SURVIVED"), "{err}");
    }
}

pub(super) fn child_case(case: &str) {
    let mode = if case.contains("rc-hybrid") { GcMode::RcHybrid } else { GcMode::Rc };
    super::gc_config::with_config(super::memo_tests::cfg(mode, 1, 0), || unsafe {
        open();
        // a, b and c are dead; the hint names `a`, and `b` reaches it.
        let (a, b, c) = (dynamic(), dynamic(), dynamic());
        for (f, t) in [(b, c), (c, b), (b, a)] {
            handle(f, t);
        }
        settle();
        [b, a, c].iter().for_each(|&x| release(x));
        tests_hooks::FALSE_HINT.set(true);
        poll();
        eprintln!("SURVIVED");
    });
}

// ---- cost -----------------------------------------------------------------------------------------------------------

#[test]
fn a_check_looks_at_a_limited_number_of_entries() {
    for newer in [HINT_ENTRY_CAP - 1, HINT_ENTRY_CAP, 10 * HINT_ENTRY_CAP] {
        for mode in MODES {
            run(mode, move || unsafe {
                let (h, _, x) = held();
                hit();
                pad(h, newer);
                settle();
                churn(x);
                let (outcome, d) = step();
                if newer < HINT_ENTRY_CAP {
                    assert_eq!((outcome, d.hint_hits, d.hint_units), (Outcome::PrunedNoop, 1, HINT_MAX_UNITS as u64));
                } else {
                    assert!(outcome == Outcome::Collected(0) && missed(d, HintMiss::Limit), "{outcome:?} {d:?}");
                    assert_eq!(d.hint_units, HINT_MAX_UNITS as u64 - 1);
                }
            });
        }
    }
}

#[test]
fn the_hint_and_the_scan_share_one_budget() {
    both(|| unsafe {
        open();
        let h = dynamic();
        let slots = buffer(h, 200, None);
        let xs = chain(4);
        xs.iter().for_each(|&x| pad(x, 100));
        put(slots, h, xs[0]);
        settle();
        xs.iter().for_each(|&x| release(x));
        // 64 + 4 * 32 = 192 units: three for the hint, 101 for the first arena, and the second runs out.
        let (outcome, d) = step();
        assert_eq!((outcome, d.hint_units, d.units), (Outcome::Collected(0), 3, 189), "{d:?}");
    });
}

// ---- policies, Full and certificates --------------------------------------------------------------------------------

#[test]
fn a_full_that_is_due_ignores_the_hint() {
    run(GcMode::Rc, || unsafe {
        let (_, _, x) = held();
        hit();
        let kept = hint();
        let many: Vec<Arena> = (0..CANDIDATE_CAP).map(|_| dynamic()).collect();
        churn(x);
        many.iter().for_each(|&m| churn(m));
        assert_eq!(step(), (Outcome::Collected(0), Pruned::default()), "soft cap");
        assert_eq!(hint(), kept);
        dynamic();
        churn(x);
        hit();
    });
    run(GcMode::RcHybrid, || unsafe {
        let (h, s, x) = held();
        hit();
        // Analyses that ran, until `spent > budget`.
        while !RUNTIME.with(|r| r.borrow().policy.full_due()) {
            plant(h, std::ptr::null(), h);
            dynamic();
            batch(&[x]);
            assert_eq!(step().0, Outcome::Collected(0));
        }
        plant(h, s, x);
        dynamic();
        batch(&[x]);
        assert_eq!(step(), (Outcome::Collected(0), Pruned::default()), "spent > budget");
        dynamic();
        batch(&[x]);
        let budget = || RUNTIME.with(|r| (r.borrow().policy.spent(), r.borrow().policy.budget()));
        let before = budget();
        hit();
        assert_eq!(budget(), before, "a pruned generation spends nothing");
    });
}

#[test]
fn forced_eager_and_ordinary_polls_do_not_ask_the_hint() {
    both(|| unsafe {
        let (_, _, x) = held();
        let attempts = || collector::prune_stats().seeds.hint_attempts;
        let before = attempts();
        assert_eq!(collector::force_collect(), 0);
        churn(x);
        bork_gc_poll();
        assert!(!pending());
        assert_eq!(attempts(), before);
    });
    for mode in MODES {
        collector_test(GcConfig::with_mode(mode, true), || unsafe {
            open_eager();
            let h = dynamic();
            let s = buffer(h, 4, None);
            let x = dynamic();
            put(s, h, x);
            release(x);
            assert_eq!(poll(), Outcome::Collected(0));
            assert_eq!(collector::prune_stats().seeds, Pruned::default());
        });
    }
}

unsafe fn open_eager() {
    let (a, b) = (dynamic(), dynamic());
    handle(b, a);
    assert_eq!(poll(), Outcome::Collected(0));
}

#[test]
fn a_certificate_comes_only_from_the_analysis_of_the_rest() {
    run(GcMode::Rc, || unsafe {
        let (_, _, x) = held();
        let outside = dynamic();
        let kept = hint();
        let u = dynamic();
        handle(outside, u);
        settle_all();
        RUNTIME.with(|r| r.borrow_mut().owner_hint = kept);
        release(u);
        churn(x);
        let (outcome, d) = step();
        assert_eq!((outcome, d.hint_hits, d.checked), (Outcome::Collected(0), 1, 2));
        assert!(certified(), "partly pruned: the analysis of the rest certifies");
        batch(&[x, u]);
        assert_eq!(step(), (Outcome::CertifiedNoop, Pruned::default()));
        dynamic();
        batch(&[x]);
        hit();
        assert!(!certified());
    });
}

/// One domain collects; another thread's runtime has a hint of its own that nobody reads and that never reaches this one.
#[test]
fn the_hint_belongs_to_its_domain() {
    run(GcMode::Rc, || unsafe {
        let (_, _, x) = held();
        let mine = hint();
        std::thread::spawn(|| {
            super::gc_config::with_config(GcConfig::OFF, || {
                assert_eq!(hint(), OwnerHint::default());
                // The same small ids as in the collecting domain.
                for _ in 0..8 {
                    handle(dynamic(), dynamic());
                }
                assert_eq!(hint(), OwnerHint::default());
            })
        })
        .join()
        .unwrap();
        assert_eq!(hint(), mine);
        churn(x);
        hit();
    });
}

// ---- cost in time (run with --release --ignored --nocapture) ----------------------------------------------------------

/// `prune` alone on a batch of one, 1000 times: every outcome of a check, the dearest miss included.
#[test]
#[ignore = "measurement, not a check"]
fn hint_costs() {
    for (what, newer, rooted, planted) in [("no hint", 0, true, false), ("hit", 0, true, true), ("hit behind 31 entries", 31, true, true), ("owner without a root", 0, false, true), ("limit: 32 entries, no slot", 1000, true, true)] {
        collector_test(super::memo_tests::cfg(GcMode::Rc, u64::MAX, u64::MAX), move || unsafe {
            let (a, b) = (dynamic(), dynamic());
            handle(b, a);
            let (h, x, outer) = (dynamic(), dynamic(), dynamic());
            let s = buffer(h, 4, None);
            put(s, h, x);
            pad(h, newer);
            release(x);
            if !rooted {
                handle(outer, h);
                release(h);
            }
            let (mut ns, mut last) = (Vec::new(), Pruned::default());
            for _ in 0..1000 {
                RUNTIME.with(|r| r.borrow_mut().policy.consume_settled());
                churn(x);
                plant(h, s, if planted { x } else { h });
                RUNTIME.with(|r| {
                    let RuntimeState { policy, controls, owner_hint, .. } = &mut *r.borrow_mut();
                    let t = std::time::Instant::now();
                    last = policy.prune(controls, owner_hint);
                    ns.push(t.elapsed().as_nanos() as u64);
                });
            }
            ns.sort_unstable();
            println!("{what} | p50={} p95={} p99={} ns | hits={} units={} misses={:?}", ns[500], ns[950], ns[990], last.hint_hits, last.hint_units, last.hint_misses);
        });
    }
}
