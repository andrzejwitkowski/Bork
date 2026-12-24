//! #526: an assignment `slot = r` that converts an `ArenaRef` to an adaptive `Ref` runs clone, rehome, drop, store. The rehome repeats what the store does.
//! These tests compare the whole sequence of today with the one without the rehome. No production code depends on them yet; the proof is in
//! `docs/mir/data/526/m0/PROOF.md`.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::c_void;

use super::collector_tests::{flag, tracked_safepoint, RC, RC_HYBRID};
use super::gc_config::{with_config, GcConfig, GcMode};
use super::policy::CyclePolicy;
use super::policy_tests::{alive, dynamic, object, run, slot_in};
use super::*;
use crate::refs::*;

/// `t1` is the clone of a local, or what was moved out of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Sequence {
    Today,
    WithoutRehome,
}

/// What the generated code does with `t1`, which it owns: the new value of `slot` of `owner`.
pub(super) unsafe fn assign(how: Sequence, slot: *mut RefHandle, owner: *mut c_void, t1: RefHandle, adaptive: bool) {
    type Call = unsafe extern "C" fn(*mut RefHandle, *mut c_void, *const RefHandle);
    let (rehome, store): (Call, Call) = if adaptive { (bork_ref_rehome_adaptive_out, bork_ref_store_take_adaptive_ptr) } else { (bork_ref_rehome_out, bork_ref_store_take_ptr) };
    match how {
        Sequence::Today => {
            let mut t2 = RefHandle::none();
            rehome(&mut t2, owner, &t1);
            bork_ref_drop_value_ptr(&t1);
            store(slot, owner, &t2);
        }
        Sequence::WithoutRehome => store(slot, owner, &t1),
    }
}

/// The local the value comes from. Its handle was made for a lexical arena, so it is never `Arena` or `Borrow`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    /// The local is older than the target.
    Strong,
    /// The local is newer than the target.
    Weak,
    /// A weak one whose target is gone.
    Expired,
    None,
}

/// Who owns the slot, by its age against the target.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Owner {
    Older,
    Newer,
    /// The target itself.
    Same,
    LexicalOlder,
    LexicalNewer,
}

/// The value that is replaced.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Old {
    None,
    /// A handle on the same target: a self-assignment.
    Same,
    /// Something else holds its arena.
    Held,
    /// The last lease of its arena, which holds the target and the last lease of a third arena.
    Last,
}

#[derive(Clone, Copy, Debug)]
struct Case {
    source: Source,
    owner: Owner,
    old: Old,
    gate_open: bool,
    /// `t1` is moved out of the local and, unless the target owns the slot, is its only lease. Otherwise a clone.
    moved: bool,
}

thread_local! {
    /// What a drop of the old value sees: is the target alive, its strong count, is the owner alive, the kind in the slot.
    static SEEN: RefCell<Vec<(usize, bool, usize, bool, RefKind)>> = const { RefCell::new(Vec::new()) };
    static WATCH: std::cell::Cell<(*mut c_void, *mut c_void, *mut RefHandle)> = const { std::cell::Cell::new((std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())) };
}

extern "C" fn watch(value: *mut c_void) {
    let (target, owner, slot) = WATCH.get();
    if !slot.is_null() {
        let live = !target.is_null() && alive(target);
        SEEN.with(|s| s.borrow_mut().push((value.addr(), live, if live { unsafe { bork_arena_strong_count(target) } } else { 0 }, alive(owner), unsafe { (*slot).kind })));
    }
}

unsafe fn watched() -> *mut c_void {
    let a = dynamic();
    bork_arena_register_drop(a, a, Some(watch));
    a
}

/// An empty registered field of `owner`, as an object has it.
unsafe fn field(owner: *mut c_void) -> *mut RefHandle {
    let slot = slot_in(owner);
    bork_arena_register_ref_drop(owner, slot);
    slot
}

unsafe fn put(slot: *mut RefHandle, owner: *mut c_void, target: *mut c_void) {
    bork_ref_store_take_adaptive(slot, owner, bork_ref_create_adaptive(owner, target, object(target)));
}

/// Everything the runtime keeps, without addresses.
#[derive(Debug, PartialEq)]
struct State {
    slot: (RefKind, usize),
    seen: Vec<(usize, bool, usize, bool, RefKind)>,
    controls: Vec<(usize, ArenaState, usize, usize, InternalMax)>,
    d: BTreeSet<usize>,
    candidates: BTreeSet<usize>,
    gate: bool,
    last_edge: (usize, bool, usize),
    hint: (usize, bool, usize),
    pending: (u8, bool, Option<u64>),
    epoch_moved: bool,
    /// Changed arenas and those below their baseline; both mean nothing without a valid certificate.
    certificate: Option<(usize, usize)>,
}

unsafe fn state(slot: *mut RefHandle, epoch: u64) -> State {
    RUNTIME.with(|r| {
        let r = &mut *r.borrow_mut();
        let mut controls: Vec<_> = r.controls.iter().map(|(id, c)| (id.as_usize(), c.state, c.strong_count, c.weak_count, c.internal_max)).collect();
        controls.sort_unstable_by_key(|c| c.0);
        let set = |ids: Option<Vec<ArenaId>>| ids.unwrap_or_default().iter().map(|id| id.as_usize()).collect::<BTreeSet<_>>();
        State {
            slot: ((*slot).kind, (*slot).control.addr()),
            seen: SEEN.with(|s| s.borrow().clone()),
            controls,
            d: set(r.policy.membership().map(|d| d.ids().to_vec())),
            candidates: set(r.policy.candidates()),
            gate: r.backward_seen,
            last_edge: (r.last_edge.0, r.last_edge.1 == slot.addr(), r.last_edge.2),
            hint: (r.owner_hint.owner, r.owner_hint.slot == slot.addr(), r.owner_hint.target),
            pending: (flag(), r.policy.has_pending(), r.trigger.pending_since),
            epoch_moved: epoch::current_value() != epoch,
            certificate: r.policy.memo().map(|m| m.state()).and_then(|(cert, changed, below)| cert.is_ok_and(|t| t.is_current()).then_some((changed, below))),
        }
    })
}

/// The state after the assignment, after the next safepoint, and after the locals are gone and one more; the decrements counted for the pressure; whether the
/// assignment itself opened the gate.
unsafe fn play(case: Case, how: Sequence) -> ([State; 3], u64, bool) {
    if case.gate_open {
        let (a, b) = (dynamic(), dynamic());
        put(field(b), b, a);
        bork_arena_release_strong(a);
        tracked_safepoint();
        assert!(flag() == 0 || RUNTIME.with(|r| r.borrow().config.eager), "the buffer is empty before the assignment");
    }
    // Ages: local, owner, old value, target, third arena; the newer owners and locals after the target.
    let mut local = bork_arena_push();
    let mut owner = match case.owner {
        Owner::Older => dynamic(),
        Owner::LexicalOlder => local,
        _ => std::ptr::null_mut(),
    };
    let old = watched();
    let target = watched();
    let third = watched();
    match case.owner {
        Owner::Newer => owner = dynamic(),
        Owner::Same => owner = target,
        Owner::LexicalNewer => owner = bork_arena_push(),
        _ => {}
    }
    if matches!(case.source, Source::Weak | Source::Expired) {
        local = bork_arena_push();
    }
    let slot = field(owner);
    match case.old {
        Old::None => {}
        Old::Same => put(slot, owner, target),
        Old::Held => put(slot, owner, old),
        Old::Last => {
            for held in [target, third] {
                put(field(old), old, held);
            }
            put(slot, owner, old);
            bork_arena_release_strong(old);
            bork_arena_release_strong(third);
        }
    }
    let mut r = match case.source {
        Source::None => RefHandle::none(),
        _ => bork_ref_create(local, target, object(target)),
    };
    let kind = r.kind;
    assert_eq!(kind, match case.source { Source::Strong => RefKind::Strong, Source::None => RefKind::None, _ => RefKind::Weak });
    // The creator's lease goes, unless it is all that keeps the target.
    let only_local = case.source == Source::Expired || case.moved && case.source == Source::Strong && case.owner != Owner::Same;
    if only_local {
        bork_arena_release_strong(target);
    }
    if flag() != 0 {
        tracked_safepoint();
    }
    WATCH.set((if case.source == Source::Expired { std::ptr::null_mut() } else { target }, owner, slot));
    let (epoch, (before, gate)) = (epoch::current_value(), RUNTIME.with(|r| (r.borrow().trigger.decrements, r.borrow().backward_seen)));
    let t1 = if case.moved { bork_ref_move(&mut r) } else { bork_ref_clone_same_owner(r) };
    assign(how, slot, owner, t1, true);
    let decrements = RUNTIME.with(|r| r.borrow().trigger.decrements) - before;
    let first = state(slot, epoch);
    tracked_safepoint();
    let second = state(slot, epoch);
    bork_ref_drop(&mut r);
    if !only_local && case.owner != Owner::Same {
        bork_arena_release_strong(target);
    }
    tracked_safepoint();
    let opened = first.gate && !gate;
    ([first, second, state(slot, epoch)], decrements, opened)
}

fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    for source in [Source::Strong, Source::Weak, Source::Expired, Source::None] {
        for owner in [Owner::Older, Owner::Newer, Owner::Same, Owner::LexicalOlder, Owner::LexicalNewer] {
            for old in [Old::None, Old::Same, Old::Held, Old::Last] {
                for (gate_open, moved) in [(false, false), (false, true), (true, false), (true, true)] {
                    // An owner that is gone cannot be assigned to, and a target that is gone cannot be the old value.
                    if source != Source::Expired || owner != Owner::Same && !matches!(old, Old::Same | Old::Last) {
                        all.push(Case { source, owner, old, gate_open, moved });
                    }
                }
            }
        }
    }
    all
}

const TRACING: GcConfig = GcConfig::with_mode(GcMode::Tracing, false);

const fn eager(cfg: GcConfig) -> GcConfig {
    GcConfig { eager: true, ..cfg }
}

const fn at(cfg: GcConfig, k: u64, work_threshold: u64) -> GcConfig {
    GcConfig { k, work_threshold, ..cfg }
}

/// Every source of a lexical owner, owner of the slot and old value, before and after the gate: the runtime is in the same state after the assignment, after the
/// next safepoint, and after the locals are gone. One event that nobody needs is missing.
#[test]
fn a_conversion_store_needs_no_rehome() {
    let configs = [("off", GcConfig::OFF), ("tracing", TRACING), ("rc", RC), ("rc-hybrid", RC_HYBRID), ("tracing eager", eager(TRACING)), ("rc eager", eager(RC)), ("rc-hybrid eager", eager(RC_HYBRID))];
    let _lock = super::collector_tests::lock();
    for (label, cfg) in configs {
        let (mut fewer, mut opened, mut died) = (0, 0, 0);
        for case in cases() {
            let go = |how| run(move || with_config(cfg, || unsafe { play(case, how) }));
            let ((today, more, opens), (mut new, less, opens_too)) = (go(Sequence::Today), go(Sequence::WithoutRehome));
            assert_eq!(opens, opens_too, "{label} {case:?}: the gate");
            // While the old value goes, `t1` stands in for `t2`: the target has as many leases as today if both are counted. Otherwise it has one more or less,
            // which only glue could see, and that reads no count. The target is as alive as today.
            let (local, slot) = (i64::from(case.source == Source::Strong), i64::from(matches!(case.source, Source::Strong | Source::Weak) && case.owner != Owner::Same));
            for state in &mut new {
                for seen in &mut state.seen {
                    seen.2 = seen.2.checked_add_signed((slot - local) as isize).unwrap();
                }
            }
            for (i, (a, b)) in std::iter::zip(&today, &new).enumerate() {
                assert_eq!(a, b, "{label} {case:?}, state {i}");
            }
            // One event less, and only where the slot got a counted lease of a live target after the gate.
            let expected = u64::from(slot == 1 && today[0].gate && cfg.mode != GcMode::Off);
            assert_eq!(more - less, expected, "{label} {case:?}: decrements {more} and {less}");
            fewer += expected;
            opened += u64::from(opens);
            died += u64::from(!today[0].seen.is_empty());
        }
        eprintln!("{label}: {} cases, {fewer} with one event less, {opened} that opened the gate, {died} in which arenas died", cases().len());
        assert!(opened > 0 && died > 0);
    }
}

/// A loop of assignments that leaves a dead cycle behind now and then, under the thresholds people use. The cycles go in the order in which they died, none is
/// older than K safepoints when it goes, and nothing is left. How much later the pressure comes is printed: today it counts one more event per assignment.
#[test]
fn a_long_loop_under_the_usual_thresholds() {
    const ROUNDS: usize = 30_000;
    let _lock = super::collector_tests::lock();
    for (label, cfg) in [("rc", RC), ("rc-hybrid", RC_HYBRID), ("tracing", TRACING)] {
        for (k, work_threshold) in [(1, 0), (256, 64), (4096, 16384)] {
            let go = |how| {
                run(move || {
                    with_config(at(cfg, k, work_threshold), || unsafe {
                        let (local, holder) = (bork_arena_push(), dynamic());
                        let (a, b, slot) = (dynamic(), dynamic(), field(holder));
                        let sources = [a, b].map(|t| bork_ref_create(local, t, object(t)));
                        put(field(holder), holder, a);
                        put(field(b), b, a); // the gate
                        let (mut dead, mut ages) = (std::collections::VecDeque::new(), Vec::new());
                        for round in 0..ROUNDS {
                            assign(how, slot, holder, bork_ref_clone_same_owner(sources[round % 2]), true);
                            if round % 97 == 0 {
                                let (x, y) = (dynamic(), dynamic());
                                put(field(x), x, y);
                                put(field(y), y, x);
                                bork_arena_release_strong(x);
                                bork_arena_release_strong(y);
                                dead.push_back((round, x));
                            }
                            tracked_safepoint();
                            while dead.front().is_some_and(|&(_, x)| !alive(x)) {
                                ages.push(round - dead.pop_front().unwrap().0);
                            }
                            assert!(dead.iter().all(|&(_, x)| alive(x)), "a younger cycle went first");
                        }
                        collector::force_collect();
                        assert!(dead.iter().all(|&(_, x)| !alive(x)), "garbage after a forced collection");
                        let stats = collector::stats();
                        (ages, stats.cause_pressure, stats.cause_active, stats.collections)
                    })
                })
            };
            let ((today, pressure, progress, runs), (new, pressure_new, progress_new, runs_new)) = (go(Sequence::Today), go(Sequence::WithoutRehome));
            let mean = |ages: &[usize]| ages.iter().sum::<usize>() as f64 / ages.len() as f64;
            eprintln!(
                "loop {label} {k}/{work_threshold}: rounds until a cycle goes, mean and most {:.1}, {} -> {:.1}, {}; pressure {pressure} -> {pressure_new}, progress {progress} -> {progress_new}, analyses {runs} -> {runs_new}",
                mean(&today), today.iter().max().unwrap(), mean(&new), new.iter().max().unwrap()
            );
            assert!([&today, &new].iter().all(|ages| ages.iter().all(|&age| age as u64 <= k)), "{label} {k}/{work_threshold}: older than K");
            assert!(work_threshold > 0 || today == new);
        }
    }
}

/// Why the source must be a local of a lexical arena. A field may point into its own arena; such a handle holds no lease (`Arena`). Today the drop of `t2`
/// reports the target and starts a generation. Without the rehome nothing is reported. Nothing is lost, the target only gained a lease. With WORK = 0 every
/// generation goes at the next safepoint, whatever K is. With WORK > 0 what dies next waits for K safepoints from its own event, not from this one: a shift
/// that does not come from the pressure.
#[test]
fn a_handle_without_a_lease_would_start_its_generation_later() {
    let freed_after = |how: Sequence, k: u64, work_threshold: u64| {
        run(move || {
            with_config(at(RC, k, work_threshold), || unsafe {
                let (x, holder) = (dynamic(), dynamic());
                let slot = field(holder);
                put(field(holder), holder, x); // the gate
                while flag() != 0 {
                    tracked_safepoint();
                }
                assign(how, slot, holder, RefHandle { control: x, object: object(x), kind: RefKind::Arena }, true);
                tracked_safepoint();
                let (a, b) = (dynamic(), dynamic());
                put(field(a), a, b);
                put(field(b), b, a);
                bork_arena_release_strong(a);
                bork_arena_release_strong(b);
                (1..100).find(|_| {
                    tracked_safepoint();
                    !alive(a)
                })
            })
        })
    };
    let _lock = super::collector_tests::lock();
    for (k, work_threshold, today, new) in [(1, 0, 1, 1), (5, 0, 1, 1), (1, 1000, 1, 1), (5, 1000, 4, 5)] {
        assert_eq!((freed_after(Sequence::Today, k, work_threshold), freed_after(Sequence::WithoutRehome, k, work_threshold)), (Some(today), Some(new)), "{k}/{work_threshold}");
    }
}

/// Why the plain class stays as it is. A moved local with the last lease goes into a slot of a newer owner, which holds no lease (`Weak`). Today the target
/// dies before the store, which finds nothing and leaves `None`. Without the rehome the slot gets a `Weak` handle, the target dies after it, and its control stays.
#[test]
fn the_plain_class_is_not_equivalent() {
    let left = |how: Sequence| {
        run(move || {
            with_config(GcConfig::OFF, || unsafe {
                let local = bork_arena_push();
                let (target, owner) = (dynamic(), dynamic());
                let slot = field(owner);
                let t1 = bork_ref_create(local, target, object(target));
                bork_arena_release_strong(target);
                assign(how, slot, owner, t1, false);
                assert!(!alive(target) && bork_ref_is_none(*slot), "the program sees no difference here");
                ((*slot).kind, RUNTIME.with(|r| r.borrow().controls.contains_key(&id_from_token(target))))
            })
        })
    };
    assert_eq!(left(Sequence::Today), (RefKind::None, false));
    assert_eq!(left(Sequence::WithoutRehome), (RefKind::Weak, true));
}
