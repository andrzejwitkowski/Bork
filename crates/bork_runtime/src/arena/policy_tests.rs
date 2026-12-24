//! Policy T (#436). The expected garbage comes from an independent model: the generated graph plus the external roots
//! the test recorded itself, closed by a plain BFS. It never reads the production trace, `trial` or analysis output.
//! Most tests run with and without `debug-runtime`; the ones that need the ledger are gated.

use std::collections::BTreeSet;
use std::ffi::c_void;

use super::policy::*;
use super::*;
use crate::refs::*;

pub(super) const SLOT: usize = std::mem::size_of::<RefHandle>();

pub(super) fn run<T: Send + 'static>(test: impl FnOnce() -> T + Send + 'static) -> T {
    match std::thread::spawn(test).join() {
        Ok(v) => v,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

pub(super) struct Rng(pub(super) u64);

impl Rng {
    pub(super) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub(super) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeKind {
    /// A stored counted handle (`Strong` forward, `Back` backward).
    Handle,
    /// `register_strong_root(owner, target)`: consumes the target's creator count (forward only).
    Root,
}

/// The independent model of one generated graph.
#[derive(Clone, Default)]
struct Model {
    n: usize,
    edges: Vec<(usize, usize, EdgeKind)>,
    /// Nodes that still hold an external lease (kept creator count, raw retain, live handle or observation).
    rooted: BTreeSet<usize>,
}

impl Model {
    fn expected_garbage(&self) -> BTreeSet<usize> {
        let mut live: BTreeSet<usize> = self.rooted.clone();
        let mut work: Vec<usize> = live.iter().copied().collect();
        while let Some(v) = work.pop() {
            for &(a, b, _) in &self.edges {
                if a == v && live.insert(b) {
                    work.push(b);
                }
            }
        }
        (0..self.n).filter(|i| !live.contains(i)).collect()
    }
}

struct Built {
    nodes: Vec<*mut c_void>,
    slots: Vec<(usize, *mut RefHandle)>,
}

/// A freed control is gone from the registry: that is Dead as far as cleanup cares.
pub(super) fn alive(arena: *mut c_void) -> bool {
    RUNTIME.with(|r| r.borrow().controls.get(&ArenaId::from_token(arena)).is_some_and(|c| c.state == ArenaState::Alive))
}

pub(super) unsafe fn dynamic() -> *mut c_void {
    bork_arena_create_dynamic(std::ptr::null_mut(), 0)
}

pub(super) unsafe fn object(arena: *mut c_void) -> *mut c_void {
    bork_arena_alloc(arena, 8, 8)
}

pub(super) unsafe fn slot_in(arena: *mut c_void) -> *mut RefHandle {
    let p = bork_arena_alloc(arena, SLOT, 8).cast::<RefHandle>();
    std::ptr::write_bytes(p.cast::<u8>(), 0, SLOT);
    p
}

/// A counted handle `from -> to` stored in a slot of `from` and registered, so the registry traces it.
unsafe fn handle_edge(b: &mut Built, from: usize, to: usize) {
    let (a, t) = (b.nodes[from], b.nodes[to]);
    let slot = slot_in(a);
    bork_ref_store_take_adaptive(slot, a, bork_ref_create_adaptive(a, t, object(t)));
    bork_arena_register_ref_drop(a, slot);
    b.slots.push((from, slot));
}

/// Builds the model's graph with the real ABI. Creator counts of nodes the model does not root are released (only
/// ever with another count left, so nothing is destroyed here). Returns the nodes and the slots.
unsafe fn build(m: &Model) -> Built {
    let mut b = Built { nodes: (0..m.n).map(|_| dynamic()).collect(), slots: Vec::new() };
    for &(from, to, kind) in &m.edges {
        match kind {
            EdgeKind::Handle => handle_edge(&mut b, from, to),
            EdgeKind::Root => bork_arena_register_strong_root(b.nodes[from], b.nodes[to]),
        }
    }
    let consumed: BTreeSet<usize> = m.edges.iter().filter(|e| e.2 == EdgeKind::Root).map(|e| e.1).collect();
    for i in 0..m.n {
        if !consumed.contains(&i) && !m.rooted.contains(&i) {
            bork_arena_release_strong(b.nodes[i]); // the node must be held by an edge, see the generators
        }
    }
    for &i in &m.rooted {
        // A rooted node keeps its creator count unless the root registration consumed it.
        if consumed.contains(&i) {
            bork_arena_retain_strong(b.nodes[i]);
        }
    }
    b
}

/// Releases every external lease, then breaks what is left (unrooted cycles) through the existing ABI. No collection.
unsafe fn cleanup(m: &Model, b: &Built) {
    for &i in &m.rooted {
        if alive(b.nodes[i]) {
            bork_arena_release_strong(b.nodes[i]);
        }
    }
    for &(owner, slot) in &b.slots {
        if alive(b.nodes[owner]) {
            bork_ref_drop(slot);
        }
    }
}

fn garbage_nodes(b: &Built, a: &Analysis) -> BTreeSet<usize> {
    a.garbage.iter().map(|id| b.nodes.iter().position(|n| n.addr() == id.as_usize()).expect("garbage is a node")).collect()
}

/// Everything an analysis must not touch.
type Fingerprint = (Vec<(usize, usize, usize, ArenaState, usize)>, bool);

fn fingerprint() -> Fingerprint {
    RUNTIME.with(|r| {
        let r = r.borrow();
        let mut v: Vec<_> = r.controls.iter().map(|(id, c)| (id.as_usize(), c.strong_count, c.weak_count, c.state, c.drops().len())).collect();
        v.sort_by_key(|x| x.0);
        (v, r.backward_seen)
    })
}

/// D equals an independent scan of the registry (Alive dynamic arenas), with no duplicates.
pub(super) fn assert_membership_matches_scan() {
    RUNTIME.with(|r| {
        let r = r.borrow();
        let scan: BTreeSet<usize> =
            r.controls.iter().filter(|(_, c)| c.state == ArenaState::Alive && matches!(c.mode, ArenaMode::DynamicFree | ArenaMode::DynamicScoped)).map(|(id, _)| id.as_usize()).collect();
        let ids = r.policy.membership().expect("gate is open").ids();
        let members: BTreeSet<usize> = ids.iter().map(|i| i.as_usize()).collect();
        assert_eq!(ids.len(), members.len(), "duplicate member");
        assert_eq!(members, scan);
    });
}

/// Builds `m`, checks the analysis against the model, checks it left no trace, cleans up.
fn check(m: &Model, expect: &[usize]) {
    let (m, expect) = (m.clone(), expect.to_vec());
    run(move || unsafe {
        let b = build(&m);
        assert_membership_matches_scan();
        let before = fingerprint();
        let first = analyze_now().expect("consistent graph");
        let second = analyze_now().expect("consistent graph");
        assert_eq!(fingerprint(), before, "analysis must not touch the runtime");
        assert_eq!(garbage_nodes(&b, &first), expect.iter().copied().collect(), "named expectation");
        assert_eq!(garbage_nodes(&b, &first), m.expected_garbage(), "independent oracle");
        assert_eq!(garbage_nodes(&b, &second), garbage_nodes(&b, &first), "repeated analysis");
        assert_eq!(first.stats, second.stats);
        cleanup(&m, &b);
    });
}

fn model(n: usize, edges: &[(usize, usize)], rooted: &[usize]) -> Model {
    Model { n, edges: edges.iter().map(|&(a, b)| (a, b, EdgeKind::Handle)).collect(), rooted: rooted.iter().copied().collect() }
}

#[test]
fn a_cycle_rooted_at_one_node_is_live() {
    // 2 -Back-> 0 -Strong-> 1 -Strong-> 2, held from outside only at 1.
    check(&model(3, &[(2, 0), (0, 1), (1, 2)], &[1]), &[]);
}

#[test]
fn an_unrooted_cycle_is_garbage() {
    check(&model(3, &[(2, 0), (0, 1), (1, 2)], &[]), &[0, 1, 2]);
}

#[test]
fn multiple_edges_to_one_target_are_subtracted_once_each() {
    // 0 -> 1 twice, 1 -> 0 back; 0 rooted keeps everything live, unrooted makes both garbage.
    check(&model(2, &[(0, 1), (0, 1), (1, 0)], &[0]), &[]);
    check(&model(2, &[(0, 1), (0, 1), (1, 0)], &[]), &[0, 1]);
    // The target's own creator count is external: it stays a root although two edges point at it.
    check(&model(2, &[(0, 1), (0, 1), (1, 0)], &[1]), &[]);
}

#[test]
fn a_strong_root_is_a_hidden_edge_not_an_external_lease() {
    let mut m = model(3, &[(2, 0)], &[]);
    m.edges.push((0, 1, EdgeKind::Root)); // 0 owns 1 through a hidden StrongRoot
    m.edges.push((1, 2, EdgeKind::Handle));
    check(&m, &[0, 1, 2]);
    m.rooted.insert(0);
    check(&m, &[]);
}

#[test]
fn garbage_may_point_at_surviving_arenas() {
    // Cycle {0, 1} points at 2, which is rooted; 3 hangs off the live node only.
    check(&model(4, &[(0, 1), (1, 0), (1, 2), (2, 3)], &[2]), &[0, 1]);
}

#[test]
fn an_observation_is_a_residual_not_an_edge() {
    run(|| unsafe {
        let m = model(2, &[(0, 1), (1, 0)], &[]);
        let b = build(&m);
        let observation = bork_ref_observe(*b.slots[0].1); // pins 1 from outside the graph
        let mut rooted = m.clone();
        rooted.rooted.insert(1);
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), rooted.expected_garbage());
        assert!(garbage_nodes(&b, &analyze_now().unwrap()).is_empty());
        bork_ref_release_observation(observation);
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), m.expected_garbage());
        cleanup(&m, &b);
    });
}

#[test]
fn analysis_before_the_gate_opens_is_refused_and_membership_is_backfilled() {
    run(|| unsafe {
        let m = model(3, &[], &[0, 1, 2]);
        let b = build(&m);
        assert_eq!(analyze_now().unwrap_err(), PolicyError::NotInitialized, "an uninitialised D is not an empty snapshot");
        // Forward edges never open the gate.
        let mut b = b;
        handle_edge(&mut b, 0, 1);
        assert_eq!(analyze_now().unwrap_err(), PolicyError::NotInitialized);
        // The first backward lease does, and the three arenas created before it are members.
        handle_edge(&mut b, 2, 0);
        assert!(backward_seen());
        assert_membership_matches_scan();
        assert_eq!(analyze_now().unwrap().stats.members, 3);
        let late = dynamic(); // created after the gate: tracked from creation
        assert_membership_matches_scan();
        assert_eq!(analyze_now().unwrap().stats.members, 4);
        bork_arena_release_strong(late);
        assert_membership_matches_scan();
        for i in 0..3 {
            bork_arena_release_strong(b.nodes[i]);
        }
        assert_membership_matches_scan();
        cleanup(&Model::default(), &b);
    });
}

#[test]
fn dead_arenas_kept_by_a_weak_lease_leave_membership_at_destruction() {
    run(|| unsafe {
        let m = model(3, &[(2, 0), (0, 2)], &[0, 1, 2]);
        let b = build(&m);
        bork_arena_retain_weak(b.nodes[1]);
        bork_arena_release_strong(b.nodes[1]); // destroyed: Dead, but its control stays for the weak lease
        assert_eq!(bork_arena_state(b.nodes[1]), ArenaState::Dead);
        assert_membership_matches_scan();
        let a = analyze_now().unwrap();
        assert_eq!(a.stats.members, 2);
        assert!(a.garbage.is_empty());
        assert_eq!(analyze_now().unwrap().stats, a.stats, "a stale id does not change a repeated analysis");
        bork_arena_release_weak(b.nodes[1]);
        assert_membership_matches_scan();
        cleanup(&Model { rooted: [0, 2].into(), ..m }, &b);
    });
}

#[test]
fn analysis_is_refused_while_a_destruction_drains() {
    run(|| unsafe {
        let b = build(&model(2, &[(1, 0)], &[0, 1]));
        IN_DESTRUCTION.set(true);
        let r = analyze_now();
        IN_DESTRUCTION.set(false);
        assert_eq!(r.unwrap_err(), PolicyError::InDestruction);
        cleanup(&model(2, &[(1, 0)], &[0, 1]), &b);
    });
}

/// A valid graph with a scoped arena: its creator count roots it, so it is never garbage.
#[test]
fn a_scoped_arena_in_the_snapshot_is_live_while_its_scope_holds_it() {
    run(|| unsafe {
        let lexical = bork_arena_push();
        let free = dynamic();
        let scoped = bork_arena_create_dynamic(lexical, 1);
        // scoped (newer) -Back-> free opens the gate with both already created.
        let slot = slot_in(scoped);
        bork_ref_store_take_adaptive(slot, scoped, bork_ref_create_adaptive(scoped, free, object(free)));
        bork_arena_register_ref_drop(scoped, slot);
        assert_membership_matches_scan();
        assert!(analyze_now().unwrap().garbage.is_empty());
        assert_eq!(analyze_now().unwrap().stats.members, 2);
        bork_ref_drop(slot);
        bork_arena_release_strong(free);
        bork_arena_release_strong(scoped);
        bork_arena_pop(lexical);
    });
}

/// Inconsistent input: the scoped arena's whole count is "explained" by nothing, so it would be garbage. It is an
/// explicit error, never silently dropped from the snapshot.
#[test]
fn scoped_garbage_is_an_error_and_excluding_it_would_hide_it() {
    run(|| unsafe {
        let lexical = bork_arena_push();
        let free = dynamic();
        let scoped = bork_arena_create_dynamic(lexical, 1);
        let slot = slot_in(scoped);
        bork_ref_store_take_adaptive(slot, scoped, bork_ref_create_adaptive(scoped, free, object(free)));
        bork_arena_register_ref_drop(scoped, slot);
        let id = ArenaId::from_token(scoped);
        // Corrupt: the scoped arena's creator count (and its ledger lease) vanish.
        RUNTIME.with(|r| r.borrow_mut().controls.get_mut(&id).unwrap().strong_count = 0);
        #[cfg(feature = "debug-runtime")]
        debug::ledger::forget(scoped.addr());
        assert_eq!(analyze_now().unwrap_err(), PolicyError::ScopedGarbage(id.as_usize()));
        // Mutation: a snapshot without scoped arenas reports success, which is exactly what must never happen.
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().remove(id));
        #[cfg(feature = "debug-runtime")]
        assert_eq!(analyze_now().unwrap_err(), PolicyError::IncompleteSnapshot { members: 1, live: 2 });
        #[cfg(not(feature = "debug-runtime"))]
        assert!(analyze_now().is_ok(), "without the registry scan a snapshot missing the scoped arena hides it");
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().insert(id));
        // Restore, then clean up through the ABI.
        RUNTIME.with(|r| r.borrow_mut().controls.get_mut(&id).unwrap().strong_count = 1);
        #[cfg(feature = "debug-runtime")]
        debug::ledger::forge(debug::ledger::Kind::Initial, None, scoped.addr());
        bork_ref_drop(slot);
        bork_arena_release_strong(free);
        bork_arena_release_strong(scoped);
        bork_arena_pop(lexical);
    });
}

pub(super) fn with_drops<R>(owner: *mut c_void, f: impl FnOnce(&mut Vec<DropEntry>) -> R) -> R {
    RUNTIME.with(|r| f(r.borrow_mut().controls.get_mut(&ArenaId::from_token(owner)).unwrap().drops_mut()))
}

/// Adds a copy of `owner`'s first entry: an extra trace edge. Undo with `drops.pop()`.
pub(super) fn add_extra_edge(owner: *mut c_void) {
    with_drops(owner, |d| {
        let e = &d[0];
        d.push(DropEntry { value: e.value, drop_fn: e.drop_fn, kind: e.kind, trace: e.trace });
    });
}

pub(super) fn remove_extra_edge(owner: *mut c_void) {
    with_drops(owner, |d| drop(d.pop()));
}

/// Removes `owner`'s first entry: a missing trace edge. Undo with `restore_first_edge`.
fn take_first_edge(owner: *mut c_void) -> DropEntry {
    with_drops(owner, |d| d.remove(0))
}

fn restore_first_edge(owner: *mut c_void, e: DropEntry) {
    with_drops(owner, |d| d.insert(0, e));
}

/// 0 -> 1 (one handle), 1 -> 0 back, everything rooted so counts stay large.
fn corruption_fixture() -> (Model, Built) {
    let m = model(2, &[(0, 1), (1, 0)], &[0, 1]);
    let b = unsafe { build(&m) };
    (m, b)
}

#[test]
fn an_extra_trace_edge_is_rejected_without_underflow() {
    run(|| unsafe {
        let (m, b) = corruption_fixture();
        let baseline = analyze_now().unwrap();
        // rc(1) = creator + 1 handle; one duplicate keeps internal <= rc, so only TE+ can notice it.
        add_extra_edge(b.nodes[0]);
        let r = analyze_now();
        #[cfg(feature = "debug-runtime")]
        assert_eq!(r.unwrap_err(), PolicyError::LedgerMismatch { owner: b.nodes[0].addr() });
        #[cfg(not(feature = "debug-runtime"))]
        assert!(r.is_ok(), "without a ledger an over-count that stays below rc cannot be seen: {r:?}");
        remove_extra_edge(b.nodes[0]);
        assert_eq!(analyze_now().unwrap().stats, baseline.stats);
        cleanup(&m, &b);
    });
}

#[test]
fn an_over_counting_trace_is_rejected_before_any_subtraction_underflows() {
    run(|| unsafe {
        // 1 is held only by the edge from 0 (creator released), so a duplicate of that edge makes internal > rc.
        let m = model(2, &[(0, 1), (1, 0)], &[0]);
        let b = build(&m);
        add_extra_edge(b.nodes[0]);
        let e = analyze_now().unwrap_err();
        #[cfg(feature = "debug-runtime")]
        assert_eq!(e, PolicyError::LedgerMismatch { owner: b.nodes[0].addr() });
        #[cfg(not(feature = "debug-runtime"))]
        assert_eq!(e, PolicyError::Inconsistent { id: b.nodes[1].addr(), rc: 1, internal: 2 });
        remove_extra_edge(b.nodes[0]);
        cleanup(&m, &b);
    });
}

#[cfg(feature = "debug-runtime")]
#[test]
fn a_missing_trace_edge_is_rejected_by_the_ledger() {
    run(|| unsafe {
        let (m, b) = corruption_fixture();
        let removed = take_first_edge(b.nodes[0]);
        assert_eq!(analyze_now().unwrap_err(), PolicyError::LedgerMismatch { owner: b.nodes[0].addr() });
        restore_first_edge(b.nodes[0], removed);
        assert!(analyze_now().is_ok());
        cleanup(&m, &b);
    });
}

/// Mutations of the production inputs must change the verdict (otherwise the oracle comparison would not notice them).
#[cfg(not(feature = "debug-runtime"))]
#[test]
fn mutated_inputs_disagree_with_the_oracle() {
    run(|| unsafe {
        let m = model(3, &[(0, 1), (1, 2), (2, 0)], &[]);
        let b = build(&m);
        let truth = m.expected_garbage();
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), truth);
        // Omitted edge: the target looks externally held, the cycle survives.
        let removed = take_first_edge(b.nodes[0]);
        assert_ne!(garbage_nodes(&b, &analyze_now().unwrap()), truth, "omitted edge");
        restore_first_edge(b.nodes[0], removed);
        // Duplicate edge: over-counting is an error, not a silently wrong garbage set.
        add_extra_edge(b.nodes[0]);
        assert!(analyze_now().is_err(), "duplicate edge");
        remove_extra_edge(b.nodes[0]);
        // Incomplete backfill: a pre-gate arena missing from D hides its edges.
        let id = ArenaId::from_token(b.nodes[1]);
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().remove(id));
        assert_ne!(garbage_nodes(&b, &analyze_now().unwrap()), truth, "incomplete membership");
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().insert(id));
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), truth);
        cleanup(&m, &b);
    });
}

#[test]
fn a_missing_strong_root_entry_changes_the_verdict() {
    run(|| unsafe {
        let mut m = model(2, &[(1, 0)], &[]);
        m.edges.push((0, 1, EdgeKind::Root));
        let b = build(&m);
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), m.expected_garbage());
        let id = ArenaId::from_token(b.nodes[0]);
        let pos = RUNTIME.with(|r| r.borrow().controls[&id].drops().iter().position(|e| e.kind == GlueKind::StrongRoot).unwrap());
        let e = RUNTIME.with(|r| r.borrow_mut().controls.get_mut(&id).unwrap().drops_mut().remove(pos));
        #[cfg(not(feature = "debug-runtime"))]
        assert_ne!(garbage_nodes(&b, &analyze_now().unwrap()), m.expected_garbage(), "omitted StrongRoot");
        #[cfg(feature = "debug-runtime")]
        assert_eq!(analyze_now().unwrap_err(), PolicyError::LedgerMismatch { owner: b.nodes[0].addr() });
        RUNTIME.with(|r| r.borrow_mut().controls.get_mut(&id).unwrap().drops_mut().insert(pos, e));
        assert!(analyze_now().is_ok());
        cleanup(&m, &b);
    });
}

/// Random graphs: every seed is compared with the model; failures print the seed.
fn generate(seed: u64) -> Model {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let n = 2 + rng.below(9);
    let mut m = Model { n, ..Model::default() };
    let mut consumed = BTreeSet::new();
    for _ in 0..rng.below(2 * n + 1) {
        let (a, b) = (rng.below(n), rng.below(n));
        if a == b {
            continue;
        }
        if a < b && rng.below(5) == 0 && !consumed.contains(&b) {
            consumed.insert(b);
            m.edges.push((a, b, EdgeKind::Root));
        } else {
            m.edges.push((a, b, EdgeKind::Handle));
        }
    }
    for i in 0..n {
        let held = m.edges.iter().any(|&(_, to, _)| to == i);
        if consumed.contains(&i) || (held && rng.below(8) != 0) {
            if consumed.contains(&i) && rng.below(3) == 0 {
                m.rooted.insert(i); // an extra raw retain on top of the consumed creator count
            }
        } else {
            m.rooted.insert(i); // an unheld node keeps its creator count: releasing it would destroy it
        }
    }
    m
}

#[test]
fn seeded_graphs_match_the_independent_oracle() {
    let (mut gated, mut garbage) = (0, 0);
    for seed in 1..=300u64 {
        let m = generate(seed);
        let backward = m.edges.iter().any(|&(a, b, k)| a > b && k == EdgeKind::Handle);
        let expected = m.expected_garbage();
        let r = std::thread::spawn(move || unsafe {
            let b = build(&m);
            let got = match analyze_now() {
                Ok(a) => Ok(garbage_nodes(&b, &a)),
                Err(e) => Err(e),
            };
            if got.is_ok() {
                assert_membership_matches_scan();
            }
            cleanup(&m, &b);
            got
        })
        .join();
        match r {
            Err(p) => panic!("seed {seed} panicked: {p:?}"),
            Ok(Err(e)) => assert!(!backward && e == PolicyError::NotInitialized, "seed {seed}: {e:?}"),
            Ok(Ok(got)) => {
                assert!(backward, "seed {seed}: gate opened without a backward lease");
                assert_eq!(got, expected, "seed {seed}");
                gated += 1;
                garbage += usize::from(!got.is_empty());
            }
        }
    }
    assert!(gated > 50 && garbage > 20, "generator too weak: gated={gated} garbage={garbage}");
}

#[test]
fn the_generator_is_deterministic() {
    let key = |m: &Model| (m.n, m.edges.clone(), m.rooted.clone());
    assert_eq!(key(&generate(42)), key(&generate(42)));
}

/// A long chain closed by a backward edge: the analysis is iterative and linear, and the work counters add up.
#[test]
fn a_deep_chain_is_analysed_without_recursion() {
    run(|| unsafe {
        let n = if cfg!(feature = "debug-runtime") { 5_000 } else { 20_000 };
        let mut edges: Vec<(usize, usize)> = (0..n - 1).map(|i| (i, i + 1)).collect();
        edges.push((n - 1, 0));
        let m = model(n, &edges, &[]);
        let b = build(&m);
        let a = analyze_now().unwrap();
        assert_eq!(a.garbage.len(), n);
        assert_eq!((a.stats.members, a.stats.registry_entries, a.stats.visited_slots, a.stats.edges), (n, n, n, n));
        // A rooted tail keeps the whole ring live.
        bork_arena_retain_strong(b.nodes[n / 2]);
        assert!(analyze_now().unwrap().garbage.is_empty());
        bork_arena_release_strong(b.nodes[n / 2]);
        cleanup(&m, &b);
    });
}

/// A large buffer of empty slots emits no edge but costs a scan proportional to its capacity.
#[test]
fn empty_buffer_slots_are_counted_as_scan_cost() {
    run(|| unsafe {
        let m = model(2, &[(1, 0)], &[0, 1]);
        let b = build(&m);
        let before = analyze_now().unwrap().stats;
        let cap = 1000;
        let ptr = bork_arena_alloc(b.nodes[0], cap * SLOT, 8).cast::<RefHandle>();
        std::ptr::write_bytes(ptr.cast::<u8>(), 0, cap * SLOT);
        let header = bork_arena_alloc(b.nodes[0], std::mem::size_of::<BufHeader>(), 8).cast::<BufHeader>();
        header.write(BufHeader { ptr, cap });
        bork_arena_register_glue(b.nodes[0], header.cast(), GlueKind::BufRefs as u32, Some(bork_buf_drop_refs), None);
        let after = analyze_now().unwrap().stats;
        assert_eq!(after.visited_slots, before.visited_slots + cap);
        assert_eq!((after.edges, after.registry_entries), (before.edges, before.registry_entries + 1));
        cleanup(&m, &b);
    });
}

/// An active `Enum` payload with uncounted fields (`None`, `Weak`) and one real counted `Strong` handle to a member. The
/// glue inspects all three, but only the counted one is an edge, and `visited_slots` must not claim any of them: an
/// `Enum`'s scan is unmeasured (`enum_entries`), and folding the glue's emitted leases (`scratch.len()`) into
/// `visited_slots` would make this test fail on the `Strong` field.
#[test]
fn enum_entries_are_unmeasured_scan_and_only_counted_fields_are_edges() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static INSPECTED: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn drop_enum(value: *mut c_void) {
        bork_ref_drop(value.cast::<RefHandle>().add(2)); // releases the counted field, as generated drop glue does
    }
    unsafe extern "C" fn trace(value: *mut c_void, sink: *mut c_void) {
        for i in 0..3 {
            INSPECTED.fetch_add(1, Ordering::Relaxed);
            bork_trace_ref(sink, value.cast::<RefHandle>().add(i));
        }
    }
    run(|| unsafe {
        let m = model(2, &[(1, 0)], &[0, 1]);
        let b = build(&m);
        let before = analyze_now().unwrap().stats;
        let fields = bork_arena_alloc(b.nodes[0], 3 * SLOT, 8).cast::<RefHandle>();
        fields.write(RefHandle::none());
        fields.add(1).write(RefHandle { control: b.nodes[1], object: std::ptr::null_mut(), kind: RefKind::Weak });
        fields.add(2).write(RefHandle::none());
        // The counted field goes through the real store protocol, so the ledger binds it to the owner and slot.
        bork_ref_store_take_adaptive(fields.add(2), b.nodes[0], bork_ref_create_adaptive(b.nodes[0], b.nodes[1], object(b.nodes[1])));
        bork_arena_register_glue(b.nodes[0], fields.cast(), GlueKind::Enum as u32, Some(drop_enum), Some(trace));
        let after = analyze_now().unwrap().stats;
        assert!(INSPECTED.load(Ordering::Relaxed) >= 3, "the glue looked at all three fields");
        assert_eq!(after.enum_entries, before.enum_entries + 1);
        assert_eq!(after.edges, before.edges + 1, "the Strong field is one internal edge");
        assert_eq!(after.visited_slots, before.visited_slots, "an Enum's scan is not claimed as visited slots");
        assert_eq!(after.registry_entries, before.registry_entries + 1);
        cleanup(&m, &b);
    });
}

/// A registered live observation on a dynamic member pins its target from outside the graph: a residual count, never an
/// internal edge, and the full TE+ comparison still holds (the pin has no ledger owner and the entry enumerates nothing).
#[test]
fn a_registered_live_observation_is_a_residual_not_an_edge() {
    run(|| unsafe {
        let (m, b) = unrooted_cycle();
        let before = analyze_now().unwrap();
        assert_eq!(garbage_nodes(&b, &before), m.expected_garbage());
        // Observe the handle `0 -> 1` and register the observation slot in member 0, as codegen does for a live block.
        let slot = b.slots.iter().find(|(o, _)| *o == 0).unwrap().1;
        let obs = bork_arena_alloc(b.nodes[0], std::mem::size_of::<RefObservation>(), 8).cast::<RefObservation>();
        obs.write(bork_ref_observe(*slot));
        bork_arena_register_observation_drop(b.nodes[0], obs);
        let held = Model { rooted: [1].into(), ..m.clone() };
        let after = analyze_now().unwrap();
        assert_eq!(garbage_nodes(&b, &after), held.expected_garbage());
        assert!(after.garbage.is_empty(), "the pinned target and everything it reaches stay live");
        assert_eq!(after.stats.edges, before.stats.edges, "the observation is not an internal edge");
        assert_eq!(after.stats.registry_entries, before.stats.registry_entries + 1);
        assert_eq!(after.stats.visited_slots, before.stats.visited_slots, "an Observation entry enumerates nothing");
        bork_ref_release_observation_ptr(obs);
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), m.expected_garbage());
        cleanup(&m, &b);
    });
}

/// Correct trace and ledger, but `strong_count` disagrees with the ledger's cardinality.
#[cfg(feature = "debug-runtime")]
#[test]
fn a_strong_count_that_disagrees_with_the_ledger_is_a_count_mismatch() {
    run(|| unsafe {
        let (m, b) = corruption_fixture();
        let id = ArenaId::from_token(b.nodes[1]);
        let rc = RUNTIME.with(|r| r.borrow().controls[&id].strong_count);
        RUNTIME.with(|r| r.borrow_mut().controls.get_mut(&id).unwrap().strong_count = rc + 1);
        assert_eq!(analyze_now().unwrap_err(), PolicyError::CountMismatch { id: id.as_usize(), rc: rc + 1, ledger: rc });
        RUNTIME.with(|r| r.borrow_mut().controls.get_mut(&id).unwrap().strong_count = rc);
        assert!(analyze_now().is_ok());
        cleanup(&m, &b);
    });
}

#[test]
fn a_stale_or_dead_member_is_rejected_before_anything_else() {
    run(|| unsafe {
        let (m, b) = corruption_fixture();
        let inject = |id: ArenaId| RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().insert(id));
        let eject = |id: ArenaId| RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().remove(id));
        // An id the registry never had.
        let ghost = ArenaId::new(usize::MAX / 2);
        inject(ghost);
        assert_eq!(analyze_now().unwrap_err(), PolicyError::StaleMember(ghost.as_usize()));
        eject(ghost);
        // A Dead arena whose control a Weak lease keeps in the registry.
        let (extra, id) = (dynamic(), ArenaId::from_token(b.nodes[0]));
        let dead = ArenaId::from_token(extra);
        bork_arena_retain_weak(extra);
        bork_arena_release_strong(extra);
        assert_eq!(RUNTIME.with(|r| r.borrow().controls[&dead].state), ArenaState::Dead);
        inject(dead);
        assert_eq!(analyze_now().unwrap_err(), PolicyError::StaleMember(dead.as_usize()));
        eject(dead);
        bork_arena_release_weak(extra);
        assert!(analyze_now().is_ok(), "{id:?}");
        cleanup(&m, &b);
    });
}

/// 0 <-> 1 (a backward edge opens the gate), held by nothing the graph can see.
fn unrooted_cycle() -> (Model, Built) {
    let m = model(2, &[(0, 1), (1, 0)], &[]);
    let b = unsafe { build(&m) };
    (m, b)
}

#[test]
fn a_lexical_owner_is_an_external_root() {
    run(|| unsafe {
        let (m, b) = unrooted_cycle();
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), m.expected_garbage());
        let lexical = bork_arena_push();
        let slot = slot_in(lexical);
        // The lexical arena is newer than its target, so only an adaptive handle (`Back`) is counted.
        bork_ref_store_take_adaptive(slot, lexical, bork_ref_create_adaptive(lexical, b.nodes[0], object(b.nodes[0])));
        let held = Model { rooted: [0].into(), ..m.clone() };
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), held.expected_garbage());
        assert!(analyze_now().unwrap().garbage.is_empty());
        bork_ref_drop(slot);
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), m.expected_garbage());
        bork_arena_pop(lexical);
        cleanup(&m, &b);
    });
}

#[test]
fn an_in_flight_counted_handle_is_an_external_root() {
    run(|| unsafe {
        let (m, b) = unrooted_cycle();
        let in_flight = bork_ref_create(b.nodes[0], b.nodes[1], object(b.nodes[1])); // a counted local, not stored anywhere yet
        let held = Model { rooted: [1].into(), ..m.clone() };
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), held.expected_garbage());
        assert!(analyze_now().unwrap().garbage.is_empty());
        bork_ref_drop_value(in_flight);
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), m.expected_garbage());
        cleanup(&m, &b);
    });
}

/// `b` (newer) hidden-roots `a` (older): a backward `HiddenRoot` lease that opens the gate and is an internal edge.
#[test]
fn hidden_backward_ownership_is_an_internal_edge() {
    run(|| unsafe {
        let mut b = Built { nodes: vec![dynamic(), dynamic()], slots: Vec::new() };
        handle_edge(&mut b, 0, 1); // a -Strong-> b
        assert!(!backward_seen());
        bork_arena_root_strong_if_dynamic(b.nodes[1], b.nodes[0]); // b hidden-owns a, backward
        assert!(backward_seen());
        for n in &b.nodes {
            bork_arena_release_strong(*n); // the creators go: only the cycle holds the pair
        }
        let m = Model { n: 2, edges: vec![(0, 1, EdgeKind::Handle), (1, 0, EdgeKind::Root)], rooted: BTreeSet::new() };
        assert_membership_matches_scan();
        assert_eq!(garbage_nodes(&b, &analyze_now().unwrap()), m.expected_garbage());
        assert_eq!(analyze_now().unwrap().garbage.len(), 2);
        bork_arena_retain_strong(b.nodes[0]); // an outside holder of a keeps the pair alive
        assert!(analyze_now().unwrap().garbage.is_empty());
        bork_arena_release_strong(b.nodes[0]);
        cleanup(&Model::default(), &b);
    });
}

// ---- D completeness and Incremental analysis (#392, Annex v6 §9.3) ------------------------------------------------

pub(super) fn inc(ids: &[ArenaId]) -> Batch {
    let mut m = Membership::default();
    for &id in ids {
        m.insert(id);
    }
    Batch::Incremental(m)
}

#[test]
fn incremental_analysis_accepts_strict_subset_of_valid_d() {
    run(|| unsafe {
        // Disconnected graph: cycle {0, 1} and separate rooted pair {2, 3}. Gate opened by 1 -> 0.
        let m = model(4, &[(0, 1), (1, 0), (2, 3), (3, 2)], &[2]);
        let b = build(&m);
        let a = analyze_with(inc(&[ArenaId::from_token(b.nodes[0])])).expect("valid D and S < D");
        assert_eq!(a.stats.members, 2, "only ForwardClosure({{0}}) = {{0, 1}} is analyzed");
        assert_eq!(garbage_nodes(&b, &a), BTreeSet::from([0, 1]));
        // Full sees all 4.
        let full = analyze_now().expect("valid full D");
        assert_eq!(full.stats.members, 4);
        assert_eq!(garbage_nodes(&b, &full), BTreeSet::from([0, 1]));
        cleanup(&m, &b);
    });
}

#[test]
fn incremental_treats_edge_from_outside_s_as_external_root() {
    run(|| unsafe {
        // 0 (rooted, outside S) -> 1 <-> 2. Seed {1} gives S = {1, 2}; edge 0 -> 1 keeps rc(1) > internal(1).
        let m = model(3, &[(0, 1), (1, 2), (2, 1)], &[0]);
        let b = build(&m);
        let a = analyze_with(inc(&[ArenaId::from_token(b.nodes[1])])).expect("consistent");
        assert_eq!(a.stats.members, 2, "S must stay {{1, 2}}");
        assert!(a.garbage.is_empty(), "external owner 0 keeps cycle {{1, 2}} live");
        cleanup(&m, &b);
    });
}

#[cfg(feature = "debug-runtime")]
#[test]
fn incomplete_d_is_rejected_in_full_and_incremental() {
    run(|| unsafe {
        let m = model(4, &[(0, 1), (1, 0), (2, 3), (3, 2)], &[2]);
        let b = build(&m);
        let outside = ArenaId::from_token(b.nodes[3]);
        // Remove an arena that is NOT in S = ForwardClosure({0}) = {0, 1}.
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().remove(outside));
        assert_eq!(analyze_now().unwrap_err(), PolicyError::IncompleteSnapshot { members: 3, live: 4 });
        assert_eq!(analyze_with(inc(&[ArenaId::from_token(b.nodes[0])])).unwrap_err(), PolicyError::IncompleteSnapshot { members: 3, live: 4 });
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().insert(outside));
        assert!(analyze_with(inc(&[ArenaId::from_token(b.nodes[0])])).is_ok());
        cleanup(&m, &b);
    });
}

#[cfg(feature = "debug-runtime")]
#[test]
fn invalid_member_in_d_with_matching_cardinality_is_rejected_in_incremental() {
    run(|| unsafe {
        let m = model(4, &[(0, 1), (1, 0), (2, 3), (3, 2)], &[2]);
        let b = build(&m);
        let real = ArenaId::from_token(b.nodes[3]);
        let ghost = ArenaId::new(usize::MAX / 2);
        // Replace a real member outside S with a nonexistent id so |D| == live still holds.
        RUNTIME.with(|r| {
            let mut r = r.borrow_mut();
            let mem = r.policy.membership_mut().unwrap();
            mem.remove(real);
            mem.insert(ghost);
        });
        assert_eq!(analyze_with(inc(&[ArenaId::from_token(b.nodes[0])])).unwrap_err(), PolicyError::StaleMember(ghost.as_usize()));
        RUNTIME.with(|r| {
            let mut r = r.borrow_mut();
            let mem = r.policy.membership_mut().unwrap();
            mem.remove(ghost);
            mem.insert(real);
        });
        assert!(analyze_with(inc(&[ArenaId::from_token(b.nodes[0])])).is_ok());
        cleanup(&m, &b);
    });
}

#[test]
fn dead_token_in_incremental_batch_is_skipped() {
    run(|| unsafe {
        let m = model(2, &[(1, 0)], &[0, 1]);
        let b = build(&m);
        let extra = dynamic();
        let dead = ArenaId::from_token(extra);
        bork_arena_release_strong(extra);
        assert!(!alive(extra));
        let a = analyze_with(inc(&[dead])).expect("dead seed must be filtered out");
        assert_eq!(a.stats.members, 0);
        assert_eq!(a.stats.edges, 0);
        assert!(a.garbage.is_empty());
        cleanup(&m, &b);
    });
}

#[test]
fn incremental_preserves_multiplicity_of_edges_to_newly_discovered_target() {
    run(|| unsafe {
        // 0 -> 1 twice (discovered during ForwardClosure from seed {0}), 1 -> 0 once.
        let m_unrooted = model(2, &[(0, 1), (0, 1), (1, 0)], &[]);
        let b = build(&m_unrooted);
        let a = analyze_with(inc(&[ArenaId::from_token(b.nodes[0])])).expect("consistent");
        assert_eq!((a.stats.members, a.stats.edges), (2, 3));
        assert_eq!(garbage_nodes(&b, &a), BTreeSet::from([0, 1]));
        // Root 1 with an external lease: trial[1] must be 1 (3 - 2), keeping both live.
        bork_arena_retain_strong(b.nodes[1]);
        let a2 = analyze_with(inc(&[ArenaId::from_token(b.nodes[0])])).expect("consistent");
        assert_eq!((a2.stats.members, a2.stats.edges), (2, 3));
        assert!(a2.garbage.is_empty());
        bork_arena_release_strong(b.nodes[1]);
        cleanup(&m_unrooted, &b);
    });
}
