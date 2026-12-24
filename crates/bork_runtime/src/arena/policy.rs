//! Policy T (RFC 0008 §9.3, issue #436) and Policy R / R-hybrid (RFC 0008 §9.2, §9.4, issue #392): membership of the
//! live dynamic arenas D and count-rooted graph analysis (full D for T / Full, `ForwardClosure(alive(batch))` for
//! Incremental).
//!
//! Analysis only. Nothing here changes a reference count, the registry or the arena graph, and nothing is dropped:
//! destroying the garbage set is `destroy_set` (M6c); the collector (M6d) drives both. The analysis reads the counted leases through
//! the one production enumeration (`crate::trace::for_each_lease`), so it sees exactly what the TE+ check sees.
//!
//! `trial[n] = rc(n) - internal(n)` (edges from the snapshot onto `n`, multiplicity preserved). Arenas with
//! `trial > 0` are held from outside the snapshot (observations, temporaries, lexical or external owners); everything
//! reachable from them over the snapshot's edges is live, and the rest is garbage.

use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::num::NonZeroUsize;

use super::collector;
use super::epoch::GraphEpochToken;
use super::gc_config::GcMode;
use super::{ArenaControl, ArenaId, ArenaMode, ArenaState, GlueKind, InternalMax, IN_DESTRUCTION};
use crate::refs::counted_edge;
use crate::trace::{covered_slot, for_each_lease, scan_cost, Lease};

/// Soft threshold on buffered candidates that requests a Full collection without dropping any candidate.
/// ponytail: tune in #394.
pub(super) const CANDIDATE_CAP: usize = 1024;
/// Most arenas whose count may differ from the certificate's baseline (RFC 0008 §9.6).
pub(super) const CERT_DELTA_CAP: usize = 1024;
/// Changed arenas a certificate tracks without hashing.
const FEW: usize = 8;
/// After this many certificates in a row without a hit, one is taken only where it is likely to pay (`Memo::certify`).
const UNUSED_LIMIT: u32 = 8;
/// ... and at every such analysis regardless, so that a changed program is noticed.
const PROBE_EVERY: u32 = 16;
/// What one propagation may spend (RFC 0008 §9.7): this many units, and so many more per candidate without a root of its own.
/// A unit is a registry entry looked at or a slot read. Empirical (#511).
pub(super) const PROPAGATION_BASE_BUDGET: usize = 64;
pub(super) const PROPAGATION_BUDGET_PER_MISS: usize = 32;
/// Registry entries of the owner that one check of the owner hint looks at, newest first (§9.7, #512).
pub(super) const HINT_ENTRY_CAP: usize = 32;
/// The most units one check costs: the owner, the entries and the slot.
#[cfg(test)]
pub(super) const HINT_MAX_UNITS: usize = HINT_ENTRY_CAP + 2;
/// Heuristic multiplier for R-hybrid's sampled budget (`budget = HYBRID_BETA * (|D| + |E_D|)` at last Full).
/// ponytail: tune in #394.
const HYBRID_BETA: u64 = 1;

/// Members up to which a step of four may take the table of S: 65,536 places. So S has at most 32,768 places of 17 bytes (544 KiB) more than a table that
/// doubles (#518). That bounds the capacity, not the memory of the process: while a table moves, the old and the new one exist side by side, as they do when it
/// doubles, and the allocator may keep what is given back.
const FOURFOLD_UP_TO: usize = 65_536 / 8 * 7;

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

/// Work done by one analysis, kept apart so the O(|S| + |E_S|) graph part is not mixed with the registry scan.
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
    /// Edges between members of S: |E_S|.
    pub edges: usize,
    /// Largest `Enum` scratch capacity (pairs) the enumeration needed.
    pub enum_scratch_peak: usize,
}

/// Order-independent, probabilistic identity of the *set of arenas* S. Equal identities say nothing about edges,
/// counts or reachability, so it cannot justify skipping an analysis (#498).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SetIdentity {
    pub members: usize,
    pub hash_lo: u64,
    pub hash_hi: u64,
}

impl SetIdentity {
    fn add(&mut self, id: ArenaId) {
        // splitmix64 finalizer with two unrelated offsets.
        fn mix(mut x: u64) -> u64 {
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ (x >> 31)
        }
        self.members += 1;
        self.hash_lo = self.hash_lo.wrapping_add(mix(id.as_u64().wrapping_add(0x9e37_79b9_7f4a_7c15)));
        self.hash_hi = self.hash_hi.wrapping_add(mix(id.as_u64().wrapping_add(0x6a09_e667_f3bc_c909)));
    }
}

#[derive(Debug)]
pub(super) struct Analysis {
    /// `S - marked`, in unspecified order (membership order); callers that need an order sort it themselves.
    pub garbage: Vec<ArenaId>,
    pub stats: Stats,
    /// Incremental: live ids in the input batch, before the closure grows it. Full: 0. Outside `Stats` so that the
    /// struct `charge` takes by value stays as it was.
    pub seeds: usize,
    /// Fingerprint of S, computed only when timing is on (telemetry, never a decision input). Kept out of `Stats`:
    /// growing that struct cost cycles in the collection hot path (#498).
    pub identity: Option<SetIdentity>,
    /// The arenas a truncated closure stopped at (RFC 0008 §9.7, Theorem F), for the oracle.
    #[cfg(any(test, feature = "debug-runtime"))]
    pub boundary: Vec<ArenaId>,
}

/// Local work batch taken from the policy for one collection run.
#[derive(Debug)]
pub(super) enum Batch {
    Full,
    /// Candidate buffer detached from `Trial::next` with its `pos` index intact.
    Incremental(Membership),
}

/// RFC 0008 §9.1: shared contract implemented by Policy T, R-pure and R-hybrid (#392).
pub(super) trait CyclePolicy {
    /// The backward gate just opened: collect the arenas that already exist. Returns whether work was seeded.
    fn on_gate_open(&mut self, controls: &HashMap<ArenaId, ArenaControl>) -> bool;
    fn on_create(&mut self, id: ArenaId, mode: ArenaMode);
    /// `id`, a member of D, leaves Alive. Called at the Alive -> Destroying transition, not when the control block is freed.
    fn on_destroy(&mut self, id: ArenaId);
    /// A counted lease on `id` was released and `id`, an arena of this `mode`, is still Alive: some arena may have become unreachable (event E1).
    /// Returns whether the policy accepted the event into the current generation.
    fn on_decrement_nonzero(&mut self, id: ArenaId, mode: ArenaMode) -> bool;
    /// An external lease became an internal edge of `owner` without any count changing: a creator count consumed by
    /// `register_strong_root`, an in-flight handle adopted by a registered slot, a registered `Buf`/`Enum` (event E2).
    /// `owner` is Alive and of this `mode`. Returns whether the policy accepted the event into the current generation.
    fn on_internalize(&mut self, owner: ArenaId, mode: ArenaMode) -> bool;
    /// Whether a collection has anything to look at. Before the gate opens this is `false`: the graph is acyclic.
    fn has_pending(&self) -> bool;
    /// Takes the current batch of pending work. The collector calls this only after every blocking precondition has
    /// passed; work generated while the batch is destroyed accumulates into the next one.
    fn take_work(&mut self, force_full: bool) -> Batch;
    /// Read-only analysis of the frozen snapshot (consumes `batch` so Incremental reuses its `pos` map). `truncate`: an `Incremental` may stop at
    /// arenas with a root of their own (RFC 0008 §9.7); a `Full` never does.
    fn collect(&self, controls: &HashMap<ArenaId, ArenaControl>, batch: Batch, truncate: bool, identify: bool) -> Result<Analysis, PolicyError>;
    /// Updates policy accounting once after a successful analysis, before `destroy_set`.
    fn charge(&mut self, full: bool, stats: Stats);
}

/// Static dispatch: T, R-pure and R-hybrid share `TracingT` (with an optional `Trial` state for R).
pub(super) type ActivePolicy = TracingT;

pub(super) fn is_dynamic(mode: ArenaMode) -> bool {
    matches!(mode, ArenaMode::DynamicFree | ArenaMode::DynamicScoped)
}

/// D (and the candidate buffer in R): a dense vector plus an index map, so insert and `swap_remove` are O(1) and the
/// snapshot needs no sorting.
#[derive(Default, Clone, Debug)]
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

    pub(super) fn swap(&mut self, i: usize, j: usize) {
        if i != j {
            self.ids.swap(i, j);
            self.pos.insert(self.ids[i], i);
            self.pos.insert(self.ids[j], j);
        }
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.pos.capacity()
    }

    /// Room for one more member of S. Nothing says how large S will get, so its table grows, but in steps of four: that moves the members a third as often as
    /// the steps of two the map takes by itself, which it still does beyond `FOURFOLD_UP_TO`.
    #[inline]
    pub(super) fn make_room(&mut self) {
        let len = self.ids.len();
        if len == self.pos.capacity() && len <= FOURFOLD_UP_TO / 4 {
            self.pos.reserve(3 * len);
        }
    }

    /// Every id once, at the index the map gives.
    #[cfg(test)]
    pub(super) fn is_exact(&self) -> bool {
        self.ids.len() == self.pos.len() && self.ids.iter().enumerate().all(|(i, id)| self.pos.get(id) == Some(&i))
    }

    #[cfg(test)]
    pub(super) fn ids(&self) -> &[ArenaId] {
        &self.ids
    }
}

/// The control of `id` if the arena is in D: Alive and dynamic.
///
/// **`members` holds the same arenas** once the gate is open; whether it is open only `members` itself says. The gate fills it from the controls, in one
/// borrow. A new arena joins in the borrow that inserts its control. The mode never changes, and an arena leaves in the step that ends its life:
/// `destroy_control` marks it Destroying and then takes it out, `destroy_set` the other way round, and between the two nothing asks. So membership is read
/// from a control that is at hand, not looked up in D. D itself stays for `Full`, which needs its order and index. The debug runtime compares the two at
/// every event and end of an arena (`check_member`) and, at every analysis, for all of D.
fn in_d<'a>(controls: &'a HashMap<ArenaId, ArenaControl>, id: &ArenaId) -> Option<&'a ArenaControl> {
    controls.get(id).filter(|c| c.state == ArenaState::Alive && is_dynamic(c.mode))
}

/// Lemma W: more leases than D can hold.
fn rooted(c: &ArenaControl) -> bool {
    c.internal_max.get().is_some_and(|bound| c.strong_count > bound)
}

/// Whether a truncated closure stops at `c`, a member of D (RFC 0008 §9.7).
#[inline(always)]
fn is_boundary(c: &ArenaControl) -> bool {
    #[cfg(test)]
    if super::tests_hooks::FALSE_BOUNDARY.get() {
        return true;
    }
    rooted(c)
}

/// Whether the owner hint shows an edge from an arena with a root onto its target, a candidate in D without one (Lemmas H and H', §9.7).
/// The slot is read only once an entry of the live owner covers it, so whatever the hint says is harmless. A hint without an edge is dropped.
fn check_hint(controls: &HashMap<ArenaId, ArenaControl>, hint: &mut OwnerHint, p: &mut Pruned) -> bool {
    #[cfg(test)]
    if super::tests_hooks::HINT_DISABLED.get() || super::tests_hooks::PROPAGATION_DISABLED.get() {
        return false;
    } else if super::tests_hooks::FALSE_HINT.get() {
        (p.hint_attempts, p.hint_hits) = (1, 1);
        return true;
    }
    p.hint_attempts = 1;
    p.hint_units = 1;
    let owner = NonZeroUsize::new(hint.owner).and_then(|id| in_d(controls, &ArenaId(id)));
    let miss = match owner {
        None => HintMiss::OwnerGone,
        Some(c) if !rooted(c) => HintMiss::OwnerUnproven,
        Some(c) => {
            let entries = c.drops();
            let slot = entries.iter().rev().take(HINT_ENTRY_CAP).find_map(|e| {
                p.hint_units += 1;
                // SAFETY: an Alive arena's registry entries point at initialized values that live as long as the entry.
                unsafe { covered_slot(e, hint.slot) }
            });
            match slot {
                None if entries.len() > HINT_ENTRY_CAP => HintMiss::Limit,
                None => HintMiss::NotFound,
                Some(slot) => {
                    p.hint_units += 1;
                    // SAFETY: a covered slot is an initialized handle.
                    if unsafe { counted_edge(slot) }.is_some_and(|(_, t)| t == hint.target) {
                        p.hint_hits = 1;
                        return true;
                    }
                    HintMiss::OtherTarget
                }
            }
        }
    };
    p.hint_misses[miss as usize] = 1;
    if miss != HintMiss::OwnerUnproven {
        *hint = OwnerHint::default();
    }
    false
}

impl Membership {
    /// Moves the candidates proven live to the front and returns their number: first `hinted`, the index of the one the owner hint proves, and those
    /// with a root, then what they reach through candidates (Lemma B). The front is also the queue, so nothing is allocated and each arena is scanned
    /// at most once. Stopping anywhere is sound: every arena in front is proven when it gets there.
    #[inline(never)]
    fn prove(&mut self, controls: &HashMap<ArenaId, ArenaControl>, hinted: Option<usize>, p: &mut Pruned) -> usize {
        let mut proven = 0;
        if let Some(i) = hinted {
            self.swap(i, 0);
            proven = 1;
        }
        for i in proven..self.ids.len() {
            if in_d(controls, &self.ids[i]).is_some_and(rooted) {
                self.swap(i, proven);
                proven += 1;
            }
        }
        #[cfg(test)]
        if super::tests_hooks::PROPAGATION_DISABLED.get() {
            return proven;
        }
        let (all, misses) = (p.checked as usize, (p.checked - p.hits) as usize);
        // A batch has at most `CANDIDATE_CAP` ids here: above it a `Full` is due. The hint has spent `HINT_MAX_UNITS` at most.
        let budget = PROPAGATION_BASE_BUDGET + PROPAGATION_BUDGET_PER_MISS * misses - p.hint_units as usize;
        let mut left = budget;
        // Only `Enum` glue writes to it, and that is never traced here.
        let mut scratch = Vec::new();
        let mut next = 0;
        #[cfg(test)]
        if super::tests_hooks::FALSE_PROOF.get() {
            proven += 1;
        }
        'scan: while next < proven {
            let entries = controls[&self.ids[next]].drops();
            next += 1;
            for e in entries {
                if left == 0 || proven == all {
                    break 'scan;
                }
                // SAFETY: an Alive arena's registry entries point at initialized values that live as long as the entry.
                let Some(cost) = unsafe { scan_cost(e) }.filter(|&cost| cost <= left) else {
                    left -= 1;
                    continue;
                };
                left -= cost;
                // SAFETY: as above.
                let _visited = unsafe {
                    for_each_lease(e, &mut scratch, &mut |lease| {
                        let (Lease::Handle { target, .. } | Lease::Root { target }) = lease;
                        let Some(id) = NonZeroUsize::new(target).map(ArenaId) else { return };
                        if let Some(&at) = self.pos.get(&id) {
                            if at >= proven && in_d(controls, &id).is_some() {
                                self.swap(at, proven);
                                proven += 1;
                            }
                        }
                    })
                };
                debug_assert!(_visited <= cost);
                #[cfg(test)]
                super::tests_hooks::PROPAGATION_TRACED.with(|t| t.set((t.get().0 + 1, t.get().1 + _visited)));
            }
        }
        p.propagated = proven as u64 - p.hits - p.hint_hits;
        p.units = (budget - left) as u64;
        p.propagations = 1;
        p.propagation_misses = misses as u64;
        proven
    }
}

/// Why a generation could not be settled by the certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Miss {
    /// No certificate since the last real analysis.
    None,
    /// The graph changed.
    Epoch,
    /// Some arena has fewer leases than its baseline.
    Below,
    /// More than `CERT_DELTA_CAP` arenas differed from their baseline.
    Overflow,
}

/// Liveness certificate (RFC 0008 §9.6): at the token's graph all of D was live. While the graph is unchanged and no arena
/// has fewer leases than then, Theorem C says there is still no garbage.
#[derive(Debug)]
pub(super) struct Memo {
    cert: Result<GraphEpochToken, Miss>,
    /// Counts at certification, only of the arenas whose count differs now. Meaningless without a certificate.
    /// Up to `FEW` of them are in `few`, searched linearly: a certificate often dies within a few operations, and hashing
    /// those showed up in `op_ref_update`. Beyond that all are in `many`; one of the two is always empty.
    few: Vec<(ArenaId, usize)>,
    many: HashMap<ArenaId, usize>,
    /// Analyses that could certify since the last hit.
    unused: u32,
    /// The graph of the last such analysis.
    analysed: Option<GraphEpochToken>,
    /// Arenas in the baseline that have fewer leases than it says.
    below: usize,
}

impl Default for Memo {
    fn default() -> Self {
        Self { cert: Err(Miss::None), few: Vec::new(), many: HashMap::new(), unused: 0, analysed: None, below: 0 }
    }
}

impl Memo {
    /// A complete real analysis that started at `token` found no garbage. Taking a certificate is optional, and tracking
    /// one that the next change of the graph voids is pure cost: a program that keeps voiding them gets the next one once
    /// two analyses in a row see the same graph.
    pub(super) fn certify(&mut self, token: GraphEpochToken) {
        let unchanged = self.analysed.replace(token) == Some(token);
        self.unused = self.unused.saturating_add(1);
        if self.unused > UNUSED_LIMIT && !unchanged && self.unused % PROBE_EVERY != 0 {
            self.cert = Err(Miss::None);
            return;
        }
        self.few.clear();
        self.many.clear();
        self.below = 0;
        self.cert = Ok(token);
    }

    /// Drops the certificate and nothing else: no candidate, generation or requested Full is touched.
    pub(super) fn invalidate(&mut self) {
        self.cert = Err(Miss::None);
    }

    /// The count of `id` went from `before` to `after`. Out of line: a retain or release without a certificate must not
    /// pay for the map code (#500).
    #[inline(never)]
    pub(super) fn note_rc(&mut self, id: ArenaId, before: usize, after: usize) {
        let Ok(token) = self.cert else { return };
        if !token.is_current() {
            self.cert = Err(Miss::Epoch);
            return;
        }
        if before == after {
            return;
        }
        let base = if let Some(i) = self.few.iter().position(|e| e.0 == id) {
            let base = self.few[i].1;
            if after == base {
                self.few.swap_remove(i);
            }
            base
        } else if self.many.is_empty() && self.few.len() < FEW {
            // The first change since certification: the count so far is the baseline.
            self.few.push((id, before));
            before
        } else {
            self.many.extend(self.few.drain(..));
            let full = self.many.len() >= CERT_DELTA_CAP;
            match self.many.entry(id) {
                Entry::Occupied(e) => {
                    let base = *e.get();
                    if after == base {
                        e.remove();
                    }
                    base
                }
                Entry::Vacant(_) if full => {
                    self.cert = Err(Miss::Overflow);
                    return;
                }
                Entry::Vacant(e) => *e.insert(before),
            }
        };
        match (before < base, after < base) {
            (false, true) => self.below += 1,
            (true, false) => self.below -= 1,
            _ => {}
        }
    }

    /// `Ok` proves that D has no garbage at the stable point `token` was taken.
    pub(super) fn check(&mut self, token: GraphEpochToken) -> Result<(), Miss> {
        if self.cert? != token {
            self.cert = Err(Miss::Epoch);
            return Err(Miss::Epoch);
        }
        if self.below > 0 {
            return Err(Miss::Below);
        }
        self.unused = 0;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn state(&self) -> (Result<GraphEpochToken, Miss>, usize, usize) {
        (self.cert, self.few.len() + self.many.len(), self.below)
    }

    #[cfg(test)]
    pub(super) fn baseline_capacity(&self) -> usize {
        self.many.capacity()
    }
}

/// Per-policy state for R-pure (`hybrid = false`) and R-hybrid (`hybrid = true`).
#[derive(Default)]
struct Trial {
    hybrid: bool,
    /// Deduplicated candidate buffer (`pos` plays the role of the `buffered` bit). Dead tokens remain until `take_work`.
    next: Membership,
    /// Soft-cap overflow request for a Full collection; never drops entries from `next`.
    full_requested: bool,
    /// Accumulated `|S| + |E_S|` across executed Incremental runs since the last executed Full.
    spent: u64,
    /// Sampled heuristic budget `HYBRID_BETA * (|D| + |E_D|)` from the last executed Full (0 before the first Full).
    budget: u64,
    memo: Memo,
}

impl Trial {
    fn full_due(&self) -> bool {
        self.full_requested || (self.hybrid && self.spent > self.budget)
    }
}

/// Where the domain last saw an edge onto `target` being stored: slot `slot` of arena `owner` (RFC 0008 §9.7). Target 0 is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OwnerHint {
    pub owner: usize,
    pub slot: usize,
    pub target: usize,
}

impl OwnerHint {
    /// A counted handle on `target` was stored. An older owner of the same target stays: a container is usually older than the nodes that link to
    /// each other. Only a heuristic, no proof depends on it.
    #[inline(always)]
    pub(super) fn record(&mut self, owner: usize, slot: usize, target: usize) {
        if self.target != target || self.owner >= owner {
            *self = Self { owner, slot, target };
        }
    }
}

/// Why a hint proved nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HintMiss {
    /// The owner is not a live arena of D.
    OwnerGone,
    /// The owner is not proven live.
    OwnerUnproven,
    /// No entry of the owner covers the slot.
    NotFound,
    /// None of the newest `HINT_ENTRY_CAP` entries covers it.
    Limit,
    /// The slot holds no counted handle on the target.
    OtherTarget,
}

/// What `prune` saw in one batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Pruned {
    pub original: u64,
    /// Candidates still in D; the rest died after they were buffered.
    pub checked: u64,
    /// Candidates with a root of their own.
    pub hits: u64,
    /// Checked candidates whose `internal_max` is unknown.
    pub unknown: u64,
    /// Candidates without one that a path inside the batch proves live.
    pub propagated: u64,
    /// Units the scan spent, whether scans ran, and the candidates that set their budget.
    pub units: u64,
    pub propagations: u64,
    pub propagation_misses: u64,
    /// Whether the owner hint was checked, and what it cost; a hit proves one candidate, counted neither in `hits` nor in `propagated`.
    pub hint_attempts: u64,
    pub hint_hits: u64,
    pub hint_units: u64,
    /// Indexed by `HintMiss`.
    pub hint_misses: [u64; 5],
}

impl Pruned {
    /// Nothing but candidates proven live and ids of arenas that are gone.
    pub(super) fn settles(&self) -> bool {
        self.checked > 0 && self.hits + self.hint_hits + self.propagated == self.checked
    }
}

/// Per-policy state inside `TracingT`: T counts events; R-pure / R-hybrid buffer candidates.
enum PolicyState {
    /// Events since the last `take_work` (Policy T). Counted only after the gate: before it nothing can be a dead cycle (§7.2).
    Tracing { work: u64 },
    /// State for R-pure (`hybrid = false`) and R-hybrid (`hybrid = true`).
    Trial(Trial),
}

impl Default for PolicyState {
    fn default() -> Self {
        Self::Tracing { work: 0 }
    }
}

/// Policy T, R-pure and R-hybrid behind static dispatch. `members` is `None` until the backward gate opens:
/// before that the counted-edge graph is acyclic (§7.2) and no analysis is needed, and an uninitialised membership
/// must never pass for a complete snapshot.
#[derive(Default)]
pub(super) struct TracingT {
    members: Option<Membership>,
    state: PolicyState,
}

impl TracingT {
    pub(super) fn new(mode: GcMode) -> Self {
        let state = match mode {
            GcMode::Off | GcMode::Tracing => PolicyState::Tracing { work: 0 },
            GcMode::Rc | GcMode::RcHybrid => PolicyState::Trial(Trial { hybrid: mode == GcMode::RcHybrid, ..Trial::default() }),
        };
        Self { state, ..Self::default() }
    }

    /// The certificate; R policies only.
    pub(super) fn memo(&mut self) -> Option<&mut Memo> {
        match &mut self.state {
            PolicyState::Tracing { .. } => None,
            PolicyState::Trial(r) => Some(&mut r.memo),
        }
    }

    /// A strong count changed. Every write of a count must reach this or change the graph epoch (RC-COVERAGE, §9.6).
    /// Touches the certificate only: no work is queued, so there is nothing to publish (`collector::sync_pending_of`).
    #[inline]
    pub(super) fn note_rc(&mut self, id: ArenaId, before: usize, after: usize) {
        if let PolicyState::Trial(Trial { memo, .. }) = &mut self.state {
            if memo.cert.is_ok() {
                memo.note_rc(id, before, after);
            }
        }
    }

    /// The certificate or `prune` settled the pending generation: consumes its work without charging any (§9.4: `spent` and `budget`
    /// describe analyses that ran).
    pub(super) fn consume_settled(&mut self) {
        if let PolicyState::Trial(r) = &mut self.state {
            r.next = Membership::default();
            r.full_requested = false;
        }
    }

    /// Whether the pending generation is one `take_work` would settle by `Full`.
    pub(super) fn full_due(&self) -> bool {
        matches!(&self.state, PolicyState::Trial(r) if r.full_due())
    }

    /// Drops the candidates that are provably live (RFC 0008 §9.7): those with a lease from outside D, the one an edge found by the owner
    /// hint proves, and those a path of candidates connects to one. All that a live arena reaches is live, so the others still cover every dead arena. O(batch) and the budget of
    /// `prove`. Call it only at a stable safepoint. If no candidate in D is left, the caller consumes the batch (`Pruned::settles`).
    pub(super) fn prune(&mut self, controls: &HashMap<ArenaId, ArenaControl>, hint: &mut OwnerHint) -> Pruned {
        let mut p = Pruned::default();
        let PolicyState::Trial(r) = &mut self.state else { return p };
        p.original = r.next.ids.len() as u64;
        // A candidate that died since is left to `collect`.
        let mut target = None;
        for (i, c) in r.next.ids.iter().enumerate().filter_map(|(i, id)| Some((i, in_d(controls, id)?))) {
            p.checked += 1;
            if rooted(c) {
                p.hits += 1;
            } else if c.arena_id.as_usize() == hint.target {
                target = Some(i);
            }
            p.unknown += u64::from(c.internal_max == InternalMax::UNKNOWN);
        }
        let hinted = target.filter(|_| check_hint(controls, hint, &mut p));
        if p.hits + p.hint_hits > 0 && !p.settles() {
            let proven = r.next.prove(controls, hinted, &mut p);
            if !p.settles() {
                // Reverse order keeps `swap_remove` from moving a proven id into `i`.
                for i in (0..proven).rev() {
                    r.next.remove(r.next.ids[i]);
                }
            }
        }
        p
    }

    /// The control of `id` puts it in D (`member`) or outside: D must say the same.
    #[cfg(any(test, feature = "debug-runtime"))]
    pub(super) fn check_member(&self, id: ArenaId, member: bool) {
        let Some(d) = &self.members else { return };
        #[cfg(test)]
        let hashes = super::tests_hooks::HASHES.get();
        assert_eq!(d.pos.contains_key(&id), member, "D and the control of arena {} disagree", id.as_u64());
        // Not a lookup of the runtime the tests count.
        #[cfg(test)]
        super::tests_hooks::HASHES.set(hashes);
    }

    /// `id` is Alive, so its mode says whether it is in D.
    fn note(&mut self, id: ArenaId, mode: ArenaMode) -> bool {
        if self.members.is_none() {
            return false;
        }
        let member = is_dynamic(mode);
        #[cfg(any(test, feature = "debug-runtime"))]
        self.check_member(id, member);
        match &mut self.state {
            PolicyState::Tracing { work } => {
                // No saturating arithmetic: a lost event would be a lost candidate. 2^64 events cannot happen in practice.
                *work = work.checked_add(1).expect("collector work overflow");
                true
            }
            PolicyState::Trial(rc) => {
                if !member {
                    return false;
                }
                if !rc.next.pos.contains_key(&id) {
                    rc.next.insert(id);
                }
                if rc.next.ids.len() > CANDIDATE_CAP {
                    rc.full_requested = true;
                }
                true
            }
        }
    }

    #[cfg(test)]
    pub(super) fn work(&self) -> u64 {
        match &self.state {
            PolicyState::Tracing { work } => *work,
            PolicyState::Trial(_) => 0,
        }
    }

    #[cfg(test)]
    pub(super) fn membership(&self) -> Option<&Membership> {
        self.members.as_ref()
    }

    #[cfg(test)]
    pub(super) fn membership_mut(&mut self) -> Option<&mut Membership> {
        self.members.as_mut()
    }

    #[cfg(any(test, feature = "debug-runtime"))]
    pub(super) fn candidates(&self) -> Option<Vec<ArenaId>> {
        match &self.state {
            PolicyState::Tracing { .. } => None,
            PolicyState::Trial(r) => Some(r.next.ids.clone()),
        }
    }

    #[cfg(test)]
    pub(super) fn full_requested(&self) -> bool {
        match &self.state {
            PolicyState::Tracing { .. } => false,
            PolicyState::Trial(r) => r.full_requested,
        }
    }

    #[cfg(test)]
    pub(super) fn spent(&self) -> u64 {
        match &self.state {
            PolicyState::Tracing { .. } => 0,
            PolicyState::Trial(r) => r.spent,
        }
    }

    #[cfg(test)]
    pub(super) fn budget(&self) -> u64 {
        match &self.state {
            PolicyState::Tracing { .. } => 0,
            PolicyState::Trial(r) => r.budget,
        }
    }
}

impl CyclePolicy for TracingT {
    fn on_gate_open(&mut self, controls: &HashMap<ArenaId, ArenaControl>) -> bool {
        if self.members.is_some() {
            return false;
        }
        // The list first. It says how many of the controls belong to D, so the table is made once and for no more than that: a table that grows while it is
        // filled hashes every arena two or three times, and one for all controls can be a hundred times too large.
        let mut m = Membership::default();
        for (&id, c) in controls {
            if c.state == ArenaState::Alive && is_dynamic(c.mode) {
                m.ids.push(id);
            }
        }
        m.pos.reserve(m.ids.len());
        for (i, &id) in m.ids.iter().enumerate() {
            m.pos.insert(id, i);
        }
        self.members = Some(m);
        // Policy T: seeds one batch; R relies on Theorem G2 (§7.2).
        if let PolicyState::Tracing { work } = &mut self.state {
            *work = 1;
            true
        } else {
            false
        }
    }

    fn on_create(&mut self, id: ArenaId, mode: ArenaMode) {
        if let (Some(m), true) = (self.members.as_mut(), is_dynamic(mode)) {
            m.insert(id);
        }
    }

    fn on_destroy(&mut self, id: ArenaId) {
        #[cfg(any(test, feature = "debug-runtime"))]
        self.check_member(id, true);
        if let Some(m) = self.members.as_mut() {
            m.remove(id);
        }
    }

    fn on_decrement_nonzero(&mut self, id: ArenaId, mode: ArenaMode) -> bool {
        self.note(id, mode)
    }

    fn on_internalize(&mut self, owner: ArenaId, mode: ArenaMode) -> bool {
        self.note(owner, mode)
    }

    fn has_pending(&self) -> bool {
        self.members.is_some()
            && match &self.state {
                PolicyState::Tracing { work } => *work > 0,
                PolicyState::Trial(r) => r.full_requested || !r.next.ids.is_empty(),
            }
    }

    fn take_work(&mut self, force_full: bool) -> Batch {
        match &mut self.state {
            PolicyState::Tracing { work } => {
                let _ = std::mem::take(work);
                Batch::Full
            }
            PolicyState::Trial(r) => {
                // shortcut: over-budget waits for the next E1/E2 event (or EAGER safepoint) to run Full; tune in #394.
                let full = force_full || r.full_due();
                r.full_requested = false;
                let next = std::mem::take(&mut r.next);
                if full {
                    Batch::Full
                } else {
                    Batch::Incremental(next)
                }
            }
        }
    }

    fn collect(&self, controls: &HashMap<ArenaId, ArenaControl>, batch: Batch, truncate: bool, identify: bool) -> Result<Analysis, PolicyError> {
        let members = self.members.as_ref().ok_or(PolicyError::NotInitialized)?;
        if IN_DESTRUCTION.get() {
            return Err(PolicyError::InDestruction);
        }
        match batch {
            Batch::Full => analyze(Cow::Borrowed(members), Vec::with_capacity(members.ids.len()), None, false, controls, identify),
            Batch::Incremental(mut seed) => {
                // The one lookup says which candidates are still in D and gives the analysis their controls.
                let mut ctls: Vec<_> = seed.ids.iter().map(|id| in_d(controls, id)).collect();
                // Reverse order keeps `swap_remove` from moving an unvisited id into `i`.
                for i in (0..ctls.len()).rev() {
                    if ctls[i].is_none() {
                        seed.remove(seed.ids[i]);
                        ctls.swap_remove(i);
                    }
                }
                let ctls = ctls.into_iter().flatten().collect();
                analyze(Cow::Owned(seed), ctls, Some(members), truncate, controls, identify)
            }
        }
    }

    fn charge(&mut self, full: bool, stats: Stats) {
        let PolicyState::Trial(r) = &mut self.state else { return };
        if !r.hybrid {
            return;
        }
        // shortcut: budget uses pre-destroy |D|+|E_D| from the last Full (can over-estimate after big reclaims); tune in #394.
        let cost = u64::try_from(stats.members)
            .ok()
            .zip(u64::try_from(stats.edges).ok())
            .and_then(|(m, e)| m.checked_add(e))
            .unwrap_or_else(|| collector::collector_abort("R-hybrid cost overflow"));
        if full {
            r.budget = HYBRID_BETA
                .checked_mul(cost)
                .unwrap_or_else(|| collector::collector_abort("R-hybrid budget overflow"));
            r.spent = 0;
        } else {
            r.spent = r
                .spent
                .checked_add(cost)
                .unwrap_or_else(|| collector::collector_abort("R-hybrid spent overflow"));
        }
    }
}

/// The garbage of S, the closure of `s` over D (`d`; without it `s` is D). `ctls` are the controls of the arenas of `s`, in its order, or none yet.
/// With `truncate` the closure does not enter an arena with a root of its own unless it is a seed: all it reaches is live, and a lease of an owner that is
/// not visited is not subtracted (Theorem F, RFC 0008 §9.7).
fn analyze<'c>(
    mut s: Cow<'_, Membership>,
    mut ctls: Vec<&'c ArenaControl>,
    d: Option<&Membership>,
    truncate: bool,
    controls: &'c HashMap<ArenaId, ArenaControl>,
    identify: bool,
) -> Result<Analysis, PolicyError> {
    // Every dense index below is `< |D|` (and `S ⊆ D`), so this one check makes the later `as u32` casts lossless.
    u32::try_from(d.map_or(s.ids.len(), |d| d.ids.len())).map_err(|_| PolicyError::IndexOverflow)?;
    let seeds = d.map_or(0, |_| s.ids.len());
    let mut stats = Stats::default();
    let mut identity = identify.then(SetIdentity::default);
    let (mut boundary_tests, mut boundary_stops) = (0, 0);
    #[cfg(any(test, feature = "debug-runtime"))]
    let mut boundary = Vec::new();
    // One pass over S (growing via `d` when Incremental): targets outside S (lexical, root, dead, destroying, or
    // not in D) are not internal edges; their leases are simply not subtracted from anything.
    let mut edges: Vec<(u32, u32)> = Vec::new();
    let mut scratch: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < s.ids.len() {
        let id = s.ids[i];
        // A `Full` looks an arena up right before it traces it: a pass of its own over the controls costs cache misses in a large D.
        let c = match ctls.get(i) {
            Some(&c) => c,
            None => {
                let c = in_d(controls, &id).ok_or(PolicyError::StaleMember(id.as_usize()))?;
                ctls.push(c);
                c
            }
        };
        if let Some(identity) = identity.as_mut() {
            identity.add(id);
        }
        #[cfg(feature = "debug-runtime")]
        let mut traced = Vec::new();
        for e in c.drops() {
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
                    if let Some(tid) = NonZeroUsize::new(target).map(ArenaId) {
                        let j = if d.is_none() {
                            // S is all of D: a target outside S is outside D.
                            s.pos.get(&tid).copied()
                        } else {
                            let s = s.to_mut();
                            let next = s.ids.len();
                            // The control of a target that is new to S, if it is to join.
                            let mut admit = || {
                                in_d(controls, &tid).filter(|c| {
                                    let stop = truncate && is_boundary(c);
                                    boundary_tests += usize::from(truncate);
                                    boundary_stops += usize::from(stop);
                                    #[cfg(any(test, feature = "debug-runtime"))]
                                    if stop {
                                        boundary.push(tid);
                                    }
                                    !stop
                                })
                            };
                            if next < s.pos.capacity() {
                                // One hash finds the target or the place where it goes.
                                match s.pos.entry(tid) {
                                    Entry::Occupied(member) => Some(*member.get()),
                                    Entry::Vacant(place) => admit().map(|c| {
                                        ctls.push(c);
                                        s.ids.push(tid);
                                        *place.insert(next)
                                    }),
                                }
                            } else {
                                // `entry` makes room in a full table before anyone knows that the target will join.
                                s.pos.get(&tid).copied().or_else(|| {
                                    ctls.push(admit()?);
                                    s.make_room();
                                    s.insert(tid);
                                    Some(next)
                                })
                            }
                        };
                        if let Some(j) = j {
                            edges.push((i as u32, j as u32));
                        }
                    }
                })
            };
            stats.enum_scratch_peak = stats.enum_scratch_peak.max(scratch.capacity());
        }
        #[cfg(feature = "debug-runtime")]
        {
            // Debug-only ledger comparison (hash lookups and sorts per owner), also outside the O(|S| + |E_S|) bound.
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
        i += 1;
    }
    // Targets tested as a boundary, and those at which the closure stopped.
    if truncate {
        collector::note_boundary(boundary_tests, boundary_stops);
    }
    let n = s.ids.len();
    #[cfg(test)]
    super::tests_hooks::S_ROOM.set(s.pos.capacity());
    stats.members = n;
    stats.edges = edges.len();
    // Debug-only completeness verification of D for both Full and Incremental (O(|controls| + |D|)), outside the
    // O(|S| + |E_S|) graph-analysis bound. Kept here (even though `collect_once` also scans controls) so standalone
    // `analyze_now` / `analyze_with` callers get the same check.
    #[cfg(feature = "debug-runtime")]
    {
        let full_d = d.unwrap_or(&*s);
        assert_eq!(full_d.ids.len(), full_d.pos.len(), "duplicate or desynced member in D");
        for (idx, &id) in full_d.ids.iter().enumerate() {
            if full_d.pos.get(&id) != Some(&idx) {
                return Err(PolicyError::StaleMember(id.as_usize()));
            }
            if d.is_some() {
                controls
                    .get(&id)
                    .filter(|c| c.state == ArenaState::Alive && is_dynamic(c.mode))
                    .ok_or(PolicyError::StaleMember(id.as_usize()))?;
            }
        }
        let mut live = 0usize;
        let mut missing = false;
        for (&id, c) in controls {
            if c.state == ArenaState::Alive && is_dynamic(c.mode) {
                live += 1;
                if !full_d.pos.contains_key(&id) {
                    missing = true;
                }
            }
        }
        if missing || live != full_d.ids.len() {
            return Err(PolicyError::IncompleteSnapshot { members: full_d.ids.len(), live });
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
            .ok_or(PolicyError::Inconsistent { id: s.ids[i].as_usize(), rc: c.strong_count, internal: internal[i] })?;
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
                return Err(PolicyError::ScopedGarbage(s.ids[i].as_usize()));
            }
            garbage.push(s.ids[i]);
        }
    }
    Ok(Analysis {
        garbage,
        stats,
        seeds,
        identity,
        #[cfg(any(test, feature = "debug-runtime"))]
        boundary,
    })
}

/// Runs an analysis on the thread's runtime with the given `Batch`, without charging policy accounting.
pub(super) fn analyze_batch(batch: Batch, truncate: bool) -> Result<Analysis, PolicyError> {
    super::RUNTIME.with(|r| {
        let r = r.borrow();
        CyclePolicy::collect(&r.policy, &r.controls, batch, truncate, r.config.timing)
    })
}

/// The same over the whole closure.
#[cfg(any(test, feature = "debug-runtime"))]
pub(super) fn analyze_with(batch: Batch) -> Result<Analysis, PolicyError> {
    analyze_batch(batch, false)
}

/// Runs a full read-only analysis on the thread's runtime without charging policy accounting.
#[cfg(test)]
pub(super) fn analyze_now() -> Result<Analysis, PolicyError> {
    analyze_with(Batch::Full)
}
