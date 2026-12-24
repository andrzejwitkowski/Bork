//! How the tables of D and S get their room (#518): once for D when the gate opens, in few steps and within bounds for S, and never by the size of D.

use std::collections::HashMap;
use std::ffi::c_void;

use super::collector_tests::{collector_test, gated_pair, handle, RC};
use super::policy::{self, Membership};
use super::policy_tests::{dynamic, inc, object};
use super::tests_hooks::{HASHES, S_ROOM};
use super::*;
use crate::refs::*;

fn hashes(f: impl FnOnce()) -> usize {
    let before = HASHES.get();
    f();
    HASHES.get() - before
}

fn id(arena: *mut c_void) -> ArenaId {
    ArenaId::from_token(arena)
}

/// The edge that opens the gate copies D: no arena is hashed again because the table grew.
#[test]
fn the_gate_hashes_every_arena_once() {
    for n in [2, 3, 4, 100, 3000] {
        collector_test(RC, move || unsafe {
            let arenas: Vec<_> = (0..n).map(|_| dynamic()).collect();
            let (oldest, newest) = (arenas[0], arenas[n - 1]);
            let object = object(oldest);
            let count = hashes(|| drop_stored(create_in(newest, oldest, object, true, None).0, None, false));
            // The edge takes its two arenas and, after the gate, the target again. The release: the control, and the candidate it queues.
            assert_eq!(count, n + 3 + 2, "{n} arenas");
        });
    }
}

/// Only some of the controls belong to D; the others are lexical arenas and dead ones whose controls weak leases hold. The table is made once, for D and not for
/// all controls: too large a one, even if it is given back, would be hashed again or keep its room.
#[test]
fn the_gate_makes_room_for_d_and_not_for_all_controls() {
    let controls = 2000;
    for (share, lexical) in [(100, false), (50, false), (50, true), (10, false), (10, true), (1, false), (1, true)] {
        collector_test(RC, move || unsafe {
            let (mut in_d, mut weak) = (Vec::new(), Vec::new());
            for i in 0..controls {
                if i * share / 100 != (i + 1) * share / 100 {
                    in_d.push(dynamic());
                } else if lexical {
                    bork_arena_push();
                } else {
                    let dead = dynamic();
                    bork_arena_retain_weak(dead);
                    bork_arena_release_strong(dead);
                    weak.push(dead);
                }
            }
            let (oldest, newest) = (in_d[0], in_d[in_d.len() - 1]);
            let object = object(oldest);
            let count = hashes(|| drop_stored(create_in(newest, oldest, object, true, None).0, None, false));
            let what = format!("{share}% of the controls, the rest lexical: {lexical}");
            assert_eq!(count, in_d.len() + 3 + 2, "{what}: every arena of D once, and what the edge and its release take");
            let capacity = RUNTIME.with(|r| r.borrow().policy.membership().unwrap().capacity());
            assert_eq!(capacity, HashMap::<ArenaId, usize>::with_capacity(in_d.len()).capacity(), "{what}: the smallest table for D");
            for x in weak {
                bork_arena_release_weak(x);
            }
        });
    }
}

/// A chain of `n` arenas, each held only by the one before it. Returns the first, whose creator still holds it.
unsafe fn chain(n: usize) -> *mut c_void {
    let first = dynamic();
    let mut last = first;
    for _ in 1..n {
        let next = dynamic();
        handle(last, next);
        bork_arena_release_strong(next);
        last = next;
    }
    first
}

unsafe fn analyse(seed: *mut c_void, members: usize) -> usize {
    let batch = inc(&[id(seed)]);
    hashes(|| assert_eq!(policy::analyze_with(batch).unwrap().stats.members, members))
}

/// What an analysis hashes: the seed's control, for every other arena its edge and its control, and the members a growing table moves. The table goes from 3
/// to 14, 56, 224, 896 and 3584 places, with one more look at a target each time it is full; by doubling the same S moves 3,577 members.
#[test]
#[cfg(not(feature = "debug-runtime"))] // the completeness check of the debug runtime looks up all of D
fn a_growing_s_is_moved_seldom() {
    collector_test(RC, || unsafe {
        let _gate = gated_pair();
        let first = chain(3000);
        assert_eq!(analyse(first, 3000), 1 + 2 * 2999 + (3 + 14 + 56 + 224 + 896) + 5);
        bork_arena_release_strong(first);
    });
}

/// S that fills its table to the last place, as three members do: an edge inside S costs one hash as anywhere, and a target that stays outside S makes no
/// table grow. Only a new member does.
#[test]
fn a_full_table_grows_for_a_new_member_only() {
    collector_test(RC, || unsafe {
        let _gate = gated_pair();
        let [a, b, c, rooted] = [(); 4].map(|()| dynamic());
        for (from, to) in [(a, b), (b, c), (c, a)] {
            handle(from, to);
        }
        let ring = [a, b, c].map(id);
        // (hashes, members, places) of one analysis from the whole ring.
        let look = |truncate| {
            let batch = inc(&ring);
            let mut members = 0;
            let hashes = hashes(|| members = policy::analyze_batch(batch, truncate).unwrap().stats.members);
            (if cfg!(feature = "debug-runtime") { 0 } else { hashes }, members, S_ROOM.get())
        };
        let n = |hashes| if cfg!(feature = "debug-runtime") { 0 } else { hashes };
        assert_eq!(look(false), (n(3 + 3), 3, 3), "three controls and three edges");
        handle(a, rooted);
        assert_eq!(look(true), (n(3 + 3 + 2), 3, 3), "the closure stops at the target: it is looked for in S and in the controls, and that is all");
        assert_eq!(look(false), (n(3 + 3 + 2 + 1 + 3), 4, 14), "it joins: it is put in, and three members move");
        for x in [a, b, c, rooted] {
            bork_arena_release_strong(x);
        }
    });
}

/// A small analysis costs the same whatever else is in D: the same hashes and the same table.
#[test]
fn a_small_analysis_does_not_know_the_size_of_d() {
    // The debug runtime looks at every arena after every call.
    for others in [0, if cfg!(feature = "debug-runtime") { 500 } else { 5000 }] {
        collector_test(RC, move || unsafe {
            let _gate = gated_pair();
            let rest: Vec<_> = (0..others).map(|_| dynamic()).collect();
            let first = chain(2);
            let hashes = analyse(first, 2);
            assert_eq!(S_ROOM.get(), 3, "{others} others: the smallest table");
            // The completeness check of the debug runtime does look up all of D.
            if !cfg!(feature = "debug-runtime") {
                assert_eq!(hashes, 3, "{others} others: the seed's control; the edge and the control of the arena it finds");
            }
            for x in rest {
                bork_arena_release_strong(x);
            }
            bork_arena_release_strong(first);
        });
    }
}

/// The price of growing in larger steps is spare room. At no size of S may it pass 1 MiB over a table that doubles.
#[test]
fn the_spare_room_of_s_is_bounded() {
    let bytes = |capacity: usize| (capacity * 8 / 7).next_power_of_two() * (std::mem::size_of::<(ArenaId, usize)>() + 1);
    let (mut s, mut doubling) = (Membership::default(), HashMap::new());
    let mut worst = 0;
    for n in 1..=300_000 {
        let next = ArenaId::new(n);
        s.make_room();
        s.insert(next);
        doubling.insert(next, n);
        worst = worst.max(bytes(s.capacity()).saturating_sub(bytes(doubling.capacity())));
        assert!(s.capacity() >= doubling.capacity(), "{n}: never less room than by doubling");
    }
    assert_eq!(worst, 32_768 * 17, "the largest table that is reached by a fourfold step has 65,536 places");
    assert!(worst < 1 << 20);
}
