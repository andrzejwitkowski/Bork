//! Policy T (#436). The expected garbage comes from an independent model: the generated graph plus the external roots
//! the test recorded itself, closed by a plain BFS. It never reads the production trace, `trial` or analysis output.
//! Most tests run with and without `debug-runtime`; the ones that need the ledger are gated.

use std::collections::BTreeSet;
use std::ffi::c_void;

use super::policy::*;
use super::*;
use crate::refs::*;

const SLOT: usize = std::mem::size_of::<RefHandle>();

fn run(test: impl FnOnce() + Send + 'static) {
    if let Err(panic) = std::thread::spawn(test).join() {
        std::panic::resume_unwind(panic);
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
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
fn alive(arena: *mut c_void) -> bool {
    RUNTIME.with(|r| r.borrow().controls.get(&ArenaId::from_token(arena)).is_some_and(|c| c.state == ArenaState::Alive))
}

unsafe fn dynamic() -> *mut c_void {
    bork_arena_create_dynamic(std::ptr::null_mut(), 0)
}

unsafe fn object(arena: *mut c_void) -> *mut c_void {
    bork_arena_alloc(arena, 8, 8)
}

unsafe fn slot_in(arena: *mut c_void) -> *mut RefHandle {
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
    for i in 0..m.n {
        let consumed = m.edges.iter().any(|&(_, to, k)| to == i && k == EdgeKind::Root);
        if !consumed && !m.rooted.contains(&i) {
            bork_arena_release_strong(b.nodes[i]); // the node must be held by an edge, see the generators
        }
    }
    for &i in &m.rooted {
        // A rooted node keeps its creator count unless the root registration consumed it.
        if m.edges.iter().any(|&(_, to, k)| to == i && k == EdgeKind::Root) {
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

fn analyze() -> Result<Analysis, PolicyError> {
    analyze_now()
}

/// Everything an analysis must not touch.
type Fingerprint = (Vec<(usize, usize, usize, ArenaState, usize)>, bool);

fn fingerprint() -> Fingerprint {
    RUNTIME.with(|r| {
        let r = r.borrow();
        let mut v: Vec<_> = r.controls.iter().map(|(id, c)| (id.as_usize(), c.strong_count, c.weak_count, c.state, c.drops.len())).collect();
        v.sort_by_key(|x| x.0);
        (v, r.backward_seen)
    })
}

/// D equals an independent scan of the registry (Alive dynamic arenas), with no duplicates.
fn assert_membership_matches_scan() {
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
        let first = analyze().expect("consistent graph");
        let second = analyze().expect("consistent graph");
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
fn a_raw_external_lease_roots_the_arena() {
    // `retain_strong` stands for a temporary or an observation held by code outside the graph.
    let m = model(2, &[(0, 1), (1, 0)], &[1]);
    check(&m, &[]);
}

#[test]
fn an_observation_is_a_residual_not_an_edge() {
    run(|| unsafe {
        let m = model(2, &[(0, 1), (1, 0)], &[]);
        let b = build(&m);
        let observation = bork_ref_observe(*b.slots[0].1); // pins 1 from outside the graph
        let mut rooted = m.clone();
        rooted.rooted.insert(1);
        assert_eq!(garbage_nodes(&b, &analyze().unwrap()), rooted.expected_garbage());
        assert!(garbage_nodes(&b, &analyze().unwrap()).is_empty());
        bork_ref_release_observation(observation);
        assert_eq!(garbage_nodes(&b, &analyze().unwrap()), m.expected_garbage());
        cleanup(&m, &b);
    });
}

#[test]
fn analysis_before_the_gate_opens_is_refused_and_membership_is_backfilled() {
    run(|| unsafe {
        let m = model(3, &[], &[0, 1, 2]);
        let b = build(&m);
        assert_eq!(analyze().unwrap_err(), PolicyError::NotInitialized, "an uninitialised D is not an empty snapshot");
        // Forward edges never open the gate.
        let mut b = b;
        handle_edge(&mut b, 0, 1);
        assert_eq!(analyze().unwrap_err(), PolicyError::NotInitialized);
        // The first backward lease does, and the three arenas created before it are members.
        handle_edge(&mut b, 2, 0);
        assert!(backward_seen());
        assert_membership_matches_scan();
        assert_eq!(analyze().unwrap().stats.members, 3);
        let late = dynamic(); // created after the gate: tracked from creation
        assert_membership_matches_scan();
        assert_eq!(analyze().unwrap().stats.members, 4);
        bork_arena_release_strong(late);
        assert_membership_matches_scan();
        for i in 0..3 {
            bork_arena_release_strong(b.nodes[i]);
        }
        assert_membership_matches_scan();
        for &(owner, slot) in &b.slots {
            if alive(b.nodes[owner]) {
                bork_ref_drop(slot);
            }
        }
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
        let a = analyze().unwrap();
        assert_eq!(a.stats.members, 2);
        assert!(a.garbage.is_empty());
        assert_eq!(analyze().unwrap().stats, a.stats, "a stale id does not change a repeated analysis");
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
        let r = analyze();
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
        assert!(analyze().unwrap().garbage.is_empty());
        assert_eq!(analyze().unwrap().stats.members, 2);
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
        assert_eq!(analyze().unwrap_err(), PolicyError::ScopedGarbage(id.as_usize()));
        // Mutation: a snapshot without scoped arenas reports success, which is exactly what must never happen.
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().remove(id));
        assert!(analyze().is_ok(), "mutated snapshot hides the scoped garbage");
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

/// A registry entry duplicating `owner`'s first entry (an extra trace edge) or removing it (a missing one).
unsafe fn corrupt_registry(owner: *mut c_void, how: &str) -> Option<DropEntry> {
    let id = ArenaId::from_token(owner);
    RUNTIME.with(|r| {
        let mut r = r.borrow_mut();
        let drops = &mut r.controls.get_mut(&id).unwrap().drops;
        match how {
            "extra" => {
                let e = &drops[0];
                drops.push(DropEntry { value: e.value, drop_fn: e.drop_fn, kind: e.kind, trace: e.trace });
                None
            }
            _ => Some(drops.remove(0)),
        }
    })
}

fn restore_registry(owner: *mut c_void, how: &str, removed: Option<DropEntry>) {
    let id = ArenaId::from_token(owner);
    RUNTIME.with(|r| {
        let mut r = r.borrow_mut();
        let drops = &mut r.controls.get_mut(&id).unwrap().drops;
        match removed {
            Some(e) => drops.insert(0, e),
            None => {
                assert_eq!(how, "extra");
                drops.pop();
            }
        }
    });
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
        let baseline = analyze().unwrap();
        // rc(1) = creator + 1 handle; one duplicate keeps internal <= rc, so only TE+ can notice it.
        let removed = corrupt_registry(b.nodes[0], "extra");
        let r = analyze();
        #[cfg(feature = "debug-runtime")]
        assert_eq!(r.unwrap_err(), PolicyError::LedgerMismatch { owner: b.nodes[0].addr() });
        #[cfg(not(feature = "debug-runtime"))]
        assert!(r.is_ok(), "without a ledger an over-count that stays below rc cannot be seen: {r:?}");
        restore_registry(b.nodes[0], "extra", removed);
        assert_eq!(analyze().unwrap().stats, baseline.stats);
        cleanup(&m, &b);
    });
}

#[test]
fn an_over_counting_trace_is_rejected_before_any_subtraction_underflows() {
    run(|| unsafe {
        // 1 is held only by the edge from 0 (creator released), so a duplicate of that edge makes internal > rc.
        let m = model(2, &[(0, 1), (1, 0)], &[0]);
        let b = build(&m);
        let removed = corrupt_registry(b.nodes[0], "extra");
        let e = analyze().unwrap_err();
        #[cfg(feature = "debug-runtime")]
        assert_eq!(e, PolicyError::LedgerMismatch { owner: b.nodes[0].addr() });
        #[cfg(not(feature = "debug-runtime"))]
        assert_eq!(e, PolicyError::Inconsistent { id: b.nodes[1].addr(), rc: 1, internal: 2 });
        restore_registry(b.nodes[0], "extra", removed);
        cleanup(&m, &b);
    });
}

#[cfg(feature = "debug-runtime")]
#[test]
fn a_missing_trace_edge_is_rejected_by_the_ledger() {
    run(|| unsafe {
        let (m, b) = corruption_fixture();
        let removed = corrupt_registry(b.nodes[0], "missing");
        assert_eq!(analyze().unwrap_err(), PolicyError::LedgerMismatch { owner: b.nodes[0].addr() });
        restore_registry(b.nodes[0], "missing", removed);
        assert!(analyze().is_ok());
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
        assert_eq!(garbage_nodes(&b, &analyze().unwrap()), truth);
        // Omitted edge: the target looks externally held, the cycle survives.
        let removed = corrupt_registry(b.nodes[0], "missing");
        assert_ne!(garbage_nodes(&b, &analyze().unwrap()), truth, "omitted edge");
        restore_registry(b.nodes[0], "missing", removed);
        // Duplicate edge: over-counting is an error, not a silently wrong garbage set.
        let removed = corrupt_registry(b.nodes[0], "extra");
        assert!(analyze().is_err(), "duplicate edge");
        restore_registry(b.nodes[0], "extra", removed);
        // Missing hidden root: the same omission through a StrongRoot entry.
        // Incomplete backfill: a pre-gate arena missing from D hides its edges.
        let id = ArenaId::from_token(b.nodes[1]);
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().remove(id));
        assert_ne!(garbage_nodes(&b, &analyze().unwrap()), truth, "incomplete membership");
        RUNTIME.with(|r| r.borrow_mut().policy.membership_mut().unwrap().insert(id));
        assert_eq!(garbage_nodes(&b, &analyze().unwrap()), truth);
        cleanup(&m, &b);
    });
}

#[test]
fn a_missing_strong_root_entry_changes_the_verdict() {
    run(|| unsafe {
        let mut m = model(2, &[(1, 0)], &[]);
        m.edges.push((0, 1, EdgeKind::Root));
        let b = build(&m);
        assert_eq!(garbage_nodes(&b, &analyze().unwrap()), m.expected_garbage());
        let id = ArenaId::from_token(b.nodes[0]);
        let pos = RUNTIME.with(|r| r.borrow().controls[&id].drops.iter().position(|e| e.kind == GlueKind::StrongRoot).unwrap());
        let e = RUNTIME.with(|r| r.borrow_mut().controls.get_mut(&id).unwrap().drops.remove(pos));
        #[cfg(not(feature = "debug-runtime"))]
        assert_ne!(garbage_nodes(&b, &analyze().unwrap()), m.expected_garbage(), "omitted StrongRoot");
        #[cfg(feature = "debug-runtime")]
        assert_eq!(analyze().unwrap_err(), PolicyError::LedgerMismatch { owner: b.nodes[0].addr() });
        RUNTIME.with(|r| r.borrow_mut().controls.get_mut(&id).unwrap().drops.insert(pos, e));
        assert!(analyze().is_ok());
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
            let got = match analyze() {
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
        let a = analyze().unwrap();
        assert_eq!(a.garbage.len(), n);
        assert_eq!((a.stats.members, a.stats.registry_entries, a.stats.visited_slots, a.stats.edges), (n, n, n, n));
        // A rooted tail keeps the whole ring live.
        bork_arena_retain_strong(b.nodes[n / 2]);
        assert!(analyze().unwrap().garbage.is_empty());
        bork_arena_release_strong(b.nodes[n / 2]);
        cleanup(&m, &b);
    });
}
