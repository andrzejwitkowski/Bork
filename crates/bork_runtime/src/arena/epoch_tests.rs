//! Graph Mutation Epoch (#499): T1-T19. Each mutation must move the epoch; the oracle (`checkpoint`) re-traces D and E
//! and fails if they differ under an unchanged token.

use std::collections::HashMap;
use std::ffi::c_void;
use std::process::Command;

use super::collector;
use super::collector_tests::{collector_test, gated_pair, handle, no_trace, RC};
use super::epoch::{self, checkpoint, current_value, epoch_matches, stable_token, Hook};
use super::gc_config::{GcConfig, GcMode};
use super::policy_tests::{alive, dynamic, object, slot_in, Rng};
use super::*;
use crate::refs::*;

const OFF: GcConfig = GcConfig::with_mode(GcMode::Off, false);

/// Runs `op`; the epoch must move exactly `delta` times and the oracle must stay quiet.
fn moves(delta: u64, op: impl FnOnce()) {
    checkpoint().unwrap();
    let before = current_value();
    op();
    assert_eq!(current_value() - before, delta, "epoch delta");
    checkpoint().unwrap();
}

/// `op` changes D or E and only `hook` reports it: with the hook off, the oracle must object.
fn oracle_catches(hook: Hook, op: impl FnOnce()) {
    checkpoint().unwrap();
    epoch::DISABLED.set(Some(hook));
    op();
    epoch::DISABLED.set(None);
    let message = checkpoint().expect_err("a missing hook must be noticed");
    assert!(message.contains("changed"), "{message}");
}

/// A live graph with the gate open: `b` is held by its creator count, `a` only by `b -> a`.
unsafe fn open() -> (*mut c_void, *mut c_void) {
    let (a, b) = gated_pair();
    checkpoint().unwrap();
    (a, b)
}

/// A new handle `from -> to`, in flight (not yet stored).
unsafe fn create(from: *mut c_void, to: *mut c_void) -> RefHandle {
    bork_ref_create_adaptive(from, to, object(to))
}

/// Stores `value` into `slot`, consuming it, as generated code does.
unsafe fn put(slot: *mut RefHandle, owner: *mut c_void, value: RefHandle) {
    bork_ref_store_take_adaptive(slot, owner, value);
}

unsafe fn none_into(slot: *mut RefHandle, owner: *mut c_void) {
    put(slot, owner, RefHandle::none());
}

#[test]
fn epoch_t1_t2_create_and_last_release_change_d() {
    collector_test(RC, || unsafe {
        open();
        let mut leaf = std::ptr::null_mut();
        moves(1, || leaf = dynamic());
        moves(1, || bork_arena_release_strong(leaf));
        assert!(!alive(leaf));
        moves(0, || {
            let lexical = bork_arena_push();
            bork_arena_pop(lexical);
        });
        oracle_catches(Hook::Create, || {
            dynamic();
        });
        let other = dynamic();
        oracle_catches(Hook::Destroy, || bork_arena_release_strong(other));
    });
}

#[test]
fn epoch_t3_destroy_set_of_a_cycle_changes_d() {
    collector_test(RC, || unsafe {
        let (a, b) = open();
        bork_arena_register_strong_root(a, b);
        checkpoint().unwrap();
        let before = current_value();
        assert_eq!(collector::force_collect(), 2);
        assert!(current_value() > before);
        checkpoint().unwrap();
    });
}

#[test]
fn epoch_t4_t10_retarget_and_store_none() {
    collector_test(RC, || unsafe {
        let (a, b) = open();
        let c = dynamic();
        let slot = handle(a, b);
        checkpoint().unwrap();
        // create + rehome, both attributed to `a`; `b` and `c` stay alive.
        moves(2, || put(slot, a, create(a, c)));
        oracle_catches(Hook::Attribute, || put(slot, a, create(a, b)));
        moves(1, || none_into(slot, a));
        put(slot, a, create(a, b));
        oracle_catches(Hook::Store, || none_into(slot, a));
    });
}

unsafe extern "C" fn drop_one_field(value: *mut c_void) {
    bork_ref_drop(value.cast());
}

unsafe extern "C" fn trace_one_field(value: *mut c_void, sink: *mut c_void) {
    bork_trace_ref(sink, value.cast());
}

unsafe fn register_enum(owner: *mut c_void, field: *mut RefHandle) {
    bork_arena_register_glue(owner, field.cast(), GlueKind::Enum as u32, Some(drop_one_field), Some(trace_one_field));
}

#[test]
fn epoch_t5_t8_t9_payload_store_adoption_and_enum_registration() {
    collector_test(RC, || unsafe {
        let (a, b) = open();
        let c = dynamic();
        // T9: registering the enum makes the stored lease an edge, with no count change.
        let field = slot_in(a);
        field.write(create(a, b));
        let count = bork_arena_strong_count(b);
        moves(1, || register_enum(a, field));
        assert_eq!(bork_arena_strong_count(b), count);
        // T5
        moves(2, || put(field, a, create(a, c)));
        // T8: an in-flight handle adopted by a registered slot.
        let slot = slot_in(a);
        slot.write(create(a, b));
        let count = bork_arena_strong_count(b);
        checkpoint().unwrap();
        // The E2 test switch must not disable the epoch hook.
        tests_hooks::E2_DISABLED.set(true);
        moves(1, || bork_arena_register_ref_drop(a, slot));
        tests_hooks::E2_DISABLED.set(false);
        assert_eq!(bork_arena_strong_count(b), count);
        let third = slot_in(a);
        third.write(create(a, b));
        oracle_catches(Hook::Register, || bork_arena_register_ref_drop(a, third));
    });
}

#[test]
fn epoch_t6_t7_strong_and_hidden_roots() {
    collector_test(RC, || unsafe {
        let (a, b) = open();
        let c = dynamic();
        let count = bork_arena_strong_count(c);
        moves(2, || bork_arena_register_strong_root(a, c));
        assert_eq!(bork_arena_strong_count(c), count);
        moves(2, || bork_arena_root_strong_if_dynamic(b, a));
    });
}

#[test]
fn epoch_t11_t12_duplicate_edges_and_move_out() {
    collector_test(RC, || unsafe {
        let (a, b) = open();
        let (first, second) = (handle(a, b), handle(a, b));
        moves(1, || bork_ref_drop(first));
        oracle_catches(Hook::MoveDrop, || bork_ref_drop(second));
        let third = handle(a, b);
        let mut taken = RefHandle::none();
        let count = bork_arena_strong_count(b);
        moves(1, || bork_ref_move_out(&mut taken, third));
        assert_eq!(bork_arena_strong_count(b), count);
        bork_ref_drop_value(taken);
    });
}

/// The slot the callbacks of T13 clear: it belongs to a live dynamic arena, not to the arena being destroyed.
unsafe extern "C" fn drop_foreign_slot(value: *mut c_void) {
    // Silence H6 so that only H7 can report this change.
    epoch::DISABLED.set(Some(Hook::MoveDrop));
    bork_ref_drop(value.cast());
    epoch::DISABLED.set(None);
}

#[test]
fn epoch_t13_enum_and_opaque_callbacks_of_a_lexical_arena() {
    collector_test(RC, || unsafe {
        let (a, b) = open();
        for opaque in [true, false] {
            let slot = handle(a, b);
            let lexical = bork_arena_push();
            if opaque {
                register_drop_internal(lexical, slot.cast(), drop_foreign_slot);
            } else {
                bork_arena_register_glue(lexical, slot.cast(), GlueKind::Enum as u32, Some(drop_foreign_slot), Some(no_trace));
            }
            moves(1, || bork_arena_pop(lexical));
            assert!(alive(a) && alive(b));
        }
    });
}

#[test]
fn epoch_t14_t15_registering_a_growth_buffer_bumps_without_edge_changes() {
    collector_test(RC, || unsafe {
        let (a, _) = open();
        let header = bork_arena_alloc(a, 16, 8).cast::<BufHeader>();
        header.write(BufHeader { ptr: slot_in(a), cap: 1 });
        moves(1, || bork_arena_register_glue(a, header.cast(), GlueKind::BufRefs as u32, Some(bork_buf_drop_refs), None));
    });
}

#[test]
fn epoch_t16_activation() {
    collector_test(RC, || unsafe {
        let (a, b) = (dynamic(), dynamic());
        handle(a, b);
        assert_eq!(current_value(), 0);
        assert_eq!(stable_token(), None);
        assert!(!epoch_matches(None, None));
        let in_flight = create(b, a); // the backward lease opens the gate
        assert_eq!(current_value(), 1);
        let token = stable_token();
        assert!(token.is_some_and(|t| t.domain >= 1 && t.value == 1));
        assert!(epoch_matches(token, stable_token()));
        bork_ref_drop_value(in_flight);
        oracle_catches(Hook::Create, || {
            dynamic();
        });
    });
    collector_test(OFF, || unsafe {
        let (a, b) = (dynamic(), dynamic());
        handle(b, a);
        assert!(backward_seen());
        assert_eq!(current_value(), 0);
        assert_eq!(stable_token(), None);
    });
}

#[test]
fn epoch_t17_root_only_operations_leave_the_epoch_alone() {
    collector_test(RC, || unsafe {
        let (a, b) = open();
        let lexical = bork_arena_push();
        let held = create(lexical, b);
        moves(0, || {
            let clone = bork_ref_clone_same_owner(held);
            bork_ref_drop_value(clone);
            bork_ref_release_observation(bork_ref_observe(held));
            bork_arena_retain_strong(a);
            bork_arena_release_strong(a);
            bork_arena_retain_weak(a);
            assert!(bork_arena_weak_upgrade(a));
            bork_arena_release_strong(a);
            bork_arena_release_weak(a);
        });
        bork_ref_drop_value(held);
        // Scope exit with non-empty local slots and buffers, no explicit `tmp = None`, repeated as a loop body.
        let mut scope = lexical;
        moves(0, || {
            for _ in 0..3 {
                handle(scope, b);
                let header = bork_arena_alloc(scope, 16, 8).cast::<BufHeader>();
                let element = slot_in(scope);
                put(element, scope, create(scope, a));
                header.write(BufHeader { ptr: element, cap: 1 });
                bork_arena_register_glue(scope, header.cast(), GlueKind::BufRefs as u32, Some(bork_buf_drop_refs), None);
                scope = bork_arena_reset(scope);
            }
            bork_arena_pop(scope);
        });
        assert_eq!((bork_arena_strong_count(a), bork_arena_strong_count(b)), (1, 1));
    });
}

#[test]
fn epoch_t17_a_lexical_last_root_and_the_cascade_are_reported() {
    collector_test(RC, || unsafe {
        open();
        let lexical = bork_arena_push();
        let (outer, inner) = (dynamic(), dynamic());
        handle(outer, inner);
        bork_arena_release_strong(inner);
        handle(lexical, outer);
        bork_arena_release_strong(outer);
        checkpoint().unwrap();
        // Two destructions (H2) and the slot of `outer`, a member of D (H6); the lexical slot itself is not counted.
        moves(3, || bork_arena_pop(lexical));
        assert!(!alive(outer) && !alive(inner));
    });
}

#[test]
fn epoch_t18_domains_do_not_share_tokens() {
    let tokens = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    for _ in 0..2 {
        let tokens = tokens.clone();
        collector_test(RC, move || unsafe {
            open();
            tokens.lock().unwrap().push(stable_token().unwrap());
        });
    }
    let tokens = tokens.lock().unwrap();
    assert!(tokens[1].domain > tokens[0].domain);
    assert!(!epoch_matches(Some(tokens[0]), Some(tokens[1])));
}

const CHILD_ENV: &str = "BORK_EPOCH_CHILD";

#[test]
fn epoch_t18_child_body() {
    match std::env::var(CHILD_ENV).as_deref() {
        Ok("epoch") => collector_test(RC, || unsafe {
            open();
            epoch::set_value(u64::MAX);
            dynamic();
        }),
        Ok("domain") => {
            collector::exhaust_domain_ids();
            collector_test(RC, || {
                unsafe { dynamic() };
            });
        }
        _ => {}
    }
}

#[test]
fn epoch_t18_overflow_fails_stop() {
    for (case, message) in [("epoch", "graph epoch overflow"), ("domain", "domain ids are exhausted")] {
        let name = module_path!().split_once("::").unwrap().1.to_owned() + "::epoch_t18_child_body";
        let out = Command::new(std::env::current_exe().unwrap())
            .args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, case)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && stderr.contains(message), "{case}: {:?}\n{stderr}", out.status);
    }
}

#[test]
fn epoch_t19_random_mutations_never_keep_the_epoch() {
    collector_test(RC, || unsafe {
        open();
        const OWNERS: usize = 4;
        let arenas: Vec<_> = (0..OWNERS).map(|_| dynamic()).collect();
        // The model: what each of three registered slots per owner points at. It never reads the runtime.
        let mut slots = Vec::new();
        for owner in 0..OWNERS {
            for _ in 0..3 {
                let slot = slot_in(arenas[owner]);
                bork_arena_register_ref_drop(arenas[owner], slot);
                slots.push((owner, slot, None::<usize>));
            }
        }
        let edges = |slots: &[(usize, *mut RefHandle, Option<usize>)]| {
            let mut e: Vec<_> = slots.iter().filter_map(|s| s.2.map(|t| (s.0, t))).collect();
            e.sort_unstable();
            e
        };
        for seed in [1u64, 7, 99] {
            let mut rng = Rng(seed);
            for step in 0..300 {
                checkpoint().unwrap();
                let (value, before) = (current_value(), edges(&slots));
                let i = rng.below(slots.len());
                let (owner, slot, _) = slots[i];
                let target = (owner + 1 + rng.below(OWNERS - 1)) % OWNERS;
                let mut d_changed = false;
                match rng.below(5) {
                    0 => {
                        put(slot, arenas[owner], create(arenas[owner], arenas[target]));
                        slots[i].2 = Some(target);
                    }
                    1 => {
                        none_into(slot, arenas[owner]);
                        slots[i].2 = None;
                    }
                    2 => {
                        bork_ref_drop(slot);
                        slots[i].2 = None;
                    }
                    3 => bork_ref_drop_value(bork_ref_clone_same_owner(*slot)),
                    _ => {
                        bork_arena_release_strong(dynamic());
                        d_changed = true;
                    }
                }
                if d_changed || edges(&slots) != before {
                    assert_ne!(current_value(), value, "seed {seed} step {step}");
                }
                checkpoint().unwrap_or_else(|e| panic!("seed {seed} step {step}: {e}"));
            }
        }
    });
}

// ---- PR 2: telemetry -----------------------------------------------------------------------------------------------

const RC_TIMED: GcConfig = GcConfig { timing: true, ..RC };

/// The `bork gc epoch:` record as `key -> value`, parsed as the harness does.
fn report() -> HashMap<String, String> {
    let line = epoch::report_line("t");
    let body = line.strip_prefix("bork gc epoch: ").expect("prefix");
    body.split(' ').map(|kv| kv.split_once('=').unwrap()).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
}

fn num(key: &str) -> u64 {
    report()[key].parse().unwrap_or_else(|_| panic!("{key}={}", report()[key]))
}

const CAUSES: [&str; 7] = [
    "invalidations_create",
    "invalidations_destroy",
    "invalidations_attribute",
    "invalidations_register",
    "invalidations_store",
    "invalidations_move_drop",
    "invalidations_callback",
];

/// What `BORK_ARENA_STATS` does at construction; call it before the gate opens.
fn diagnose() {
    RUNTIME.with(|r| r.borrow_mut().count_work = true);
}

fn analyse() {
    assert_ne!(collector::force_collect(), -2);
}

/// (analyses that had a predecessor, analyses that started from the predecessor's topology)
fn compared() -> (u64, u64) {
    (num("comparable_analyses"), num("unchanged_analyses"))
}

#[test]
fn epoch_telemetry_counts_each_cause_once_and_the_sum_matches() {
    collector_test(RC, || unsafe {
        diagnose();
        assert_eq!(report()["epoch"], "none");
        assert_eq!((num("invalidations"), num("gate_activations")), (0, 0));
        open();
        assert_eq!(num("gate_activations"), 1);
        for (i, hook) in [Hook::Create, Hook::Destroy, Hook::Attribute, Hook::Register, Hook::Store, Hook::MoveDrop, Hook::Callback]
            .into_iter()
            .enumerate()
        {
            let before = num(CAUSES[i]);
            epoch::changed(hook);
            epoch::changed(hook);
            assert_eq!(num(CAUSES[i]), before + 2, "{hook:?}");
        }
        assert_eq!(CAUSES.iter().map(|c| num(c)).sum::<u64>(), num("invalidations"));
        assert_eq!(num("epoch"), num("invalidations") + 1);
        // Telemetry off (no stats, no timing): the epoch still moves, nothing is recorded.
    });
    collector_test(RC, || unsafe {
        open();
        dynamic();
        assert!(current_value() > 1);
        assert_eq!(CAUSES.iter().map(|c| num(c)).sum::<u64>(), 0);
        assert_eq!(report()["stable_ns"], "none");
        assert_eq!(report()["observed_ns"], "none");
    });
    collector_test(OFF, || unsafe {
        diagnose();
        let (a, b) = (dynamic(), dynamic());
        handle(b, a);
        assert_eq!(report()["epoch"], "none");
        assert_eq!((num("gate_activations"), num("invalidations")), (0, 0));
    });
}

#[test]
fn epoch_telemetry_unchanged_analyses() {
    collector_test(RC, || unsafe {
        diagnose();
        let (a, b) = open(); // `open` settles: analyses may already have run
        analyse();
        let (c0, u0) = compared();
        analyse();
        assert_eq!(compared(), (c0 + 1, u0 + 1), "identical token");
        let lexical = bork_arena_push();
        let held = create(lexical, b);
        for _ in 0..4 {
            bork_arena_retain_strong(a);
            bork_arena_release_strong(a);
        }
        analyse();
        assert_eq!(compared(), (c0 + 2, u0 + 2), "root-only operations");
        dynamic();
        analyse();
        assert_eq!(compared(), (c0 + 3, u0 + 2), "topology changed");
        // A token that could not be taken is no hit, and the older one is not reused as the predecessor.
        epoch::note_analysis(None);
        analyse();
        assert_eq!(compared(), (c0 + 3, u0 + 2));
        assert_eq!(num("missing_tokens"), 1);
        // Another domain's token is not comparable.
        epoch::note_analysis(Some(epoch::GraphEpochToken { domain: u64::MAX, value: current_value() }));
        let (c1, u1) = compared();
        analyse();
        assert_eq!(compared(), (c1, u1));
        bork_ref_drop_value(held);
        bork_arena_pop(lexical);
    });
}

#[test]
fn epoch_telemetry_skipped_and_deferred_polls_keep_the_previous_token() {
    collector_test(GcConfig { k: 3, work_threshold: u64::MAX, ..RC }, || unsafe {
        diagnose();
        let (a, b) = (dynamic(), dynamic());
        handle(a, b);
        handle(b, a);
        analyse();
        analyse();
        let (c0, u0) = compared();
        assert_eq!(collector::collect_once(collector::Entry::Poll), collector::Outcome::Skipped);
        bork_arena_release_strong(a); // a nonzero decrement: pending work
        assert_eq!(collector::collect_once(collector::Entry::Poll), collector::Outcome::Deferred);
        assert_eq!(compared(), (c0, u0));
        analyse();
        assert_eq!(compared(), (c0 + 1, u0 + 1));
    });
}

#[test]
fn epoch_telemetry_compares_against_the_token_taken_before_destruction() {
    collector_test(RC, || unsafe {
        diagnose();
        let (a, b) = open();
        analyse();
        handle(a, b);
        bork_arena_release_strong(b); // garbage cycle a <-> b
        analyse();
        assert!(!alive(a) && !alive(b));
        let (c0, u0) = compared();
        analyse();
        assert_eq!(compared(), (c0 + 1, u0), "the destroying analysis recorded the pre-destruction token");
    });
}

fn at(t: u64) {
    collector::TIMING_PROBE.with(|slot| slot.borrow_mut().as_mut().expect("probe").tick_ns = t);
}

fn clock_reads() -> usize {
    collector::TIMING_PROBE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let p = slot.as_mut().expect("probe");
        let n = p.events.iter().filter(|(name, _)| *name == "clock" || *name == "epoch_clock").count();
        p.events.clear();
        n
    })
}

fn times() -> (u64, u64) {
    (num("stable_ns"), num("observed_ns"))
}

#[test]
fn epoch_telemetry_stable_time_is_counted_once_between_collection_and_change() {
    collector_test(RC_TIMED, || unsafe {
        collector::TIMING_PROBE.with(|s| *s.borrow_mut() = Some(collector::TimingProbe::new(|_| 0)));
        let (a, b) = (dynamic(), dynamic());
        handle(b, a); // the gate opens at t=0
        assert_eq!(times(), (0, 0));
        at(5);
        analyse(); // opens the interval
        at(25);
        analyse(); // no change: the interval keeps its start
        at(60);
        clock_reads();
        dynamic(); // closes it
        assert_eq!(clock_reads(), 1);
        at(65);
        dynamic();
        assert_eq!(clock_reads(), 0, "a change with no open interval reads no clock");
        at(80);
        analyse();
        at(100);
        assert_eq!(times(), (75, 100));
        assert_eq!(times(), (75, 100), "reading twice does not move the state");

        // A destroying collection closes at its start and reopens at its end; its own H2 reads no clock.
        handle(a, b); // closes at t=100
        at(110);
        analyse(); // opens
        bork_arena_release_strong(a);
        bork_arena_release_strong(b); // garbage cycle a <-> b, topology unchanged
        at(120);
        clock_reads();
        analyse();
        assert!(!alive(a) && !alive(b));
        let epoch_reads = collector::TIMING_PROBE.with(|s| s.borrow().as_ref().unwrap().events.iter().filter(|e| e.0 == "epoch_clock").count());
        assert_eq!(epoch_reads, 0);
        at(130);
        assert_eq!(times(), (75 + 10 + 10, 130));
        collector::TIMING_PROBE.with(|s| s.borrow_mut().take());
    });
    // Domain reset: the next runtime starts from nothing.
    collector_test(RC, || {
        assert_eq!(report()["observed_ns"], "none");
        assert_eq!(num("gate_activations"), 0);
    });
}

#[test]
fn epoch_telemetry_state_stays_small() {
    println!("epoch telemetry bytes: diag={} token={}", epoch::DIAG_BYTES, std::mem::size_of::<epoch::GraphEpochToken>());
    assert!(epoch::DIAG_BYTES <= 256);
}
