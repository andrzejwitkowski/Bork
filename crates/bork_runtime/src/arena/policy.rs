//! Policy T (RFC 0008 §9.3, issue #436): membership of the live dynamic arenas D and the count-rooted graph analysis.
//!
//! Analysis only. Nothing here changes a reference count, the registry or the arena graph, and nothing is dropped:
//! destroying the garbage set is `destroy_set` (M6c); the collector (M6d) drives both. The analysis reads the counted leases through
//! the one production enumeration (`crate::trace::for_each_lease`), so it sees exactly what the TE+ check sees.
//!
//! `trial[n] = rc(n) - internal(n)` (edges from the snapshot onto `n`, multiplicity preserved). Arenas with
//! `trial > 0` are held from outside the snapshot (observations, temporaries, lexical or external owners); everything
//! reachable from them over the snapshot's edges is live, and the rest is garbage.

use std::collections::HashMap;
use std::num::NonZeroUsize;

use super::{ArenaControl, ArenaId, ArenaMode, ArenaState, GlueKind, IN_DESTRUCTION};
use crate::trace::{for_each_lease, Lease};

/// Why an analysis refused to produce a garbage set. Every variant is reported before anything is destroyed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(feature = "debug-runtime"), allow(dead_code))] // the ledger variants are built only under debug-runtime
pub(super) enum PolicyError {
    /// The backward gate has not opened, so membership was never initialised: D is not known, not "empty".
    NotInitialized,
    /// A destruction is draining; its arenas are half torn down.
    InDestruction,
    /// A member that is not an Alive dynamic arena (membership is out of sync with the registry).
    StaleMember(usize),
    /// Debug: a live dynamic arena is missing from the snapshot (a backfill or `on_create` gap). Its edges would be
    /// invisible and its counts would look like external roots.
    IncompleteSnapshot { members: usize, live: usize },
    /// More members than a dense `u32` index can address.
    IndexOverflow,
    /// The trace reports more internal edges onto `id` than it has counted leases.
    Inconsistent { id: usize, rc: usize, internal: usize },
    /// A `DynamicScoped` arena would be garbage; scoped arenas die with their lexical parent, never by collection.
    ScopedGarbage(usize),
    /// Debug: the trace of `owner` differs from the ledger's leases of `owner` (TE+).
    LedgerMismatch { owner: usize },
    /// Debug: the ledger holds a different number of leases on `id` than its `strong_count`.
    CountMismatch { id: usize, rc: usize, ledger: usize },
}

/// Work done by one analysis, kept apart so the O(|D| + |E_D|) graph part is not mixed with the registry scan.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stats {
    /// |S|.
    pub members: usize,
    /// Registry entries scanned.
    pub registry_entries: usize,
    /// Slots `for_each_lease` inspected itself (`RefSlot`, `BufRefs`, `StrongRoot`), empty and uncounted ones included.
    pub visited_slots: usize,
    /// `Enum` entries: their glue scans fields we cannot measure, so only the entry count and the emitted edges are known.
    pub enum_entries: usize,
    /// Edges between members: |E_D|.
    pub edges: usize,
    /// Largest `Enum` scratch capacity (pairs) the enumeration needed.
    pub enum_scratch_peak: usize,
}

#[derive(Debug)]
pub(super) struct Analysis {
    /// `S - marked`, in unspecified order (membership order); callers that need an order sort it themselves.
    pub garbage: Vec<ArenaId>,
    pub stats: Stats,
}

/// RFC 0008 §9.1, reduced to what Policy T needs; R-pure / R-hybrid (#392) extend it.
pub(super) trait CyclePolicy {
    /// The backward gate just opened: collect the arenas that already exist.
    fn on_gate_open(&mut self, controls: &HashMap<ArenaId, ArenaControl>);
    fn on_create(&mut self, id: ArenaId, mode: ArenaMode);
    /// `id` leaves Alive. Called at the Alive -> Destroying transition, not when the control block is freed.
    fn on_destroy(&mut self, id: ArenaId);
    /// A counted lease on `id` was released and `id` is still Alive: some arena may have become unreachable (event E1).
    fn on_decrement_nonzero(&mut self, id: ArenaId);
    /// An external lease became an internal edge of `owner` without any count changing: a creator count consumed by
    /// `register_strong_root`, an in-flight handle adopted by a registered slot, a registered `Buf`/`Enum` (event E2).
    fn on_internalize(&mut self, owner: ArenaId);
    /// Whether a collection has anything to look at. Before the gate opens this is `false`: the graph is acyclic.
    fn has_pending(&self) -> bool;
    /// Takes the current batch of pending work. The collector calls this only after every blocking precondition has
    /// passed; work generated while the batch is destroyed accumulates into the next one.
    fn take_work(&mut self) -> u64;
    /// Read-only analysis of the frozen snapshot.
    fn collect(&self, controls: &HashMap<ArenaId, ArenaControl>) -> Result<Analysis, PolicyError>;
}

/// Static dispatch: the one policy there is.
pub(super) type ActivePolicy = TracingT;

fn is_dynamic(mode: ArenaMode) -> bool {
    matches!(mode, ArenaMode::DynamicFree | ArenaMode::DynamicScoped)
}

/// D: a dense vector plus an index map, so insert and `swap_remove` are O(1) and the snapshot needs no sorting.
#[derive(Default)]
pub(super) struct Membership {
    ids: Vec<ArenaId>,
    pos: HashMap<ArenaId, usize>,
}

impl Membership {
    pub(super) fn insert(&mut self, id: ArenaId) {
        let fresh = self.pos.insert(id, self.ids.len()).is_none();
        assert!(fresh, "arena {} is already a member", id.as_u64());
        self.ids.push(id);
    }

    pub(super) fn remove(&mut self, id: ArenaId) {
        let Some(i) = self.pos.remove(&id) else { return };
        self.ids.swap_remove(i);
        if let Some(&moved) = self.ids.get(i) {
            self.pos.insert(moved, i);
        }
    }

    #[cfg(test)]
    pub(super) fn ids(&self) -> &[ArenaId] {
        &self.ids
    }
}

/// Policy T. `members` is `None` until the backward gate opens: before that the counted-edge graph is acyclic
/// (§7.2) and no analysis is needed, and an uninitialised membership must never pass for a complete snapshot.
#[derive(Default)]
pub(super) struct TracingT {
    members: Option<Membership>,
    /// Events since the last `take_work`. Counted only after the gate: before it nothing can be a dead cycle (§7.2).
    work: u64,
}

impl TracingT {
    fn note_event(&mut self) {
        if self.members.is_some() {
            // No saturating arithmetic: a lost event would be a lost candidate. 2^64 events cannot happen in practice.
            self.work = self.work.checked_add(1).expect("collector work overflow");
        }
    }

    #[cfg(test)]
    pub(super) fn work(&self) -> u64 {
        self.work
    }

    #[cfg(test)]
    pub(super) fn membership(&self) -> Option<&Membership> {
        self.members.as_ref()
    }

    #[cfg(test)]
    pub(super) fn membership_mut(&mut self) -> Option<&mut Membership> {
        self.members.as_mut()
    }
}

impl CyclePolicy for TracingT {
    fn on_gate_open(&mut self, controls: &HashMap<ArenaId, ArenaControl>) {
        if self.members.is_some() {
            return;
        }
        let mut m = Membership::default();
        for (&id, c) in controls {
            if c.state == ArenaState::Alive && is_dynamic(c.mode) {
                m.insert(id);
            }
        }
        self.members = Some(m);
        // The lease that flipped the gate may itself close a cycle among arenas that existed before it (event E3); they
        // produced no events while the gate was off.
        self.work = 1;
    }

    fn on_create(&mut self, id: ArenaId, mode: ArenaMode) {
        if let (Some(m), true) = (self.members.as_mut(), is_dynamic(mode)) {
            m.insert(id);
        }
    }

    fn on_destroy(&mut self, id: ArenaId) {
        if let Some(m) = self.members.as_mut() {
            m.remove(id);
        }
    }

    fn on_decrement_nonzero(&mut self, _id: ArenaId) {
        self.note_event();
    }

    fn on_internalize(&mut self, _owner: ArenaId) {
        self.note_event();
    }

    fn has_pending(&self) -> bool {
        self.members.is_some() && self.work > 0
    }

    fn take_work(&mut self) -> u64 {
        std::mem::take(&mut self.work)
    }

    fn collect(&self, controls: &HashMap<ArenaId, ArenaControl>) -> Result<Analysis, PolicyError> {
        let members = self.members.as_ref().ok_or(PolicyError::NotInitialized)?;
        if IN_DESTRUCTION.get() {
            return Err(PolicyError::InDestruction);
        }
        analyze(members, controls)
    }
}

fn analyze(members: &Membership, controls: &HashMap<ArenaId, ArenaControl>) -> Result<Analysis, PolicyError> {
    let n = members.ids.len();
    // Every dense index below is `< n`, so this one check makes the later `as u32` casts lossless.
    u32::try_from(n).map_err(|_| PolicyError::IndexOverflow)?;
    let mut stats = Stats { members: n, ..Stats::default() };
    // One pass over the registry: the whole edge list. Targets outside the snapshot (lexical, root, dead, destroying)
    // are not internal edges; their leases are simply not subtracted from anything.
    let mut ctls: Vec<&ArenaControl> = Vec::with_capacity(n);
    let mut edges: Vec<(u32, u32)> = Vec::new();
    let mut scratch: Vec<(usize, usize)> = Vec::new();
    for (i, &id) in members.ids.iter().enumerate() {
        let c = controls
            .get(&id)
            .filter(|c| c.state == ArenaState::Alive && is_dynamic(c.mode))
            .ok_or(PolicyError::StaleMember(id.as_usize()))?;
        ctls.push(c);
        #[cfg(feature = "debug-runtime")]
        let mut traced = Vec::new();
        for e in &c.drops {
            stats.registry_entries += 1;
            stats.enum_entries += usize::from(e.kind == GlueKind::Enum);
            // SAFETY: an Alive arena's registry entries point at initialized values that live as long as the entry.
            stats.visited_slots += unsafe {
                for_each_lease(e, &mut scratch, &mut |lease| {
                    let (target, _slot) = match lease {
                        Lease::Handle { slot, target } => (target, Some(slot)),
                        Lease::Root { target } => (target, None),
                    };
                    #[cfg(feature = "debug-runtime")]
                    {
                        let kind = if _slot.is_some() { crate::arena::debug::ledger::Kind::Handle } else { crate::arena::debug::ledger::Kind::Root };
                        traced.push((_slot, target, kind));
                    }
                    if let Some(&j) = NonZeroUsize::new(target).and_then(|t| members.pos.get(&ArenaId(t))) {
                        edges.push((i as u32, j as u32));
                    }
                })
            };
            stats.enum_scratch_peak = stats.enum_scratch_peak.max(scratch.capacity());
        }
        #[cfg(feature = "debug-runtime")]
        {
            // Debug-only ledger comparison (hash lookups and sorts per owner), also outside the O(|D| + |E_D|) bound.
            // TE+ (RFC 0008 §11.1): the full owner/slot/target/kind multiset must equal the independent ledger, and the
            // ledger's cardinality per target must equal `strong_count`; `trial >= 0` alone proves neither.
            traced.sort_unstable();
            if traced != crate::arena::debug::ledger::leases_of(id.as_usize()) {
                return Err(PolicyError::LedgerMismatch { owner: id.as_usize() });
            }
            let ledger = crate::arena::debug::ledger::cardinality(id.as_usize());
            if ledger != c.strong_count {
                return Err(PolicyError::CountMismatch { id: id.as_usize(), rc: c.strong_count, ledger });
            }
        }
    }
    stats.edges = edges.len();
    // Debug-only registry scan (O(controls)), outside the graph-analysis bound: members are unique and each was verified
    // Alive and dynamic above, so equal counts mean the snapshot is complete.
    #[cfg(feature = "debug-runtime")]
    {
        let live = controls.values().filter(|c| c.state == ArenaState::Alive && is_dynamic(c.mode)).count();
        if live != n {
            return Err(PolicyError::IncompleteSnapshot { members: n, live });
        }
    }

    // trial[n] = rc(n) - internal(n); an over-counting trace is rejected here, before anything else happens.
    let mut internal = vec![0usize; n];
    for &(_, dst) in &edges {
        let slot = &mut internal[dst as usize];
        *slot = slot.checked_add(1).ok_or(PolicyError::IndexOverflow)?;
    }
    let mut stack: Vec<u32> = Vec::new();
    let mut marked = vec![false; n];
    for (i, c) in ctls.iter().enumerate() {
        let trial = c
            .strong_count
            .checked_sub(internal[i])
            .ok_or(PolicyError::Inconsistent { id: members.ids[i].as_usize(), rc: c.strong_count, internal: internal[i] })?;
        if trial > 0 {
            marked[i] = true;
            stack.push(i as u32);
        }
    }

    // CSR adjacency (counting sort), then an iterative mark: no recursion, each edge is followed once.
    let mut start = vec![0usize; n + 1];
    for &(src, _) in &edges {
        start[src as usize + 1] += 1;
    }
    for i in 0..n {
        start[i + 1] += start[i];
    }
    let mut fill = start.clone();
    let mut adj = vec![0u32; edges.len()];
    for &(src, dst) in &edges {
        adj[fill[src as usize]] = dst;
        fill[src as usize] += 1;
    }
    while let Some(v) = stack.pop() {
        for &w in &adj[start[v as usize]..start[v as usize + 1]] {
            if !std::mem::replace(&mut marked[w as usize], true) {
                stack.push(w);
            }
        }
    }

    let mut garbage = Vec::new();
    for (i, &m) in marked.iter().enumerate() {
        if !m {
            if ctls[i].mode == ArenaMode::DynamicScoped {
                return Err(PolicyError::ScopedGarbage(members.ids[i].as_usize()));
            }
            garbage.push(members.ids[i]);
        }
    }
    Ok(Analysis { garbage, stats })
}

/// Runs the analysis on the thread's runtime. A test and (later) collector entry.
pub(super) fn analyze_now() -> Result<Analysis, PolicyError> {
    super::RUNTIME.with(|r| {
        let r = r.borrow();
        CyclePolicy::collect(&r.policy, &r.controls)
    })
}
