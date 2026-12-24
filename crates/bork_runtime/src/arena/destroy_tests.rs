//! `destroy_set` (#437). Graphs are built through the real ABI; the garbage set of each test is known by construction
//! (never read back from the production analysis, except in the one chaining test, which compares it with that known set).
//! Failures that abort run in a child process (the pattern of `tests/lease_audit.rs`).

use std::cell::RefCell;
use std::ffi::c_void;
use std::process::Command;

use super::destroy_set::*;
use super::policy::analyze_now;
use super::*;
use crate::refs::*;

const CHILD_ENV: &str = "BORK_DESTROY_SET_CHILD";

fn run(test: impl FnOnce() + Send + 'static) {
    if let Err(panic) = std::thread::spawn(test).join() {
        std::panic::resume_unwind(panic);
    }
}

type Hook = Box<dyn FnMut(usize)>;

thread_local! {
    /// Arena ids (`as_usize`) in the order their logging drop ran.
    static LOG: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    /// Hooks run inside `extern "C"` drops, where a panic would abort the whole test binary: they record instead.
    static PROBLEMS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn problem(msg: String) {
    PROBLEMS.with(|p| p.borrow_mut().push(msg));
}

fn assert_no_problems() {
    PROBLEMS.with(|p| assert!(p.borrow().is_empty(), "{:?}", p.borrow()));
}

extern "C" fn log_drop(value: *mut c_void) {
    let id = value.addr();
    LOG.with(|l| l.borrow_mut().push(id));
    if let Some(mut hook) = HOOK.with(|h| h.borrow_mut().take()) {
        hook(id);
        HOOK.with(|h| *h.borrow_mut() = Some(hook));
    }
}

fn set_hook(hook: impl FnMut(usize) + 'static) {
    HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
}

pub(super) fn log() -> Vec<usize> {
    LOG.with(|l| l.borrow().clone())
}

/// Forces `weak_count` of `id` (pin-overflow regression).
fn set_weak_count_for_test(id: ArenaId, n: usize) {
    with_control_mut(id.token(), |c| c.weak_count = n);
}

const SLOT: usize = std::mem::size_of::<RefHandle>();

unsafe fn plain() -> *mut c_void {
    bork_arena_create_dynamic(std::ptr::null_mut(), 0)
}

/// A dynamic arena whose registered drop logs its id. Registered first, so it runs last among the arena's drops.
unsafe fn node() -> *mut c_void {
    let a = plain();
    bork_arena_register_drop(a, a, Some(log_drop));
    a
}

unsafe fn object(arena: *mut c_void) -> *mut c_void {
    bork_arena_alloc(arena, 8, 8)
}

/// A counted adaptive handle `from -> to` in a slot of `from`, registered so the registry traces it.
unsafe fn handle_edge(from: *mut c_void, to: *mut c_void) {
    let slot = bork_arena_alloc(from, SLOT, 8).cast::<RefHandle>();
    std::ptr::write_bytes(slot.cast::<u8>(), 0, SLOT);
    bork_ref_store_take_adaptive(slot, from, bork_ref_create_adaptive(from, to, object(to)));
    bork_arena_register_ref_drop(from, slot);
}

/// `n >= 2` logging nodes, each holding the next (the last holds a Back handle to the first). Held by nothing else.
pub(super) unsafe fn ring(n: usize) -> Vec<*mut c_void> {
    let nodes: Vec<_> = (0..n).map(|_| node()).collect();
    for i in 0..n {
        handle_edge(nodes[i], nodes[(i + 1) % n]);
    }
    for &a in &nodes {
        bork_arena_release_strong(a); // the creator count; the predecessor's handle keeps the node
    }
    nodes
}

/// A logging arena owned only by `owner` through a hidden root (forward: it is newer).
unsafe fn owned_by(owner: *mut c_void) -> *mut c_void {
    let x = node();
    bork_arena_register_strong_root(owner, x);
    x
}

fn ids(nodes: &[*mut c_void]) -> Vec<ArenaId> {
    nodes.iter().map(|&n| id_from_token(n)).collect()
}

fn state(id: ArenaId) -> Option<ArenaState> {
    RUNTIME.with(|r| r.borrow().controls.get(&id).map(|c| c.state))
}

fn present(id: ArenaId) -> bool {
    state(id).is_some()
}

type Fingerprint = (Vec<(usize, usize, usize, ArenaState, ArenaMode, usize)>, bool, Vec<usize>, usize, Vec<usize>);

/// Everything a rejected call must leave alone: counts, state, mode, registry sizes, `backward_seen`, policy membership,
/// pin store and ledger cardinality.
fn fingerprint_ext() -> Fingerprint {
    RUNTIME.with(|r| {
        let r = r.borrow();
        let mut controls: Vec<_> = r.controls.iter().map(|(id, c)| (id.as_usize(), c.strong_count, c.weak_count, c.state, c.mode, c.drops().len())).collect();
        controls.sort_by_key(|x| x.0);
        let mut members: Vec<usize> = r.policy.membership().map(|m| m.ids().iter().map(|i| i.as_usize()).collect()).unwrap_or_default();
        members.sort_unstable();
        #[cfg(feature = "debug-runtime")]
        let (pins, card) = (debug::ledger::pins_outstanding(), controls.iter().map(|c| debug::ledger::cardinality(c.0)).collect());
        #[cfg(not(feature = "debug-runtime"))]
        let (pins, card) = (0, Vec::new());
        (controls, r.backward_seen, members, pins, card)
    })
}

#[test]
fn d1_all_drops_before_any_recycle_exactly_once() {
    run(|| unsafe {
        let nodes = ring(4);
        let members = ids(&nodes);
        let m = members.clone();
        set_hook(move |_| {
            let seen = LOG.with(|l| l.borrow().clone());
            for &id in &m {
                let Some((st, payload, weak)) = RUNTIME.with(|r| r.borrow().controls.get(&id).map(|c| (c.state, c.payload.is_some(), c.weak_count))) else {
                    return problem(format!("control of {} vanished during drops", id.as_usize()));
                };
                if st != ArenaState::Destroying || !payload || weak < 1 {
                    problem(format!("member {} during drops: {st:?} payload={payload} weak={weak}", id.as_usize()));
                }
                // I6: a Destroying arena rejects upgrade although its cycle still counts it (never retain here: it panics).
                if !seen.contains(&id.as_usize()) && weak_upgrade_internal(id.token()) {
                    problem(format!("member {} accepted an upgrade while Destroying", id.as_usize()));
                }
            }
        });
        assert_eq!(destroy_set(&members), Ok(()));
        assert_no_problems();
        let mut dropped = log();
        dropped.sort_unstable();
        let mut expected: Vec<usize> = members.iter().map(|i| i.as_usize()).collect();
        expected.sort_unstable();
        assert_eq!(dropped, expected, "each drop exactly once");
        assert!(members.iter().all(|&i| !present(i)), "controls freed after the unpin");
        assert!(!IN_DESTRUCTION.get());
    });
}

#[test]
fn internal_releases_only_decrement_two_cycle_and_ring() {
    for n in [2, 5] {
        run(move || unsafe {
            let nodes = ring(n);
            let members = ids(&nodes);
            assert_eq!(destroy_set(&members), Ok(()));
            assert_eq!(log().len(), n);
            assert!(PENDING.with(|q| q.borrow().is_empty()));
            assert!(members.iter().all(|&i| !present(i)));
        });
    }
}

#[test]
fn external_cascade_deferred_to_phase5() {
    run(|| unsafe {
        let nodes = ring(3);
        let members = ids(&nodes);
        let x = owned_by(nodes[0]);
        let (xid, m) = (id_from_token(x).as_usize(), members.clone());
        set_hook(move |current| {
            if current == xid && m.iter().any(|&i| present(i)) {
                problem("an external drop ran before every member was Dead and unpinned".into());
            }
        });
        assert_eq!(destroy_set(&members), Ok(()));
        assert_no_problems();
        let order = log();
        assert_eq!(order.len(), 4);
        assert_eq!(*order.last().unwrap(), xid, "the external arena's drops run last, in phase 5");
        assert!(!present(id_from_token(x)));
    });
}

#[test]
fn surviving_external_arena_decremented_by_g_edges_only() {
    run(|| unsafe {
        let nodes = ring(3);
        let members = ids(&nodes);
        let x = owned_by(nodes[0]);
        bork_arena_retain_strong(x); // an external lease
        let xid = id_from_token(x);
        assert_eq!(RUNTIME.with(|r| r.borrow().controls[&xid].strong_count), 2);
        assert_eq!(destroy_set(&members), Ok(()));
        assert_eq!(state(xid), Some(ArenaState::Alive));
        assert_eq!(RUNTIME.with(|r| r.borrow().controls[&xid].strong_count), 1, "the root's count went, the external one stays");
        assert!(!log().contains(&xid.as_usize()));
        bork_arena_release_strong(x);
        assert!(!present(xid));
    });
}

#[test]
fn surviving_weak_observes_none() {
    run(|| unsafe {
        let nodes = ring(3);
        let members = ids(&nodes);
        let y = plain(); // newer than the members, outside G
        let mut weak = bork_ref_create(y, nodes[0], object(nodes[0]));
        assert_eq!(weak.kind, RefKind::Weak);
        assert_eq!(weak_count_of(nodes[0]), 1);
        assert_eq!(destroy_set(&members), Ok(()));
        assert_eq!(state(members[0]), Some(ArenaState::Dead), "the control outlives the payload while a Weak exists");
        assert_eq!(weak_count_of(nodes[0]), 1, "back to the semantic count after the unpin");
        assert!(!weak_upgrade_internal(nodes[0]));
        let observed = bork_ref_observe(weak);
        assert!(observed.object.is_null());
        assert_eq!(observed, std::mem::zeroed::<RefObservation>(), "both fields null, i.e. RefObservation::none()");
        assert!(!present(members[1]) && !present(members[2]));
        bork_ref_drop(&mut weak);
        assert!(!present(members[0]), "freed only after the Weak is released");
        bork_arena_release_strong(y);
    });
}

#[test]
fn multiple_pins_balanced() {
    run(|| unsafe {
        let nodes = ring(3);
        let members = ids(&nodes);
        let y = plain();
        let mut weaks: Vec<RefHandle> = (0..3).map(|_| bork_ref_create(y, nodes[0], object(nodes[0]))).collect();
        let mut other = bork_ref_create(y, nodes[2], object(nodes[2]));
        assert_eq!(destroy_set(&members), Ok(()));
        assert_eq!(weak_count_of(nodes[0]), 3);
        assert_eq!(weak_count_of(nodes[2]), 1);
        #[cfg(feature = "debug-runtime")]
        assert_eq!(debug::ledger::pins_outstanding(), 0);
        for w in &mut weaks {
            assert!(present(members[0]));
            bork_ref_drop(w);
        }
        assert!(!present(members[0]));
        assert!(present(members[2]));
        bork_ref_drop(&mut other);
        assert!(!present(members[2]));
        bork_arena_release_strong(y);
    });
}

struct Forged(ArenaId);

impl Drop for Forged {
    fn drop(&mut self) {
        RUNTIME.with(|r| r.borrow_mut().controls.remove(&self.0));
    }
}

#[test]
fn rejections_leave_no_trace() {
    run(|| unsafe {
        let live = plain();
        let lexical = bork_arena_push();
        let scoped = bork_arena_create_dynamic(lexical, 1);
        let dying = plain();
        let holder = plain(); // newer than `dying`, so its plain Ref is a Weak
        let mut weak = bork_ref_create(holder, dying, object(dying));
        bork_arena_release_strong(dying); // Dead, its control survives on the Weak
        let freed = plain();
        bork_arena_release_strong(freed); // destroyed and freed
        let (live_id, scoped_id, dying_id, freed_id) = (id_from_token(live), id_from_token(scoped), id_from_token(dying), id_from_token(freed));
        assert_eq!(state(dying_id), Some(ArenaState::Dead));
        assert!(!present(freed_id));
        let root = ArenaId::new(1);
        let unknown = ArenaId::new(usize::MAX / 2);
        let lex = id_from_token(lexical);
        let cases: Vec<(Vec<ArenaId>, DestroySetError)> = vec![
            (vec![lex], DestroySetError::NotDynamicFree(lex.as_usize())),
            (vec![root], DestroySetError::NotDynamicFree(1)),
            (vec![scoped_id], DestroySetError::NotDynamicFree(scoped_id.as_usize())),
            (vec![unknown], DestroySetError::Unknown(unknown.as_usize())),
            (vec![freed_id], DestroySetError::Unknown(freed_id.as_usize())),
            (vec![dying_id], DestroySetError::NotAlive(dying_id.as_usize())),
            (vec![live_id, live_id], DestroySetError::Duplicate(live_id.as_usize())),
            (vec![unknown, live_id, live_id], DestroySetError::Unknown(unknown.as_usize())),
            (vec![live_id, unknown, unknown], DestroySetError::Unknown(unknown.as_usize())),
        ];
        let before = fingerprint_ext();
        for (set, expected) in cases {
            assert_eq!(destroy_set(&set), Err(expected.clone()), "{set:?}");
            assert_eq!(fingerprint_ext(), before, "{expected:?} must leave no trace");
            assert!(!IN_DESTRUCTION.get());
        }
        // A repeated attempt on a set that was destroyed.
        let nodes = ring(2);
        let members = ids(&nodes);
        assert_eq!(destroy_set(&members), Ok(()));
        assert_eq!(destroy_set(&members), Err(DestroySetError::Unknown(members[0].as_usize())));
        bork_ref_drop(&mut weak);
        bork_arena_release_strong(holder);
        bork_arena_release_strong(live);
        bork_arena_release_strong(scoped);
        bork_arena_pop(lexical);
    });
}

#[test]
fn empty_set_is_noop() {
    run(|| unsafe {
        let a = plain();
        let before = fingerprint_ext();
        assert_eq!(destroy_set(&[]), Ok(()));
        assert!(!IN_DESTRUCTION.get());
        assert_eq!(fingerprint_ext(), before);
        bork_arena_release_strong(a);
    });
}

#[test]
fn validate_has_scoped_children_on_forged_control() {
    run(|| {
        // Not reachable through the ABI (only Lexical parents take scoped children), so the state is forged by hand.
        let id = RUNTIME.with(|r| r.borrow_mut().next_id());
        RUNTIME.with(|r| {
            r.borrow_mut().controls.insert(
                id,
                ArenaControl {
                    arena_id: id,
                    parent: Some(ArenaId::new(1)),
                    depth: 1,
                    strong_count: 1,
                    weak_count: 0,
                    live_scoped_children: 1,
                    payload: None,
                    state: ArenaState::Alive,
                    mode: ArenaMode::DynamicFree,
                    awaiting_children: false,
                    internal_max: InternalMax::ZERO,
                },
            );
        });
        let _forged = Forged(id);
        assert_eq!(destroy_set(&[id]), Err(DestroySetError::HasScopedChildren(id.as_usize())));
    });
}

#[test]
fn collect_inside_drop_hook_is_in_destruction() {
    run(|| unsafe {
        let nodes = ring(2);
        let members = ids(&nodes);
        set_hook(|_| {
            if analyze_now().map(|_| ()) != Err(policy::PolicyError::InDestruction) {
                problem("collect did not report InDestruction during destruction".into());
            }
        });
        assert_eq!(destroy_set(&members), Ok(()));
        assert_no_problems();
        assert_eq!(log().len(), 2);
    });
}

#[test]
fn stable_boundaries_after_commit() {
    run(|| unsafe {
        let nodes = ring(3);
        let members = ids(&nodes);
        let x = owned_by(nodes[0]);
        let xid = id_from_token(x);
        assert_eq!(destroy_set(&members), Ok(()));
        assert!(!IN_DESTRUCTION.get());
        assert!(members.iter().all(|&i| !present(i)) && !present(xid));
        #[cfg(feature = "debug-runtime")]
        {
            verify_live_leases();
            assert_eq!(debug::ledger::pins_outstanding(), 0);
            for i in members.iter().chain([&xid]) {
                assert_eq!(debug::ledger::cardinality(i.as_usize()), 0, "no ledger entry for a destroyed id");
            }
        }
        let after = analyze_now().expect("consistent");
        assert!(after.garbage.is_empty());
        let in_d: Vec<ArenaId> = RUNTIME.with(|r| r.borrow().policy.membership().unwrap().ids().to_vec());
        assert!(members.iter().all(|i| !in_d.contains(i)));
        let a = plain(); // ordinary RC keeps working
        let aid = id_from_token(a);
        bork_arena_release_strong(a);
        assert!(!present(aid));
    });
}

#[test]
fn chain_collect_then_destroy_set() {
    run(|| unsafe {
        let nodes = ring(4);
        let keep = plain(); // a live bystander
        let mut garbage = analyze_now().expect("consistent").garbage;
        garbage.sort_by_key(|i| i.as_usize());
        let mut expected = ids(&nodes);
        expected.sort_by_key(|i| i.as_usize());
        assert_eq!(garbage, expected, "the unrooted ring, and only it, is garbage");
        assert_eq!(destroy_set(&garbage), Ok(()));
        assert_eq!(log().len(), 4);
        assert_eq!(state(id_from_token(keep)), Some(ArenaState::Alive));
        bork_arena_release_strong(keep);
    });
}

/// Chain depths of `policy_tests.rs`, which already pay the per-arena pool/page cost at these sizes.
const CHAIN_N: usize = if cfg!(feature = "debug-runtime") { 5_000 } else { 20_000 };

#[test]
fn deep_graph_small_stack() {
    let worker = std::thread::Builder::new().stack_size(128 * 1024).spawn(|| unsafe {
        let nodes = ring(CHAIN_N);
        let members = ids(&nodes);
        // A chain of external arenas hanging off the last member: x0 <- last, x(j+1) <- xj.
        let mut tail = nodes[CHAIN_N - 1];
        let mut externals = Vec::with_capacity(CHAIN_N);
        for _ in 0..CHAIN_N {
            let x = owned_by(tail);
            externals.push(id_from_token(x));
            tail = x;
        }
        assert_eq!(destroy_set(&members), Ok(()));
        assert_eq!(log().len(), 2 * CHAIN_N);
        assert!(members.iter().chain(&externals).all(|&i| !present(i)));
    });
    worker.unwrap().join().unwrap();
}

// ---- failures that abort: child processes ------------------------------------------------------------------------

fn child(case: &str, audit: bool) -> std::process::Output {
    let name = module_path!().split_once("::").unwrap().1.to_owned() + "::child_body";
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"]).env(CHILD_ENV, case);
    // Never inherit: `audit_enabled()` is cached, so the result must not depend on the parent's environment.
    if audit {
        command.env("BORK_LEASE_AUDIT", "1");
    } else {
        command.env_remove("BORK_LEASE_AUDIT");
    }
    command.output().unwrap()
}

/// Unix: exactly SIGABRT. Elsewhere `abort()` has no signal, so any unsuccessful exit counts.
fn assert_abnormal_exit(status: std::process::ExitStatus, what: &str, stderr: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(6), "{what} must die by SIGABRT: {status:?}\n{stderr}");
    }
    #[cfg(not(unix))]
    assert!(!status.success(), "{what} must abort: {status:?}\n{stderr}");
}

fn assert_aborts(case: &str, audit: bool, marker: Option<&str>) -> String {
    let out = child(case, audit);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_abnormal_exit(out.status, case, &stderr);
    if let Some(marker) = marker {
        assert!(stderr.contains(marker), "{case}: missing {marker:?} in\n{stderr}");
    }
    stderr
}

#[cfg(feature = "debug-runtime")]
static TARGET: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "debug-runtime")]
static OWNER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A raw release of a count the ledger never recorded (a bystander holds only its creator count, which a raw release
/// does match, so release it once before: the second one is unmatched).
#[cfg(feature = "debug-runtime")]
extern "C" fn release_raw_unowned(value: *mut c_void) {
    debug::ledger::release_raw(value.addr());
    debug::ledger::release_raw(value.addr());
}

/// A handle drop that is bound to no slot and matches no in-flight lease.
#[cfg(feature = "debug-runtime")]
extern "C" fn release_handle_unbound(value: *mut c_void) {
    debug::ledger::release_handle(None, value.addr());
}

/// A lease owned by a member whose own drops already ran: invisible to the per-owner TE+ checks of `run_drops`.
#[cfg(feature = "debug-runtime")]
extern "C" fn acquire_lease_for_earlier_member(value: *mut c_void) {
    use std::sync::atomic::Ordering::SeqCst;
    debug::ledger::forge(debug::ledger::Kind::Root, Some(OWNER.load(SeqCst)), value.addr());
}

#[test]
fn child_body() {
    let Ok(case) = std::env::var(CHILD_ENV) else { return };
    unsafe {
        match case.as_str() {
            "reentrant_valid" | "reentrant_unknown" => {
                let nodes = ring(2);
                let live = id_from_token(plain());
                let target = if case == "reentrant_valid" { live } else { ArenaId::new(usize::MAX / 2) };
                set_hook(move |_| {
                    let _ = destroy_set(&[target]);
                });
                let _ = destroy_set(&ids(&nodes));
            }
            "reentrant_empty" => {
                let nodes = ring(2);
                set_hook(|_| {
                    let _ = destroy_set(&[]);
                });
                let _ = destroy_set(&ids(&nodes));
            }
            "borrowed_empty" => {
                RUNTIME.with(|r| {
                    let _borrow = r.borrow_mut();
                    let _ = destroy_set(&[]);
                });
            }
            "unclosed" => {
                let a = plain(); // still holds its creator count
                let _ = destroy_set(&[id_from_token(a)]);
            }
            "drop_panics" => {
                extern "C" fn boom(_: *mut c_void) {
                    panic!("drop panics");
                }
                let nodes = ring(2);
                bork_arena_register_drop(nodes[0], nodes[0], Some(boom));
                let _ = destroy_set(&ids(&nodes));
            }
            "pin_overflow" => {
                let a = plain();
                set_weak_count_for_test(id_from_token(a), usize::MAX);
                let _ = destroy_set(&[id_from_token(a)]);
            }
            #[cfg(feature = "debug-runtime")]
            "unmatched_raw" | "unmatched_handle" | "late_owned_lease" => {
                let nodes = ring(2);
                let bystander = plain(); // still holds its creator count
                TARGET.store(bystander.addr(), std::sync::atomic::Ordering::SeqCst);
                OWNER.store(nodes[0].addr(), std::sync::atomic::Ordering::SeqCst);
                let drop_fn = match case.as_str() {
                    "unmatched_raw" => release_raw_unowned,
                    "unmatched_handle" => release_handle_unbound,
                    _ => acquire_lease_for_earlier_member,
                };
                // The ring's drops run in registration order of the members; the hook member is the second one.
                bork_arena_register_drop(nodes[1], bystander, Some(drop_fn));
                let _ = destroy_set(&ids(&nodes));
            }
            #[cfg(feature = "debug-runtime")]
            "forged_root" | "forged_handle" | "forged_cardinality" | "forged_pin" | "forged_bystander" => {
                use debug::ledger::{forge, pin, Kind};
                let nodes = ring(3);
                let (a, b) = (nodes[0].addr(), nodes[1].addr());
                match case.as_str() {
                    "forged_root" => forge(Kind::Root, Some(a), b),
                    "forged_handle" => forge(Kind::Handle, Some(a), b),
                    "forged_cardinality" => forge(Kind::Retain, None, a),
                    "forged_bystander" => {
                        // Outside G, still holding its creator count: only the check after the external drain sees it.
                        let bystander = plain();
                        forge(Kind::Retain, None, bystander.addr());
                    }
                    _ => pin(a),
                }
                let _ = destroy_set(&ids(&nodes));
            }
            other => panic!("unknown child case {other}"),
        }
    }
    // Reaching here means the transaction did not abort: the parent's SIGABRT assertion fails.
}

#[test]
fn reentrant_destroy_set_aborts() {
    // Valid and unknown ids behave the same: the stable-state check precedes validation.
    assert_aborts("reentrant_valid", false, Some(FATAL_MARKER));
    assert_aborts("reentrant_unknown", false, Some(FATAL_MARKER));
}

#[test]
fn unclosed_set_aborts_with_marker() {
    assert_aborts("unclosed", false, Some(ABORT_MARKER));
    assert_aborts("unclosed", true, Some(ABORT_MARKER));
}

#[test]
fn panic_in_drop_aborts_at_ffi_boundary() {
    let stderr = assert_aborts("drop_panics", false, None);
    assert!(stderr.contains("cannot unwind"), "{stderr}");
    assert!(!stderr.contains(ABORT_MARKER), "the FFI boundary aborts before the guard runs");
}

#[test]
fn pin_overflow_aborts() {
    let stderr = assert_aborts("pin_overflow", false, Some(ABORT_MARKER));
    assert!(stderr.contains("weak_count overflow"), "{stderr}");
}

#[test]
fn empty_set_still_checks_preconditions() {
    assert_aborts("reentrant_empty", false, Some(FATAL_MARKER));
    let stderr = assert_aborts("borrowed_empty", false, Some(FATAL_MARKER));
    assert!(stderr.contains("RUNTIME is borrowed"), "{stderr}");
}

/// While a transaction runs, a release that matches no lease is fatal whatever the audit mode.
#[cfg(feature = "debug-runtime")]
#[test]
fn unmatched_releases_are_fatal_inside_the_transaction() {
    for (case, text) in [("unmatched_raw", "unmatched release of [Retain, Initial]"), ("unmatched_handle", "unmatched release of Handle")] {
        for audit in [true, false] {
            let stderr = assert_aborts(case, audit, None);
            assert!(stderr.contains(&format!("destroy_set: {text}")), "{case} audit={audit}:\n{stderr}");
        }
    }
}

/// `verify_owner_empty_hard` (phase 3): a lease that appears after its owner's drops ran is not seen by the TE+ checks
/// of `run_drops`, so only this backstop reports it.
#[cfg(feature = "debug-runtime")]
#[test]
fn late_owned_lease_reaches_the_phase3_backstop() {
    for audit in [true, false] {
        let stderr = assert_aborts("late_owned_lease", audit, Some(ABORT_MARKER));
        assert!(stderr.contains("still owns 1 lease(s) after its drops"), "audit={audit}:\n{stderr}");
    }
}

/// Each forged inconsistency is caught by a specific check, with and without audit mode. `forged_handle` dies inside the
/// TE+ enumeration of the member (a forged handle has no slot) and `forged_root` in its TE+ comparison; the phase-3
/// backstop `verify_owner_empty_hard` has its own case, `late_owned_lease_reaches_the_phase3_backstop`.
#[cfg(feature = "debug-runtime")]
#[test]
fn hard_checks_abort_with_and_without_audit() {
    let cases = [
        ("forged_root", "TE+: Enum("),
        ("forged_handle", "stored"),
        ("forged_cardinality", "ledger still counts leases"),
        ("forged_pin", "unbalanced metadata pins"),
        // Outside G: only the ledger check after the external drain sees it (phase 3 looks at members only).
        ("forged_bystander", "ledger holds 2 leases, strong_count is 1"),
    ];
    for (case, text) in cases {
        for audit in [true, false] {
            let stderr = assert_aborts(case, audit, Some(ABORT_MARKER));
            assert!(stderr.contains(text), "{case} audit={audit}: expected {text:?} in\n{stderr}");
        }
    }
}
