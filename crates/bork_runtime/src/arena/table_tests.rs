//! How the tables of D and S get their room (#518): once for D when the gate opens, and never by the size of D for S.

use std::ffi::c_void;

use super::collector_tests::{collector_test, gated_pair, handle, RC};
use super::policy;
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

/// D lives as long as the domain, so it does not keep room for the arenas outside it: lexical ones, and dead ones whose controls weak leases hold.
#[test]
fn the_gate_keeps_no_room_for_arenas_outside_d() {
    collector_test(RC, || unsafe {
        let scope = bork_arena_push();
        for _ in 0..2000 {
            bork_arena_push_child(scope);
        }
        let dead: Vec<_> = (0..2000).map(|_| dynamic()).collect();
        for &x in &dead {
            bork_arena_retain_weak(x);
            bork_arena_release_strong(x);
        }
        let _gate = gated_pair();
        let capacity = RUNTIME.with(|r| r.borrow().policy.membership().unwrap().capacity());
        assert_eq!(capacity, 3, "the smallest table, for two arenas");
        for x in dead {
            bork_arena_release_weak(x);
        }
    });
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
