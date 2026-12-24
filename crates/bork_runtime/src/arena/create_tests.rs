//! `refs::create_in` (#518): what a new handle does, against rules written down here once more, and how many lookups it takes.
//!
//! The model knows modes, parents and ages and nothing of the runtime's code. It predicts the kind or the first check that fails, and the state in `Shot`,
//! which is a part of the runtime's state and not all of it.

use std::cell::RefCell;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

use super::collector_tests::{collector_test, flag, RC};
use super::gc_config::{GcConfig, GcMode};
use super::policy_tests::{dynamic, object, run, slot_in, Rng};
use super::tests_hooks::HASHES;
use super::*;
use crate::refs::*;

/// The runtime never reads the object of a handle it creates; the debug runtime wants one that belongs to the target.
unsafe fn object_of(target: *mut c_void, mode: ArenaMode) -> *mut c_void {
    if mode == ArenaMode::DomainRoot { std::ptr::without_provenance_mut(8) } else { object(target) }
}

unsafe fn lookups(source: *mut c_void, target: *mut c_void, adaptive: bool, slot: Option<usize>) -> (RefKind, usize) {
    let object = object(target);
    let before = HASHES.get();
    let (handle, in_d) = create_in(source, target, object, adaptive, slot);
    let n = HASHES.get() - before;
    drop_stored(handle, None, in_d && slot.is_some());
    (handle.kind, n)
}

/// A redundant lookup is a regression: `create_in` is on the path of every store (#518, seven lookups before).
#[test]
fn a_new_handle_looks_each_arena_up_once() {
    collector_test(RC, || unsafe {
        let outer = bork_arena_push();
        let (older, newer) = (dynamic(), dynamic());
        let child = bork_arena_push_child(outer);
        let deep = bork_arena_push_child(bork_arena_push_child(child));
        let gate = create_in(newer, older, object(older), true, None).0; // opens the gate, which looks up all of D
        drop_stored(gate, None, false);
        for (what, source, target, adaptive, slot, kind, n) in [
            ("forward edge", older, newer, true, Some(64), RefKind::Strong, 2),
            ("backward edge", newer, older, true, Some(64), RefKind::Back, 2),
            ("in flight", newer, older, true, None, RefKind::Back, 2),
            ("ordinary backward", newer, older, false, None, RefKind::Weak, 2),
            ("the same arena", older, older, true, Some(64), RefKind::Arena, 1),
            ("lexical owner", outer, older, false, None, RefKind::Strong, 2),
            ("lexical owner, one level below the target", child, older, true, None, RefKind::Back, 2),
            ("the parent", child, outer, false, None, RefKind::Borrow, 2),
            // One lookup for every level but the first, and the target again.
            ("lexical owner, three levels below", deep, older, true, None, RefKind::Back, 5),
            ("an ancestor three levels up", deep, outer, false, None, RefKind::Borrow, 4),
        ] {
            assert_eq!(lookups(source, target, adaptive, slot), (kind, n), "{what}");
        }
    });
}

#[derive(Clone, Copy, Debug)]
struct Node {
    token: *mut c_void,
    mode: ArenaMode,
    parent: usize,
    dead: bool,
    unknown: bool,
}

/// What `create_in` must do, or the message of the first check that fails.
fn expected(nodes: &[Node], s: usize, t: usize, adaptive: bool) -> Result<RefKind, &'static str> {
    let is_dynamic = |n: usize| matches!(nodes[n].mode, ArenaMode::DynamicFree | ArenaMode::DynamicScoped);
    let under = |mut n: usize, above: usize| loop {
        if nodes[n].mode == ArenaMode::DomainRoot {
            break false;
        }
        n = nodes[n].parent;
        if n == above {
            break true;
        }
    };
    for n in [s, t] {
        if nodes[n].unknown {
            return Err("unknown arena handle");
        } else if nodes[n].dead {
            return Err("left == right");
        }
    }
    if adaptive && nodes[t].mode != ArenaMode::DynamicFree {
        return Err("I5'");
    }
    if s == t {
        return Ok(RefKind::Arena);
    }
    if under(s, t) {
        return Ok(RefKind::Borrow);
    }
    let older = nodes[s].token.addr() < nodes[t].token.addr();
    if !older && !adaptive {
        return if is_dynamic(t) { Ok(RefKind::Weak) } else { Err("weak reference target must be dynamic") };
    }
    if nodes[t].mode == ArenaMode::DynamicScoped {
        // Conf: the owner lives inside the scope of the target, itself or through the scope it is confined to.
        let scope = nodes[t].parent;
        let owner = if nodes[s].mode == ArenaMode::DynamicScoped { nodes[s].parent } else { s };
        if nodes[owner].mode != ArenaMode::Lexical || !(owner == scope || under(owner, scope)) {
            return Err("Conf");
        }
    }
    if !is_dynamic(t) {
        return Err("strong reference target must be dynamic");
    }
    Ok(if older { RefKind::Strong } else { RefKind::Back })
}

/// What the model predicts: per arena the strong and weak count and the bound on internal leases, the gate, the backward edges, the last edge, the graph
/// epoch, the pending flag, and the ledger's count of leases by class (ordered, backward, external).
///
/// Not watched here: the certificate, the owner hint, D and the candidates, the trigger's counters, the ledger's single leases and the debug registry.
/// They have tests of their own (`memo_tests`, `hint_tests`, `policy_tests`, `trigger_tests`, `lease_oracle`).
#[derive(Clone, Debug, PartialEq)]
struct Shot {
    counts: Vec<Option<(usize, usize, Option<usize>)>>,
    gate: bool,
    backward: u64,
    last_edge: (usize, usize, usize),
    epoch: u64,
    flag: u8,
    #[cfg(feature = "debug-runtime")]
    classes: [u64; 3],
}

fn shot(nodes: &[Node]) -> Shot {
    #[cfg(feature = "debug-runtime")]
    let classes = { let c = debug::ledger::counters(); [c.ordered, c.adaptive_backward, c.external] };
    RUNTIME.with(|r| {
        let r = r.borrow(); // panics if a failed call left a borrow behind
        let counts = nodes.iter().map(|n| r.controls.get(&ArenaId::from_token(n.token)).map(|c| (c.strong_count, c.weak_count, c.internal_max.get()))).collect();
        Shot { counts, gate: r.backward_seen, backward: r.adaptive_backward, last_edge: r.last_edge, epoch: epoch::current_value(), flag: flag(), #[cfg(feature = "debug-runtime")] classes }
    })
}

unsafe fn arenas(rng: &mut Rng) -> Vec<Node> {
    let mut nodes = vec![Node { token: bork_arena_root(), mode: ArenaMode::DomainRoot, parent: 0, dead: false, unknown: false }];
    for _ in 0..3 + rng.below(9) {
        let lexical: Vec<usize> = (1..nodes.len()).filter(|&n| nodes[n].mode == ArenaMode::Lexical).collect();
        let any = rng.below(nodes.len());
        let (token, mode, parent) = match rng.below(5) {
            0 | 1 if !nodes[any].dead => (bork_arena_push_child(nodes[any].token), ArenaMode::Lexical, any),
            2 if !lexical.is_empty() => {
                let p = lexical[rng.below(lexical.len())];
                (bork_arena_create_dynamic(nodes[p].token, 1), ArenaMode::DynamicScoped, p)
            }
            _ => (dynamic(), ArenaMode::DynamicFree, 0),
        };
        nodes.push(Node { token, mode, parent, dead: false, unknown: false });
        // A dead arena whose control a weak lease keeps.
        if mode == ArenaMode::DynamicFree && rng.below(5) == 0 {
            bork_arena_retain_weak(token);
            bork_arena_release_strong(token);
            nodes.last_mut().unwrap().dead = true;
        }
    }
    nodes.push(Node { token: std::ptr::without_provenance_mut(1 << 40), mode: ArenaMode::DynamicFree, parent: 0, dead: false, unknown: true });
    nodes
}

fn message(panic: Box<dyn std::any::Any + Send>) -> String {
    panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|m| m.to_string())).unwrap_or_default()
}

unsafe fn follows_the_rules(seed: u64, bounded: bool, seen: &mut std::collections::BTreeMap<String, usize>) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let nodes = arenas(&mut rng);
    let mut handles = Vec::new();
    for step in 0..40 {
        // One in four pairs is an arena with itself.
        let s = rng.below(nodes.len());
        let t = if rng.below(4) == 0 { s } else { rng.below(nodes.len()) };
        let (adaptive, slot) = (rng.below(2) == 0, (rng.below(2) == 0).then(|| 64 + 8 * step));
        let (from, to) = (nodes[s], nodes[t]);
        let object = if to.dead || to.unknown { std::ptr::without_provenance_mut(8) } else { object_of(to.token, to.mode) };
        // The debug runtime checks the object before anything else.
        if cfg!(feature = "debug-runtime") && (to.dead || to.unknown || to.mode == ArenaMode::DomainRoot) {
            continue;
        }
        let want = expected(&nodes, s, t, adaptive);
        let mut after = shot(&nodes);
        let got = catch_unwind(AssertUnwindSafe(|| create_in(from.token, to.token, object, adaptive, slot)));
        let at = format!("seed {seed} step {step}: {from:?} -> {to:?}, adaptive {adaptive}, slot {slot:?}");
        *seen.entry(format!("{want:?}")).or_default() += 1;
        // Conservative on purpose: the epoch moves once a lease of an owner in D is attributed, before the lease is stored anywhere, and it stays moved if a
        // later check refuses the lease. It counts only in a collecting domain with an open gate; the edge that opens the gate starts it at 1.
        let attributed = matches!(want, Ok(RefKind::Strong | RefKind::Back) | Err("Conf" | "strong reference target must be dynamic")) && policy::is_dynamic(from.mode);
        after.epoch += u64::from(attributed && after.epoch > 0);
        match (want, got) {
            (Ok(kind), Ok((handle, in_d))) => {
                assert_eq!((handle.kind, handle.control, handle.object), (kind, to.token, object), "{at}");
                let counted = matches!(kind, RefKind::Strong | RefKind::Back);
                assert_eq!(in_d, counted && policy::is_dynamic(from.mode), "{at}");
                if let Some(c) = after.counts[t].as_mut() {
                    c.0 += usize::from(counted);
                    c.1 += usize::from(kind == RefKind::Weak);
                    if let (true, Some(slot)) = (in_d, slot) {
                        c.2 = c.2.map(|bound| bound + 1);
                        after.last_edge = (from.token.addr(), slot, to.token.addr());
                    }
                }
                #[cfg(feature = "debug-runtime")]
                if counted {
                    after.classes[if !in_d { 2 } else { usize::from(kind == RefKind::Back) }] += 1;
                }
                if in_d && kind == RefKind::Back {
                    after.epoch = after.epoch.max(u64::from(bounded));
                    (after.gate, after.backward) = (true, after.backward + 1);
                }
                // Only R keeps bounds; the root is never a member of D.
                assert!(to.mode == ArenaMode::DomainRoot || after.counts[t].and_then(|c| c.2).is_some() == bounded, "{at}");
                handles.push((handle, in_d && slot.is_some()));
            }
            (Err(want), Err(panic)) => {
                let got = message(panic);
                assert!(got.contains(want), "{at}: expected {want:?}, got {got:?}");
            }
            (want, got) => panic!("{at}: expected {want:?}, got {:?}", got.map_err(message)),
        }
        assert_eq!(shot(&nodes), after, "{at}");
    }
    for (handle, edge) in handles {
        drop_stored(handle, None, edge);
    }
    #[cfg(feature = "debug-runtime")]
    verify_live_leases();
}

fn random_arenas(cfg: GcConfig) {
    let mut seen = std::collections::BTreeMap::new();
    for seed in 1..=150u64 {
        let part = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
        let out = part.clone();
        collector_test(cfg, move || unsafe { follows_the_rules(seed, cfg.mode.is_r(), &mut out.lock().unwrap()) });
        for (what, n) in part.lock().unwrap().iter() {
            *seen.entry(what.clone()).or_insert(0) += n;
        }
    }
    let mut all = vec!["Ok(Arena)", "Ok(Borrow)", "Ok(Strong)", "Ok(Back)", "Ok(Weak)", "Err(\"I5'\")", "Err(\"Conf\")", "Err(\"strong reference target must be dynamic\")", "Err(\"weak reference target must be dynamic\")"];
    all.extend(["Err(\"left == right\")", "Err(\"unknown arena handle\")"]);
    for what in all {
        assert!(seen.get(what).is_some_and(|&n| n >= 20), "generator too weak for {what}: {seen:?}");
    }
}

#[test]
fn random_handles_follow_the_rules_with_collection_off() {
    random_arenas(GcConfig::OFF);
}

#[test]
fn random_handles_follow_the_rules_under_rc() {
    random_arenas(RC);
}

/// The first backward edge, a handle or a hidden root, and no other event: nothing is stored, registered or released, so no E1 or E2 can publish later.
/// Policy T has a batch to look at. R has none, as the graph was acyclic until now (Theorem G2); only EAGER raises the flag there.
#[test]
fn opening_the_gate_publishes_with_no_other_event() {
    for mode in [GcMode::Off, GcMode::Tracing, GcMode::Rc, GcMode::RcHybrid] {
        for (eager, root) in [(false, false), (false, true), (true, false), (true, true)] {
            collector_test(GcConfig::with_mode(mode, eager), move || unsafe {
                let what = format!("{mode:?}, eager {eager}, hidden root {root}");
                let (older, newer) = (dynamic(), dynamic());
                assert_eq!((backward_seen(), flag()), (false, 0), "{what}");
                let up = u8::from(mode == GcMode::Tracing || (eager && mode != GcMode::Off));
                let mut handles = Vec::new();
                // The second edge finds the gate open and has nothing to publish.
                for edge in ["the first edge", "the second edge"] {
                    if root {
                        // The attribution alone: `bork_arena_root_strong_if_dynamic` also registers the root, which is an E2 event.
                        let _ = attribute_lease(newer, older, LeaseOrigin::HiddenRoot);
                    } else {
                        handles.push(create_in(newer, older, object(older), true, None).0);
                    }
                    assert_eq!((backward_seen(), flag()), (true, up), "{edge}: {what}");
                    let (work, pressure) = RUNTIME.with(|r| (r.borrow().policy.work(), r.borrow().trigger.work()));
                    assert_eq!((work, pressure), (u64::from(!mode.is_r()), 0), "only the seed of Policy T: {what}");
                }
                for handle in handles {
                    drop_stored(handle, None, false);
                }
            });
        }
    }
}

thread_local! {
    /// What the drop below works on: the arena that dies, a live owner and target, a slot of the owner. And what it saw.
    static STAGE: RefCell<Vec<*mut c_void>> = const { RefCell::new(Vec::new()) };
    static SEEN: RefCell<Vec<Result<RefKind, String>>> = const { RefCell::new(Vec::new()) };
}

/// Drop glue of a dying arena that makes handles: from it, to it, and between two live arenas, one of them stored.
unsafe extern "C" fn drop_that_makes_handles(_: *mut c_void) {
    let [dying, owner, target, slot] = STAGE.with(|s| s.borrow()[..].try_into().unwrap());
    let make = |from, to: *mut c_void, object| catch_unwind(AssertUnwindSafe(|| create_in(from, to, object, true, None).0)).map_err(message);
    let own = std::ptr::without_provenance_mut(8);
    let mut seen = vec![make(dying, target, object(target)).map(|h| h.kind)];
    // The debug runtime checks the object of the dying target before anything else.
    if !cfg!(feature = "debug-runtime") {
        seen.push(make(owner, dying, own).map(|h| h.kind));
    }
    let live = make(owner, target, object(target));
    seen.push(live.as_ref().map(|h| h.kind).map_err(Clone::clone));
    bork_ref_store_take_adaptive(slot.cast(), owner, live.unwrap());
    SEEN.with(|s| *s.borrow_mut() = seen);
}

/// Drops run with no borrow of `RUNTIME`, so they may make handles; an arena that is being destroyed is refused on either side.
#[test]
fn a_drop_may_make_handles_but_not_with_the_dying_arena() {
    run(|| unsafe {
        let (target, owner, dying) = (dynamic(), dynamic(), dynamic());
        let slot = slot_in(owner);
        bork_arena_register_ref_drop(owner, slot);
        let entry = bork_arena_alloc(dying, 8, 8);
        register_drop_internal(dying, entry, drop_that_makes_handles);
        STAGE.with(|s| *s.borrow_mut() = vec![dying, owner, target, slot.cast()]);
        bork_arena_release_strong(dying);
        let seen = SEEN.with(|s| s.borrow().clone());
        let (refused, live) = seen.split_at(seen.len() - 1);
        assert!(refused.iter().all(|r| r.as_ref().is_err_and(|m| m.contains("left == right"))), "{seen:?}");
        assert_eq!(live, [Ok(RefKind::Back)]);
        assert_eq!(bork_arena_strong_count(target), 2, "the stored handle and nothing else");
        bork_arena_release_strong(owner);
        assert_eq!(bork_arena_strong_count(target), 1, "released with its owner");
        bork_arena_release_strong(target);
    });
}
