//! How the table of D gets its room (#518): once, when the gate opens.

use super::collector_tests::{collector_test, gated_pair, RC};
use super::policy_tests::{dynamic, object};
use super::tests_hooks::HASHES;
use super::*;
use crate::refs::*;

fn hashes(f: impl FnOnce()) -> usize {
    let before = HASHES.get();
    f();
    HASHES.get() - before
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
