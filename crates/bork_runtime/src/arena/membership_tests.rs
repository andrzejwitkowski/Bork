//! Membership in D is read from the control of an arena (#518): once the gate is open, D holds exactly the arenas that are Alive and dynamic.
//!
//! Three questions: is it so at every moment, also while arenas die; is a D that says something else noticed; and is D really not looked up any more.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

use super::collector_tests::{collector_test, gated_pair, handle, RC};
use super::gc_config::{GcConfig, GcMode};
#[cfg(feature = "debug-runtime")]
use super::policy::Batch;
use super::policy::PolicyError;
use super::policy_tests::{assert_membership_matches_scan, dynamic, inc, object, slot_in, Rng};
use super::tests_hooks::HASHES;
use super::*;
use crate::refs::*;

const MODES: [GcMode; 4] = [GcMode::Off, GcMode::Tracing, GcMode::Rc, GcMode::RcHybrid];

fn id(arena: *mut c_void) -> ArenaId {
    ArenaId::from_token(arena)
}

fn put_into_d(arena: *mut c_void) {
    RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().insert(id(arena)));
}

fn take_out_of_d(arena: *mut c_void) {
    RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().remove(id(arena)));
}

/// Opens the gate, under `Off` too, where nothing ever takes the work away.
unsafe fn open_gate() {
    let (older, newer) = (dynamic(), dynamic());
    handle(newer, older);
}

fn lookups(f: impl FnOnce()) -> usize {
    let before = HASHES.get();
    f();
    HASHES.get() - before
}

/// One lookup of the arena, and one of the candidates where they are asked; D is not looked up (#518).
#[test]
fn an_event_does_not_look_d_up() {
    collector_test(RC, || unsafe {
        let (a, b) = gated_pair();
        let x = dynamic();
        for _ in 0..4 {
            bork_arena_retain_strong(x);
        }
        // `a` is queued first, so the map of candidates is not empty: an empty one hashes nothing.
        bork_arena_retain_strong(a);
        bork_arena_release_strong(a);
        assert_eq!(lookups(|| release_strong_internal(x)), 3, "E1 of a new candidate: its control, is it queued, queue it");
        #[cfg(feature = "debug-runtime")]
        debug::ledger::release_raw(x.addr());
        assert_eq!(lookups(|| release_strong_internal(x)), 2, "E1 of a queued one");
        #[cfg(feature = "debug-runtime")]
        debug::ledger::release_raw(x.addr());
        let (slot, lexical) = (slot_in(x), bork_arena_push());
        let empty = slot_in(lexical);
        assert_eq!(lookups(|| bork_arena_register_ref_drop(x, slot)), 2, "E2 of a queued one");
        assert_eq!(lookups(|| bork_arena_register_ref_drop(lexical, empty)), 1, "E2 of a lexical owner");
        // Its mode, Destroying, the drops, the end, the control itself, and the weak lease on the parent.
        assert_eq!(lookups(|| bork_arena_pop(lexical)), 6, "the end of a lexical arena");
        for _ in 0..3 {
            bork_arena_release_strong(x);
        }
        bork_arena_release_strong(b);
    });
}

/// An analysis looks each arena up once, whether it starts from it or finds it, and asks S once for every edge.
#[test]
#[cfg(not(feature = "debug-runtime"))] // the completeness check of the debug runtime looks up all of D
fn an_analysis_looks_each_arena_up_once() {
    collector_test(RC, || unsafe {
        let (a, b) = gated_pair();
        handle(a, b); // a -> b and b -> a
        let analyse = |seeds: &[*mut c_void]| {
            let batch = inc(&seeds.iter().map(|&s| id(s)).collect::<Vec<_>>());
            lookups(|| assert_eq!(policy::analyze_with(batch).unwrap().stats.members, 2))
        };
        assert_eq!(analyse(&[a, b]), 2 + 2, "two seeds, two edges inside S");
        assert_eq!(analyse(&[a]), 1 + 2 + 2, "one seed; two edges; the arena found is looked up and becomes a member");
        bork_arena_release_strong(b); // `a` is held by `b` only
    });
}

thread_local! {
    /// Arenas that say on their death what D and the controls held then.
    static DYING: RefCell<Vec<ArenaId>> = const { RefCell::new(Vec::new()) };
    static DEATHS: Cell<usize> = const { Cell::new(0) };
}

/// Drop glue: runs while its arena is Destroying, and others of the same set may be Destroying or already Dead.
unsafe extern "C" fn drop_that_looks(value: *mut c_void) {
    assert_membership_matches_scan();
    let own = ArenaId::new(value.cast::<usize>().read());
    let (state, listed) = RUNTIME.with(|r| {
        let r = r.borrow();
        (r.controls[&own].state, r.policy.membership().unwrap().ids().contains(&own))
    });
    assert_eq!((state, listed), (ArenaState::Destroying, false));
    DYING.with(|d| d.borrow_mut().push(own));
    DEATHS.set(DEATHS.get() + 1);
}

unsafe fn watched(arena: *mut c_void) -> *mut c_void {
    let value = bork_arena_alloc(arena, 8, 8);
    value.cast::<usize>().write(arena.addr());
    register_drop_internal(arena, value, drop_that_looks);
    arena
}

/// By reference counting with a chain behind it, by the end of a scope, and as one set of garbage by the collector.
#[test]
fn d_and_the_controls_agree_while_arenas_die() {
    for mode in [GcMode::Tracing, GcMode::Rc, GcMode::RcHybrid] {
        collector_test(GcConfig::with_mode(mode, false), || unsafe {
            let _gate = gated_pair();
            let (first, second) = (watched(dynamic()), watched(dynamic()));
            handle(first, second);
            bork_arena_release_strong(second);
            bork_arena_release_strong(first);
            assert_eq!(DEATHS.get(), 2, "the chain");
            let scope = bork_arena_push();
            let scoped = watched(bork_arena_create_dynamic(scope, 1));
            bork_arena_release_strong(scoped);
            bork_arena_pop(scope);
            assert_eq!(DEATHS.get(), 3, "the scoped arena");
            let (a, b) = (watched(dynamic()), watched(dynamic()));
            handle(a, b);
            handle(b, a);
            bork_arena_release_strong(a);
            bork_arena_release_strong(b);
            assert!(collector::force_collect() >= 0);
            assert_eq!(DEATHS.get(), 5, "the cycle");
            assert_membership_matches_scan();
        });
    }
}

/// Random programs over all kinds of arenas: after every step D is a scan of the controls, under every policy.
#[test]
fn d_is_a_scan_of_the_controls_after_every_step() {
    for mode in MODES {
        let mut kinds = 0;
        for seed in 1..=40u64 {
            let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let out = seen.clone();
            collector_test(GcConfig::with_mode(mode, false), move || unsafe {
                let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                let (mut lexical, mut held, mut weak) = (vec![bork_arena_push()], Vec::new(), Vec::new());
                // Of every kind one that is older than the gate, a dead one with a control included.
                let (early, gone) = (bork_arena_create_dynamic(lexical[0], 1), dynamic());
                bork_arena_retain_weak(gone);
                bork_arena_release_strong(gone);
                open_gate();
                assert_membership_matches_scan();
                bork_arena_release_strong(early);
                bork_arena_release_weak(gone);
                let mut done = BTreeSet::new();
                for _ in 0..80 {
                    let op = rng.below(9);
                    match op {
                        0 => held.push(dynamic()),
                        1 => lexical.push(bork_arena_push_child(*lexical.last().unwrap())),
                        2 if lexical.len() > 1 => bork_arena_pop(lexical.pop().unwrap()),
                        3 if !held.is_empty() => bork_arena_release_strong(held.swap_remove(rng.below(held.len()))),
                        4 if held.len() > 1 => {
                            let (x, y) = (held[rng.below(held.len())], held[rng.below(held.len())]);
                            if x != y {
                                handle(x, y);
                            }
                        }
                        5 if held.len() > 1 => {
                            // A handle changes its owner: rehome, then a move out of the slot.
                            let (x, y) = (held[0], held[held.len() - 1]);
                            let mut slot = bork_ref_create_adaptive(x, y, object(y));
                            let mut other = bork_ref_rehome_adaptive(y, slot);
                            bork_ref_drop_value(bork_ref_move(&mut slot));
                            bork_ref_drop(&mut other);
                        }
                        6 if !held.is_empty() && weak.len() < 4 => {
                            let x = held[rng.below(held.len())];
                            bork_arena_retain_weak(x);
                            weak.push(x);
                        }
                        7 => bork_gc_poll(),
                        8 => {
                            // A scoped arena: its events, and its end before that of its scope.
                            let scoped = bork_arena_create_dynamic(*lexical.last().unwrap(), 1);
                            assert_membership_matches_scan();
                            bork_arena_retain_strong(scoped);
                            bork_arena_release_strong(scoped);
                            if mode.is_r() {
                                assert!(RUNTIME.with(|r| r.borrow().policy.candidates().unwrap().contains(&id(scoped))), "E1 of a scoped arena is a candidate");
                            }
                            bork_arena_release_strong(scoped);
                        }
                        _ => continue,
                    }
                    done.insert(op);
                    assert_membership_matches_scan();
                }
                out.store(done.len(), std::sync::atomic::Ordering::Relaxed);
                for x in weak {
                    bork_arena_release_weak(x);
                }
            });
            kinds = kinds.max(seen.load(std::sync::atomic::Ordering::Relaxed));
        }
        assert_eq!(kinds, 9, "{mode:?}: the generator reaches every step");
    }
}

/// What `f` panics with.
fn complaint(f: impl FnOnce()) -> String {
    let panic = catch_unwind(AssertUnwindSafe(f)).expect_err("a broken D must be noticed");
    panic.downcast_ref::<String>().cloned().unwrap_or_default()
}

/// D broken by hand in every direction. The code trusts the control, so it has to say when D disagrees.
#[test]
fn an_event_notices_a_d_that_disagrees_with_the_control() {
    for mode in MODES {
        collector_test(GcConfig::with_mode(mode, false), move || unsafe {
            open_gate();
            // Alive and dynamic, but not in D.
            let lost = dynamic();
            let slot = slot_in(lost);
            bork_arena_retain_strong(lost);
            take_out_of_d(lost);
            if mode != GcMode::Off {
                #[cfg(feature = "debug-runtime")]
                debug::ledger::release_raw(lost.addr());
                assert!(complaint(|| release_strong_internal(lost)).contains("D and the control of arena"), "{mode:?}: E1");
                assert!(complaint(|| register_glue(lost, slot.cast(), GlueKind::RefSlot, drop_that_looks, None)).contains("D and the control of arena"), "{mode:?}: E2");
            } else {
                bork_arena_release_strong(lost);
            }
            #[cfg(feature = "debug-runtime")]
            debug::ledger::release_raw(lost.addr());
            assert!(complaint(|| release_strong_internal(lost)).contains("D and the control of arena"), "{mode:?}: its destruction");
            // In D, but lexical.
            let lexical = bork_arena_push();
            let slot = slot_in(lexical);
            put_into_d(lexical);
            assert_eq!(policy::analyze_now().unwrap_err(), PolicyError::StaleMember(lexical.addr()), "{mode:?}: a Full");
            if mode != GcMode::Off {
                assert!(complaint(|| register_glue(lexical, slot.cast(), GlueKind::RefSlot, drop_that_looks, None)).contains("D and the control of arena"), "{mode:?}: E2 of a lexical owner");
            }
            assert!(complaint(|| destroy_control(id(lexical))).contains("D and the control of arena"), "{mode:?}: the end of a lexical arena");
            take_out_of_d(lexical);
        });
    }
}

/// The analysis trusts the control as well. The debug runtime compares it with all of D before anything is destroyed.
#[test]
#[cfg(feature = "debug-runtime")]
fn an_analysis_notices_a_d_that_disagrees_with_the_control() {
    collector_test(RC, || unsafe {
        let (a, b) = gated_pair();
        handle(a, b);
        // Alive and dynamic, found through an edge or as a seed, but not in D.
        take_out_of_d(b);
        for seeds in [vec![id(a)], vec![id(b)], vec![id(a), id(b)]] {
            assert!(matches!(policy::analyze_with(inc(&seeds)).unwrap_err(), PolicyError::IncompleteSnapshot { .. }), "{seeds:?}");
        }
        put_into_d(b);
        // Dead, with a control that a weak lease keeps.
        let dead = dynamic();
        bork_arena_retain_weak(dead);
        bork_arena_release_strong(dead);
        put_into_d(dead);
        for batch in [Batch::Full, inc(&[id(a)]), inc(&[id(a), id(dead)])] {
            assert_eq!(policy::analyze_with(batch).unwrap_err(), PolicyError::StaleMember(dead.addr()));
        }
        take_out_of_d(dead);
        bork_arena_release_weak(dead);
        assert!(policy::analyze_with(inc(&[id(a)])).is_ok());
    });
}

/// Drop glue that puts its own arena back into D: Destroying, then Dead, but a member.
unsafe extern "C" fn drop_that_returns(value: *mut c_void) {
    let own = ArenaId::new(value.cast::<usize>().read());
    RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().insert(own));
    assert_eq!(policy::analyze_now().unwrap_err(), PolicyError::InDestruction, "no analysis sees a half-destroyed arena");
}

#[test]
fn a_dying_arena_that_stays_in_d_is_noticed() {
    collector_test(RC, || unsafe {
        let _gate = gated_pair();
        let x = dynamic();
        let value = bork_arena_alloc(x, 8, 8);
        value.cast::<usize>().write(x.addr());
        register_drop_internal(x, value, drop_that_returns);
        bork_arena_release_strong(x);
        assert_eq!(policy::analyze_now().unwrap_err(), PolicyError::StaleMember(x.addr()));
        take_out_of_d(x);
        assert!(policy::analyze_now().is_ok());
    });
}
