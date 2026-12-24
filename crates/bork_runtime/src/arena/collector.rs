//! Collector activation and triggers (RFC 0008 §8.4, §9.1, §9.3, §10.2, §12.1; issues #438, #394).
//!
//! Collection is off unless `BORK_ADAPTIVE_GC` is `tracing`, `rc` or `rc-hybrid` (see `gc_config`). At most one runtime domain per process owns
//! it: the global `bork_gc_pending` flag is shared by every thread, the runtime state is thread-local, and a flag that
//! several domains wrote could lose one domain's work. The owner is the only writer of the flag; every other domain
//! (collection disabled, or another thread) never touches it.
//!
//! The poll never collects in a transient state and never consumes pending work it did not process: every blocked
//! poll returns before `take_work`. A failure after the batch was taken aborts the process (`CollectorGuard`), never
//! continues with a consumed batch.
//!
//! Pending-work events (`CyclePolicy`): E1 a nonzero decrement (`release_strong_internal`), E2 an external lease that
//! became an internal edge without a count change (`register_glue`), E3 (Policy T) the gate flip (`open_gate`).

use std::collections::btree_map::Entry as Entry_;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use super::gc_config::{self, GcConfig, GcMode};
use super::policy::{self, CyclePolicy};
use super::*;

/// Printed before every collector abort.
pub(super) const COLLECTOR_MARKER: &str = "bork: collector aborted:";

/// Bytes allocated in D per unit of pressure work (RFC 0008 §12.1).
pub(super) const BYTES_PER_WORK: u64 = 4096;

/// Identity of the one domain that may collect (0 = none).
static OWNER: AtomicU64 = AtomicU64::new(0);
static NEXT_DOMAIN: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
pub(super) fn exhaust_domain_ids() {
    NEXT_DOMAIN.store(u64::MAX, Ordering::Relaxed);
}

/// Cap on *distinct* pause values kept during timing runs (the histogram stays exact below it).
pub(super) const MAX_TIMING_SAMPLES: usize = 1_000_000;

thread_local! {
    /// This thread's domain identity (0 = not an owner), a const-initialised mirror of `RuntimeState::domain`.
    /// It exists so a poll can tell "I am not the owner" without touching `RUNTIME`: on a thread that never created a
    /// runtime, touching it would construct one (and claim or abort on `OWNER`). Written in `claim_domain` and
    /// `release_domain` only, both called from `RuntimeState`'s constructor and destructor.
    static DOMAIN_MIRROR: Cell<u64> = const { Cell::new(0) };
    static STATS: Cell<CollectorStats> = const { Cell::new(CollectorStats::ZERO) };
    static TIMING: RefCell<TimingState> = const { RefCell::new(TimingState::new()) };
    /// Cumulative analysis work, indexed by `WORK_FULL` / `WORK_INCREMENTAL`. No destructor: reports read it at teardown.
    static WORK: RefCell<[WorkTotals; 2]> = const { RefCell::new([WorkTotals::ZERO; 2]) };
    /// Certificate telemetry. No destructor, like `WORK`.
    static MEMO: RefCell<MemoStats> = const { RefCell::new(MemoStats::ZERO) };
    static PRUNE: Cell<PruneStats> = const {
        Cell::new(PruneStats {
            seeds: policy::Pruned { original: 0, checked: 0, hits: 0, unknown: 0, propagated: 0, units: 0, propagations: 0, propagation_misses: 0, hint_attempts: 0, hint_hits: 0, hint_units: 0, hint_misses: [0; 5] },
            noop_active: 0,
            noop_pressure: 0,
            analyses: 0,
            ns: 0,
            max_ns: 0,
        })
    };
    /// Boundary tests and stops of the truncated analyses (RFC 0008 §9.7), part of the `bork gc prune:` record.
    static BOUNDARY: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    /// `MemoStats::misses`, apart so that a miss touches one counter.
    static MISSES: [Cell<u64>; 5] = const { [const { Cell::new(0) }; 5] };
}

/// Candidate pruning (RFC 0008 §9.7) over the generations it looked at: tracked, not certified, no `Full` due.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PruneStats {
    pub seeds: policy::Pruned,
    /// Generations settled without an analysis because every candidate still in D was pruned.
    pub noop_active: u64,
    pub noop_pressure: u64,
    /// Generations that still needed an analysis.
    pub analyses: u64,
    /// Timing only: `TracingT::prune` alone, whether or not it settled the batch.
    pub ns: u64,
    pub max_ns: u64,
}

impl PruneStats {
    pub(super) fn noops(&self) -> u64 {
        self.noop_active + self.noop_pressure
    }
}

pub(super) fn prune_stats() -> PruneStats {
    PRUNE.get()
}

/// Targets tested as a boundary of a truncated closure, and those that were one.
pub(super) fn boundary_stats() -> (u64, u64) {
    BOUNDARY.get()
}

/// Noted by the analysis itself: `Analysis` and `Batch` keep their size, so a poll that never analyses is the code it was (#502).
pub(super) fn note_boundary(tests: usize, stops: usize) {
    let (t, s) = BOUNDARY.get();
    BOUNDARY.set((t + tests as u64, s + stops as u64));
}

/// The `bork gc prune:` record.
pub(super) fn prune_line(at: &str, timing: bool) -> String {
    let p = prune_stats();
    let policy::Pruned { original, checked, hits, unknown, propagated, units, propagations, propagation_misses, hint_attempts, hint_hits, hint_units, hint_misses } = p.seeds;
    let [owner_gone, owner_unproven, not_found, limit, other_target] = hint_misses;
    let pruned = hits + hint_hits + propagated;
    let (boundary_tests, boundary_stops) = boundary_stats();
    format!(
        "bork gc prune: at={at} original_seeds={original} checked_seeds={checked} pruned_seeds={pruned} remaining_seeds={} hits={hits} misses={} unknown={unknown} propagated_seeds={propagated} scanned_units={units} propagation_generations={propagations} propagation_misses={propagation_misses} hint_attempts={hint_attempts} hint_hits={hint_hits} hint_units={hint_units} hint_miss_owner_gone={owner_gone} hint_miss_owner_unproven={owner_unproven} hint_miss_not_found={not_found} hint_miss_limit={limit} hint_miss_other_target={other_target} fully_pruned_batches={} noop_active={} noop_pressure={} resolved_generations={} executed_analyses={} boundary_tests={boundary_tests} boundary_stops={boundary_stops} prune_ns={} prune_max_ns={}",
        original - pruned,
        checked - hits,
        p.noops(),
        p.noop_active,
        p.noop_pressure,
        p.noops() + p.analyses,
        p.analyses,
        fmt_opt_u64(timing.then_some(p.ns)),
        fmt_opt_u64(timing.then_some(p.max_ns)),
    )
}

/// Index of the reason "ordinary poll" in `MemoStats::misses`, after those of `policy::Miss`.
const MISS_LEGACY: usize = 4;

/// Generations settled by the liveness certificate, and why the others were not (RFC 0008 §9.6). Only R policies count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct MemoStats {
    pub noop_active: u64,
    pub noop_pressure: u64,
    pub noop_pressure_empty: u64,
    /// Indexed by `policy::Miss`, then `MISS_LEGACY`.
    pub misses: [u64; 5],
    /// Timing only.
    pub ns: u64,
    pub max_ns: u64,
}

impl MemoStats {
    const ZERO: MemoStats = MemoStats { noop_active: 0, noop_pressure: 0, noop_pressure_empty: 0, misses: [0; 5], ns: 0, max_ns: 0 };

    pub(super) fn noops(&self) -> u64 {
        self.noop_active + self.noop_pressure + self.noop_pressure_empty
    }
}

pub(super) fn memo_stats() -> MemoStats {
    MemoStats { misses: MISSES.with(|m| std::array::from_fn(|i| m[i].get())), ..MEMO.with_borrow(|m| *m) }
}

/// The `bork gc memo:` record.
pub(super) fn memo_line(at: &str, timing: bool) -> String {
    let m = memo_stats();
    let [none, epoch, below, overflow, legacy] = m.misses;
    format!(
        "bork gc memo: at={at} certified_noop={} noop_active={} noop_pressure={} noop_pressure_empty={} miss_none={none} miss_epoch={epoch} miss_below={below} miss_overflow={overflow} miss_legacy={legacy} certified_ns={} certified_max_ns={}",
        m.noops(),
        m.noop_active,
        m.noop_pressure,
        m.noop_pressure_empty,
        fmt_opt_u64(timing.then_some(m.ns)),
        fmt_opt_u64(timing.then_some(m.max_ns)),
    )
}

pub(super) const WORK_FULL: usize = 0;
pub(super) const WORK_INCREMENTAL: usize = 1;
pub(super) const WORK_KINDS: [&str; 2] = ["full", "incremental"];

/// Work of the analyses that actually ran (#498). Never read by any collection decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WorkTotals {
    pub analyses: u64,
    /// The analysis visited no member.
    pub empty_analyzed_sets: u64,
    /// The analysis found nothing to destroy (includes the empty ones).
    pub no_garbage_analyses: u64,
    pub seeds: u64,
    pub members: u64,
    pub edges: u64,
    pub registry_entries: u64,
    pub visited_slots: u64,
    pub enum_entries: u64,
}

impl WorkTotals {
    const ZERO: WorkTotals = WorkTotals {
        analyses: 0,
        empty_analyzed_sets: 0,
        no_garbage_analyses: 0,
        seeds: 0,
        members: 0,
        edges: 0,
        registry_entries: 0,
        visited_slots: 0,
        enum_entries: 0,
    };

    #[inline]
    pub(super) fn record(&mut self, stats: &policy::Stats, seeds: usize, garbage: usize) {
        let add = |total: &mut u64, v: usize| *total = total.saturating_add(v as u64);
        add(&mut self.analyses, 1);
        add(&mut self.empty_analyzed_sets, usize::from(stats.members == 0));
        add(&mut self.no_garbage_analyses, usize::from(garbage == 0));
        add(&mut self.seeds, seeds);
        add(&mut self.members, stats.members);
        add(&mut self.edges, stats.edges);
        add(&mut self.registry_entries, stats.registry_entries);
        add(&mut self.visited_slots, stats.visited_slots);
        add(&mut self.enum_entries, stats.enum_entries);
    }

    /// A counter reached the ceiling, so the totals are lower bounds (counters saturate, never wrap).
    pub(super) fn overflowed(&self) -> bool {
        [
            self.analyses,
            self.empty_analyzed_sets,
            self.no_garbage_analyses,
            self.seeds,
            self.members,
            self.edges,
            self.registry_entries,
            self.visited_slots,
            self.enum_entries,
        ]
        .contains(&u64::MAX)
    }
}

pub(super) fn work_totals() -> [WorkTotals; 2] {
    WORK.with_borrow(|w| *w)
}

#[cfg(test)]
pub(super) fn reset_work() {
    WORK.set([WorkTotals::ZERO; 2]);
}

/// Cap on distinct set identities remembered during a timing run.
pub(super) const MAX_GROUP_IDENTITIES: usize = 1_000_000;

/// Per-kind timing and revisit classification; only maintained with timing on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TimingWork {
    pub analysis_ns: u64,
    pub destroy_ns: u64,
    pub empty_sets: u64,
    pub new_set_observations: u64,
    pub revisited_sets: u64,
    pub revisited_members: u64,
    pub revisited_edges: u64,
    pub unidentified_sets: u64,
}

impl TimingWork {
    const ZERO: TimingWork = TimingWork {
        analysis_ns: 0,
        destroy_ns: 0,
        empty_sets: 0,
        new_set_observations: 0,
        revisited_sets: 0,
        revisited_members: 0,
        revisited_edges: 0,
        unidentified_sets: 0,
    };
}

#[derive(Clone, Debug, Default)]
pub(super) struct TimingState {
    pub analysis_ns: u64,
    pub destroy_ns: u64,
    pub reclaim_ns: u64,
    /// `pause_ns -> occurrences`.
    pub pauses: BTreeMap<u64, u64>,
    pub pause_max_ns: u64,
    pub samples_total: u64,
    pub samples_dropped: u64,
    pub samples_overflow: bool,
    pub work: [TimingWork; 2],
    /// Sets already analysed (never reset at phase markers).
    pub seen: BTreeSet<policy::SetIdentity>,
    pub gen_n: u64,
    pub gen_age_sp_sum: u128,
    pub gen_age_sp_max: u64,
    pub gen_age_ns_max: u64,
    pub last_left_pending: u64,
    pub coll_before_first_destroy: u64,
    pub first_destroy_seen: bool,
    pub first_prev_left_pending: u64,
    pub first_gen_events: u64,
    pub first_destroyed: usize,
    pub rlat_sp: Option<u64>,
    pub rlat_ns: Option<u64>,
}

impl TimingState {
    const fn new() -> Self {
        Self {
            analysis_ns: 0,
            destroy_ns: 0,
            reclaim_ns: 0,
            pauses: BTreeMap::new(),
            pause_max_ns: 0,
            samples_total: 0,
            samples_dropped: 0,
            samples_overflow: false,
            work: [TimingWork::ZERO; 2],
            seen: BTreeSet::new(),
            gen_n: 0,
            gen_age_sp_sum: 0,
            gen_age_sp_max: 0,
            gen_age_ns_max: 0,
            last_left_pending: 0,
            coll_before_first_destroy: 0,
            first_destroy_seen: false,
            first_prev_left_pending: 0,
            first_gen_events: 0,
            first_destroyed: 0,
            rlat_sp: None,
            rlat_ns: None,
        }
    }

    pub(super) fn push_pause(&mut self, ns: u64, cap: usize) {
        self.pause_max_ns = self.pause_max_ns.max(ns);
        self.samples_total = self.samples_total.saturating_add(1);
        let distinct = self.pauses.len();
        match self.pauses.entry(ns) {
            Entry_::Occupied(mut e) => *e.get_mut() = e.get().saturating_add(1),
            Entry_::Vacant(e) if distinct < cap => {
                e.insert(1);
            }
            Entry_::Vacant(_) => {
                self.samples_dropped = self.samples_dropped.saturating_add(1);
                self.samples_overflow = true;
            }
        }
    }

    /// Classifies one analysis of kind `kind` against the sets seen so far.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_analysis(
        &mut self,
        kind: usize,
        stats: policy::Stats,
        identity: Option<policy::SetIdentity>,
        garbage: usize,
        analysis_ns: u64,
        destroy_ns: u64,
        cap: usize,
    ) {
        let w = &mut self.work[kind];
        w.analysis_ns = w.analysis_ns.saturating_add(analysis_ns);
        w.destroy_ns = w.destroy_ns.saturating_add(destroy_ns);
        if stats.members == 0 {
            w.empty_sets += 1;
            return;
        }
        match identity {
            Some(id) if self.seen.contains(&id) => {
                w.revisited_sets += 1;
                w.revisited_members = w.revisited_members.saturating_add(stats.members as u64);
                w.revisited_edges = w.revisited_edges.saturating_add(stats.edges as u64);
            }
            // A set that loses a member can never recur (ArenaIds are monotonic), so it needs no slot.
            Some(_) if garbage > 0 => w.new_set_observations += 1,
            Some(id) if self.seen.len() < cap => {
                self.seen.insert(id);
                w.new_set_observations += 1;
            }
            _ => w.unidentified_sets += 1,
        }
    }

    pub(super) fn record_generation(&mut self, age_sp: u64, age_ns: Option<u64>) {
        self.gen_n = self.gen_n.saturating_add(1);
        self.gen_age_sp_sum = self.gen_age_sp_sum.saturating_add(age_sp as u128);
        self.gen_age_sp_max = self.gen_age_sp_max.max(age_sp);
        if let Some(ns) = age_ns {
            self.gen_age_ns_max = self.gen_age_ns_max.max(ns);
        }
    }
}

/// Nearest-rank percentile (`p` in `1..=100`) over a value histogram holding `n` samples.
fn histogram_percentile(pauses: &BTreeMap<u64, u64>, n: u64, p: u64) -> Option<u64> {
    let rank = (u128::from(n) * u128::from(p)).div_ceil(100);
    let mut seen = 0u128;
    pauses.iter().find_map(|(&ns, &count)| {
        seen += u128::from(count);
        (seen >= rank).then_some(ns)
    })
}

/// Nearest-rank percentile on a sorted slice: the oracle `histogram_percentile` must agree with.
#[cfg(test)]
pub(super) fn nearest_rank_percentile(sorted: &[u64], p: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = (p * sorted.len()).div_ceil(100).saturating_sub(1).min(sorted.len() - 1);
    Some(sorted[idx])
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct TimingSummary {
    pub analysis_ns: u64,
    pub destroy_ns: u64,
    pub reclaim_ns: u64,
    pub pause_p50_ns: Option<u64>,
    pub pause_p95_ns: Option<u64>,
    pub pause_p99_ns: Option<u64>,
    pub pause_max_ns: Option<u64>,
    pub pause_n: usize,
    /// Estimated key/value payload, not the BTreeMap's real footprint.
    pub pause_samples_bytes: usize,
    pub samples_total: u64,
    pub samples_dropped: u64,
    pub distinct_samples: usize,
    pub samples_overflow: bool,
    pub gen_n: u64,
    pub gen_age_sp_max: Option<u64>,
    pub gen_age_sp_mean: Option<f64>,
    pub gen_age_ns_max: Option<u64>,
    pub rlat_sp: Option<u64>,
    pub rlat_ns: Option<u64>,
    pub prev_left_pending: u64,
    pub first_gen_events: u64,
    pub first_destroyed: usize,
    pub coll_before_first_destroy: u64,
}

impl TimingSummary {
    pub(super) fn from_state(t: &TimingState) -> Self {
        let recorded = t.samples_total - t.samples_dropped;
        let pause_n = usize::try_from(recorded).unwrap_or(usize::MAX);
        let pause_max_ns = if pause_n > 0 || t.samples_overflow {
            Some(t.pause_max_ns)
        } else {
            None
        };
        let (gen_age_sp_max, gen_age_sp_mean, gen_age_ns_max) = if t.gen_n > 0 {
            (
                Some(t.gen_age_sp_max),
                Some(t.gen_age_sp_sum as f64 / t.gen_n as f64),
                Some(t.gen_age_ns_max),
            )
        } else {
            (None, None, None)
        };
        Self {
            analysis_ns: t.analysis_ns,
            destroy_ns: t.destroy_ns,
            reclaim_ns: t.reclaim_ns,
            pause_p50_ns: histogram_percentile(&t.pauses, recorded, 50),
            pause_p95_ns: histogram_percentile(&t.pauses, recorded, 95),
            pause_p99_ns: histogram_percentile(&t.pauses, recorded, 99),
            pause_max_ns,
            pause_n,
            pause_samples_bytes: t.pauses.len() * std::mem::size_of::<(u64, u64)>(),
            samples_total: t.samples_total,
            samples_dropped: t.samples_dropped,
            distinct_samples: t.pauses.len(),
            samples_overflow: t.samples_overflow,
            gen_n: t.gen_n,
            gen_age_sp_max,
            gen_age_sp_mean,
            gen_age_ns_max,
            rlat_sp: t.rlat_sp,
            rlat_ns: t.rlat_ns,
            prev_left_pending: t.first_prev_left_pending,
            first_gen_events: t.first_gen_events,
            first_destroyed: t.first_destroyed,
            coll_before_first_destroy: t.coll_before_first_destroy,
        }
    }
}

/// Registers `TIMING`'s TLS destructor before `RUNTIME`'s so `report_stats` can read it during teardown.
pub(super) fn touch_timing() {
    TIMING.with(|_| {});
}

/// Per-kind timing work, and whether the identity cap was hit.
pub(super) fn timing_work() -> ([TimingWork; 2], bool) {
    TIMING.with(|t| {
        let t = t.borrow();
        (t.work, t.work.iter().any(|w| w.unidentified_sets > 0))
    })
}

pub(super) fn timing_summary() -> TimingSummary {
    TIMING.with(|t| TimingSummary::from_state(&t.borrow()))
}

#[cfg(test)]
pub(super) fn reset_timing() {
    TIMING.with(|t| *t.borrow_mut() = TimingState::new());
}

pub(super) fn fmt_opt_u64(v: Option<u64>) -> String {
    v.map_or_else(|| "none".to_string(), |x| x.to_string())
}

pub(super) fn fmt_opt_f64(v: Option<f64>) -> String {
    v.map_or_else(|| "none".to_string(), |x| format!("{x:.3}"))
}

#[cfg(not(test))]
#[inline]
pub(super) fn timing_now(enabled: bool) -> Option<Instant> {
    enabled.then(Instant::now)
}

#[cfg(not(test))]
#[inline(always)]
pub(super) fn probe_event(_name: &'static str) {}

#[cfg(test)]
pub(super) struct TimingProbe {
    base: Instant,
    pub(super) tick_ns: u64,
    step_ns: Box<dyn Fn(&'static str) -> u64>,
    pub calls: usize,
    pub events: Vec<(&'static str, u64)>,
}

#[cfg(test)]
impl TimingProbe {
    pub(super) fn new(step_ns: impl Fn(&'static str) -> u64 + 'static) -> Self {
        Self {
            base: Instant::now(),
            tick_ns: 0,
            step_ns: Box::new(step_ns),
            calls: 0,
            events: Vec::new(),
        }
    }

    fn stamp(&mut self, event: &'static str) -> Instant {
        self.events.push((event, self.tick_ns));
        self.base + std::time::Duration::from_nanos(self.tick_ns)
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TIMING_PROBE: RefCell<Option<TimingProbe>> = const { RefCell::new(None) };
    pub(super) static TIMING_SAMPLE_CAP_OVERRIDE: Cell<Option<usize>> = const { Cell::new(None) };
    pub(super) static GROUP_IDENTITY_CAP_OVERRIDE: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Clock of the epoch telemetry outside a collection (timing only). A probe event of its own, so it is not counted
/// among the pause boundaries.
#[cfg(not(test))]
pub(super) fn epoch_now() -> Instant {
    Instant::now()
}

#[cfg(test)]
pub(super) fn epoch_now() -> Instant {
    // `try_with`: the exit report runs in a TLS destructor, where the probe may already be gone.
    TIMING_PROBE
        .try_with(|slot| slot.borrow_mut().as_mut().map(|p| p.stamp("epoch_clock")))
        .ok()
        .flatten()
        .unwrap_or_else(Instant::now)
}

#[cfg(test)]
pub(super) fn timing_now(enabled: bool) -> Option<Instant> {
    if !enabled {
        return None;
    }
    TIMING_PROBE.with(|slot| {
        if let Some(p) = slot.borrow_mut().as_mut() {
            p.calls += 1;
            Some(p.stamp("clock"))
        } else {
            Some(Instant::now())
        }
    })
}

#[cfg(test)]
pub(super) fn probe_event(name: &'static str) {
    TIMING_PROBE.with(|slot| {
        if let Some(p) = slot.borrow_mut().as_mut() {
            p.events.push((name, p.tick_ns));
            p.tick_ns += (p.step_ns)(name);
        }
    });
}

fn timing_sample_cap() -> usize {
    #[cfg(test)]
    if let Some(c) = TIMING_SAMPLE_CAP_OVERRIDE.get() {
        return c;
    }
    MAX_TIMING_SAMPLES
}

fn group_identity_cap() -> usize {
    #[cfg(test)]
    if let Some(c) = GROUP_IDENTITY_CAP_OVERRIDE.get() {
        return c;
    }
    MAX_GROUP_IDENTITIES
}

pub(super) fn elapsed_ns(t0: Instant, t1: Instant) -> u64 {
    u64::try_from(t1.saturating_duration_since(t0).as_nanos()).unwrap_or(u64::MAX)
}

/// Trigger and generation state held inside `RuntimeState` (#394, RFC 0008 §12.1).
///
/// Separates: (1) pressure work (`alloc_bytes`, `decrements`), (2) policy-accepted generation
/// (`gen_events`, `pending_since`, `gen_t0`), and (3) scheduling state (`safepoints`, `active`).
pub(super) struct Trigger {
    pub decrements: u64,
    pub alloc_bytes: u64,
    pub safepoints: u64,
    pub gen_events: u64,
    pub active: bool,
    pub pending_since: Option<u64>,
    pub gen_t0: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TakenGeneration {
    pub pending_since: Option<u64>,
    pub gen_t0: Option<Instant>,
    pub gen_events: u64,
}

impl Trigger {
    pub(super) const fn new() -> Self {
        Self {
            decrements: 0,
            alloc_bytes: 0,
            safepoints: 0,
            gen_events: 0,
            active: false,
            pending_since: None,
            gen_t0: None,
        }
    }

    pub(super) fn work(&self) -> u64 {
        // Sum bytes before dividing so many small allocations accumulate accurately.
        (self.alloc_bytes / BYTES_PER_WORK)
            .checked_add(self.decrements)
            .expect("collector pressure work overflow")
    }

    pub(super) fn pressure_due(&self, work_threshold: u64) -> bool {
        work_threshold > 0 && self.work() >= work_threshold
    }

    pub(super) fn note_decrement(&mut self) {
        self.decrements = self.decrements.checked_add(1).expect("collector decrements overflow");
    }

    pub(super) fn note_alloc(&mut self, bytes: u64) {
        self.alloc_bytes = self.alloc_bytes.checked_add(bytes).expect("collector alloc_bytes overflow");
    }

    fn stamp_if_missing(&mut self, timing: bool) {
        if self.pending_since.is_none() {
            self.pending_since = Some(self.safepoints);
            if timing {
                self.gen_t0 = timing_now(true);
            }
        }
    }

    /// Records a policy-accepted event in the current generation; never resets an existing stamp.
    pub(super) fn note_event(&mut self, has_pending: bool, timing: bool) {
        self.gen_events = self.gen_events.checked_add(1).expect("collector gen_events overflow");
        if has_pending {
            self.stamp_if_missing(timing);
        }
    }

    /// Consumes the current generation and pressure counters without clearing `safepoints` or `active`.
    pub(super) fn take_generation(&mut self) -> TakenGeneration {
        self.decrements = 0;
        self.alloc_bytes = 0;
        TakenGeneration {
            pending_since: self.pending_since.take(),
            gen_t0: self.gen_t0.take(),
            gen_events: std::mem::take(&mut self.gen_events),
        }
    }

    /// Updates active drain and preserves any new generation created during destruction.
    pub(super) fn after_collection(&mut self, has_pending: bool, timing: bool) {
        if !has_pending {
            self.active = false;
        } else {
            self.stamp_if_missing(timing);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CollectorStats {
    /// Polls of the owner domain that reached the collector (EAGER: one per safepoint once the gate is open).
    pub polls: u64,
    /// Polls that qualified as counted safepoints (`eager || has_pending || pressure_due`).
    pub counted_polls: u64,
    /// Polls or forced collections turned away by a borrow or a destruction in progress.
    pub blocked: u64,
    /// Polls that did not qualify as counted safepoints.
    pub skipped: u64,
    /// Counted polls that neither activated active drain nor hit pressure/eager.
    pub deferred: u64,
    /// Transitions from `!active` to `active` (progress trigger).
    pub activations: u64,
    pub collections: u64,
    pub arenas_destroyed: u64,
    pub cause_forced: u64,
    pub cause_eager: u64,
    pub cause_active: u64,
    pub cause_pressure: u64,
    pub cause_pressure_empty: u64,
}

impl CollectorStats {
    const ZERO: CollectorStats = CollectorStats {
        polls: 0,
        counted_polls: 0,
        blocked: 0,
        skipped: 0,
        deferred: 0,
        activations: 0,
        collections: 0,
        arenas_destroyed: 0,
        cause_forced: 0,
        cause_eager: 0,
        cause_active: 0,
        cause_pressure: 0,
        cause_pressure_empty: 0,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    Forced,
    Eager,
    Active,
    Pressure,
    PressureEmpty,
}

pub(super) fn stats() -> CollectorStats {
    STATS.with(|s| s.get())
}

fn bump(f: impl FnOnce(&mut CollectorStats)) {
    STATS.with(|s| {
        let mut v = s.get();
        f(&mut v);
        s.set(v);
    });
}

/// Claims collection ownership for a domain that is being created. `None` when collection is disabled for it.
/// A second domain asking while the first lives is a configuration error, not something to arbitrate at run time.
pub(super) fn claim_domain(config: GcConfig) -> Option<u64> {
    if config.mode == GcMode::Off {
        return None;
    }
    // Never 0 and never reused: an epoch token names its domain.
    let Ok(id) = NEXT_DOMAIN.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1)) else {
        gc_config::fatal("runtime domain ids are exhausted")
    };
    // Acquire pairs with the Release store in `release_domain`: the previous owner's flag clear happens-before ours.
    if OWNER.compare_exchange(0, id, Ordering::Acquire, Ordering::Relaxed).is_err() {
        gc_config::fatal("collection is enabled for a single runtime domain per process; another domain already owns it");
    }
    DOMAIN_MIRROR.set(id);
    Some(id)
}

/// Hands collection ownership back when the owner domain is torn down.
///
/// Order matters: the pending flag is cleared while this domain still owns it, THEN `OWNER` is published as 0. After
/// that store another domain may claim ownership and publish its own pending work; nothing here may write the flag
/// again, or it would erase that work.
pub(super) fn release_domain(id: u64) {
    debug_assert_eq!(OWNER.load(Ordering::Relaxed), id, "only the owner releases ownership");
    super::bork_gc_pending.store(0, Ordering::Relaxed);
    #[cfg(test)]
    run_handoff_hook();
    OWNER.store(0, Ordering::Release);
    let _ = DOMAIN_MIRROR.try_with(|m| m.set(0));
}

/// Test hook run between the two stores of `release_domain`, so a test can interleave another thread there.
#[cfg(test)]
pub(super) static HANDOFF_HOOK: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn run_handoff_hook() {
    let hook = HANDOFF_HOOK.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(hook) = hook {
        hook();
    }
}

// Test switch: panic right after `take_work`, to prove the guard aborts instead of unwinding.
#[cfg(test)]
thread_local! {
    pub(super) static PANIC_AFTER_TAKE: Cell<bool> = const { Cell::new(false) };
}

/// `(mirror, RuntimeState::domain)` of the current thread: the two must always agree.
#[cfg(test)]
pub(super) fn domain_view() -> (u64, Option<u64>) {
    (DOMAIN_MIRROR.get(), RUNTIME.with(|r| r.borrow().domain))
}

#[cfg(test)]
pub(super) fn current_owner() -> u64 {
    OWNER.load(Ordering::Acquire)
}

/// Publishes whether the owner domain has work: the ONLY writer of `bork_gc_pending` besides `release_domain`.
/// A domain that is not the owner does nothing, so it can never clear another domain's flag.
///
/// **Publication invariant:** outside a running collection the flag is what this function would write, because whoever changes one of its inputs calls it:
/// - the configuration and the owner are fixed for the life of a domain;
/// - the gate, the start of D and the work Policy T seeds (E3): `open_gate` (who joins or leaves D later is no input);
/// - the work of Policy T, the candidates and a requested Full: `note`, from `release_lease` (E1) and `register_glue` (E2);
/// - the pressure: `note_decrement` from `release_lease`, `note_alloc` from `with_payload_charged`;
/// - a consumed generation: the collection, at its end. Until then the flag may still announce the batch that is being destroyed; a poll is turned away.
///
/// Attributing and counting a lease (`judge_lease`, `add_strong`) is not in the list. It moves the epoch, `strong_count`, `internal_max`, the owner hint
/// and, through `note_rc`, the certificate. None of them is an input: `note_rc` neither queues work nor changes `pressure_due`, and the certificate is
/// asked only after a poll has decided to collect. So a new lease publishes nothing unless it opens the gate (`check_published`).
pub(super) fn sync_pending_of(state: &RuntimeState) {
    if state.domain.is_none() {
        return;
    }
    let pending = state.config.mode != GcMode::Off
        && state.backward_seen
        && (state.config.eager
            || CyclePolicy::has_pending(&state.policy)
            || state.trigger.pressure_due(state.config.work_threshold));
    super::bork_gc_pending.store(u8::from(pending), Ordering::Relaxed);
}

/// The publication invariant, asserted before every attribution.
#[cfg(any(test, feature = "debug-runtime"))]
pub(super) fn check_published(state: &RuntimeState) {
    if state.domain.is_some() && !super::IN_DESTRUCTION.get() {
        let published = super::bork_gc_pending.load(Ordering::Relaxed);
        sync_pending_of(state);
        assert_eq!(published, super::bork_gc_pending.load(Ordering::Relaxed), "bork_gc_pending is stale: a change of its inputs was not published");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    /// `bork_gc_poll` from a generated safepoint: only the owner domain collects.
    Poll,
    /// `bork_gc_poll_tracked`: a poll that may use and take a liveness certificate (RFC 0008 §9.6).
    PollTracked,
    /// The test harness (`force_collect`).
    #[cfg_attr(not(test), allow(dead_code))]
    Force,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Collection is disabled for this domain, or another domain owns it.
    NotOwner,
    /// A borrow, a destruction in progress or a drain turned the call away; nothing was consumed.
    Blocked,
    /// The backward gate has not opened; there is nothing to collect.
    PreGate,
    /// Poll did not qualify as a counted safepoint (`!(eager || has_pending || pressure_due)`).
    Skipped,
    /// Counted safepoint, but neither eager, active drain nor pressure fired.
    Deferred,
    /// Arenas destroyed by this collection.
    Collected(usize),
    /// The liveness certificate settled the generation as empty; nothing was analysed.
    CertifiedNoop,
    /// Every candidate still in D is proven live, so the generation holds no garbage; nothing was analysed.
    PrunedNoop,
}

pub(super) fn collector_abort(message: &str) -> ! {
    eprintln!("{COLLECTOR_MARKER} {message}");
    std::process::abort()
}

/// Aborts instead of unwinding. Armed once the preconditions passed; a panic below it (in the analysis, a ledger check
/// or `destroy_set`) would otherwise resume the program with a consumed work batch or a half-collected graph.
struct CollectorGuard;

impl Drop for CollectorGuard {
    fn drop(&mut self) {
        collector_abort("a panic escaped the collector after its work batch was taken");
    }
}

/// The one collection pipeline, shared by the poll and the harness.
pub(super) fn collect_once(entry: Entry) -> Outcome {
    if entry != Entry::Force {
        let me = DOMAIN_MIRROR.get();
        if me == 0 || OWNER.load(Ordering::Acquire) != me {
            return Outcome::NotOwner;
        }
        bump(|s| s.polls += 1);
    }
    // Any active borrow, shared or exclusive, is a transient protocol state. Probe for an exclusive one and release it
    // at once: `destroy_set` itself aborts on a held borrow, so it must never be entered with one.
    if RUNTIME.with(|runtime| runtime.try_borrow_mut().is_err()) {
        return blocked();
    }
    if !RUNTIME.with(|runtime| runtime.borrow().backward_seen) {
        return Outcome::PreGate;
    }
    // Destruction, an undrained queue and drop glue (which runs inside `bork_arena_pop`/`bork_arena_reset` through
    // `destroy_control`) all set one of these.
    if in_transaction() {
        return blocked();
    }

    let cause = if entry == Entry::Force {
        Cause::Forced
    } else {
        enum Decision {
            Skipped,
            Deferred,
            Collect(Cause),
        }
        let decision = RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            let has_pending = CyclePolicy::has_pending(&runtime.policy);
            let work = runtime.trigger.work();
            let pressure_due = runtime.config.work_threshold > 0 && work >= runtime.config.work_threshold;
            let counted = runtime.config.eager || has_pending || pressure_due;
            if !counted {
                return Decision::Skipped;
            }
            bump(|s| s.counted_polls += 1);
            runtime.trigger.safepoints = runtime
                .trigger
                .safepoints
                .checked_add(1)
                .expect("collector safepoints overflow");
            let pressure = work >= runtime.config.work_threshold;
            let progress = has_pending
                && runtime
                    .trigger
                    .pending_since
                    .is_some_and(|since| runtime.trigger.safepoints.saturating_sub(since) >= runtime.config.k);
            if progress && !runtime.trigger.active {
                runtime.trigger.active = true;
                bump(|s| s.activations += 1);
            }
            if !(runtime.config.eager || runtime.trigger.active || pressure) {
                return Decision::Deferred;
            }
            let cause = if runtime.config.eager {
                Cause::Eager
            } else if runtime.trigger.active {
                Cause::Active
            } else if has_pending {
                Cause::Pressure
            } else {
                Cause::PressureEmpty
            };
            Decision::Collect(cause)
        });
        match decision {
            Decision::Skipped => {
                bump(|s| s.skipped += 1);
                return Outcome::Skipped;
            }
            Decision::Deferred => {
                bump(|s| s.deferred += 1);
                return Outcome::Deferred;
            }
            Decision::Collect(cause) => cause,
        }
    };

    let guard = CollectorGuard;
    #[cfg(feature = "debug-runtime")]
    {
        // TE+ against the independent ledger for EVERY Alive arena (members of D or not), hard even under
        // BORK_LEASE_AUDIT=1, before anything is destroyed. `analyze` checks only the members; `run_drops` repeats the
        // per-arena check right before each arena's drops. Cost: debug-only O(|D| + registry entries) per collection.
        let _hard = debug::ledger::HardScope::enter();
        verify_trace_all();
        verify_live_leases();
        if let Err(message) = super::epoch::checkpoint() {
            collector_abort(&message);
        }
    }
    let (config, count_work) = RUNTIME.with(|runtime| {
        let runtime = runtime.borrow();
        (runtime.config, runtime.count_work)
    });
    let (timing, trial) = (config.timing, config.mode.is_r());
    // Generations a certificate could settle: forced and EAGER collections always run the real analysis.
    let settleable = trial && matches!(cause, Cause::Active | Cause::Pressure | Cause::PressureEmpty);
    let tracked = settleable && entry == Entry::PollTracked;
    // The topology this collection starts from, read before anything can change it (and before the pause).
    let epoch_token = if tracked {
        super::epoch::collector_token(DOMAIN_MIRROR.get())
    } else if count_work {
        super::epoch::stable_token()
    } else {
        None
    };
    if tracked && epoch_token.is_none() {
        collector_abort("no graph epoch at a tracked safepoint");
    }
    #[cfg(any(test, feature = "debug-runtime"))]
    if let Err(message) = check_internal_max() {
        collector_abort(&message);
    }
    #[cfg(any(test, feature = "debug-runtime"))]
    let expected = if trial && entry != Entry::Force { oracle::full_garbage() } else { None };
    let pause_t0 = timing_now(timing);
    // One borrow for the certificate, the pruning and, without either, the batch.
    let taken = RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let miss = match epoch_token.filter(|_| tracked).map(|token| settle_certified(&mut runtime, token)) {
            Some(Ok((taken, sp_now))) => return Err((taken, sp_now, Outcome::CertifiedNoop)),
            Some(Err(miss)) => Some(miss as usize),
            None => settleable.then_some(MISS_LEGACY),
        };
        #[cfg(test)]
        let enabled = !tests_hooks::PRUNE_DISABLED.get();
        #[cfg(not(test))]
        let enabled = true;
        if tracked && enabled && !runtime.policy.full_due() {
            let RuntimeState { policy, controls, owner_hint, .. } = &mut *runtime;
            #[cfg(any(test, feature = "debug-runtime"))]
            let before = policy.candidates().unwrap_or_default();
            let t0 = timing_now(timing);
            probe_event("prune");
            let pruned = policy.prune(controls, owner_hint);
            let ns = t0.zip(timing_now(timing)).map_or(0, |(t0, t1)| elapsed_ns(t0, t1));
            #[cfg(any(test, feature = "debug-runtime"))]
            oracle::check_proofs(expected.as_deref(), before, if pruned.settles() { None } else { policy.candidates() });
            note_pruned(cause, pruned, ns);
            if pruned.settles() {
                let (taken, sp_now) = consume_empty(&mut runtime);
                return Err((taken, sp_now, Outcome::PrunedNoop));
            }
        }
        probe_event("take_work");
        let batch = CyclePolicy::take_work(&mut runtime.policy, entry == Entry::Force);
        probe_event("take_generation");
        let taken = runtime.trigger.take_generation();
        Ok((batch, taken, runtime.trigger.safepoints, miss))
    });
    let (batch, taken, sp_now, miss) = match taken {
        Ok(work) => work,
        Err((taken, sp_now, outcome)) => {
            #[cfg(any(test, feature = "debug-runtime"))]
            oracle::check(expected.as_deref(), &[], entry, epoch_token, if outcome == Outcome::CertifiedNoop { "certified no-op" } else { "pruned no-op" });
            if outcome == Outcome::CertifiedNoop {
                note_certified(cause, pause_t0);
            }
            record_noop(taken, sp_now, pause_t0);
            std::mem::forget(guard);
            return outcome;
        }
    };
    if let Some(miss) = miss {
        MISSES.with(|m| m[miss].set(m[miss].get() + 1));
    }
    let full = matches!(batch, policy::Batch::Full);
    #[cfg(test)]
    if PANIC_AFTER_TAKE.get() {
        panic!("test: panic after the work batch was taken");
    }
    probe_event("analyze_with");
    // Only code that reports every edge with its owner keeps the bounds that prove a boundary (GRAPH-COVERAGE, RFC 0008 §9.6).
    #[cfg(test)]
    let truncate = tracked && !tests_hooks::TRUNCATION_DISABLED.get();
    #[cfg(not(test))]
    let truncate = tracked;
    #[cfg_attr(not(test), allow(unused_mut))]
    let mut analysis = match policy::analyze_batch(batch, truncate) {
        Ok(analysis) => analysis,
        Err(e) => collector_abort(&format!("{e:?}")),
    };
    #[cfg(test)]
    if tests_hooks::LOSE_ONE_GARBAGE.get() {
        analysis.garbage.pop();
    }
    #[cfg(any(test, feature = "debug-runtime"))]
    {
        oracle::check_boundary(expected.as_deref(), &analysis.boundary);
        oracle::check(expected.as_deref(), &analysis.garbage, entry, epoch_token, "analysis");
    }
    probe_event("charge");
    RUNTIME.with(|runtime| {
        let policy = &mut runtime.borrow_mut().policy;
        CyclePolicy::charge(policy, full, analysis.stats);
        // The batch was the whole buffer, so no garbage in it means none in D (Theorem R, §9.6). Every other real
        // analysis leaves no certificate behind.
        if let Some(memo) = policy.memo() {
            match epoch_token.filter(|_| tracked && analysis.garbage.is_empty()) {
                Some(token) => memo.certify(token),
                None => memo.invalidate(),
            }
        }
    });
    let destroy_t0 = timing_now(timing);
    if let Some(at) = destroy_t0.filter(|_| !analysis.garbage.is_empty()) {
        // Before the transaction, so its own `changed` finds the interval closed and reads no clock.
        super::epoch::close_stable(at);
    }
    let (reclaim_ns, reclaim_end) = match destroy_set::destroy_set_timed(&analysis.garbage, timing) {
        Ok(r) => r,
        Err(e) => collector_abort(&format!("destroy_set rejected the collector's own garbage set: {e:?}")),
    };
    let destroy_end = timing_now(timing);
    if let Some(at) = destroy_end {
        super::epoch::open_stable(at);
    }
    let left_pending = RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let has_pending = CyclePolicy::has_pending(&runtime.policy);
        let timing = runtime.config.timing;
        runtime.trigger.after_collection(has_pending, timing);
        sync_pending_of(&runtime);
        has_pending
    });
    let destroyed = analysis.garbage.len();
    let kind = if full { WORK_FULL } else { WORK_INCREMENTAL };
    if let (Some(p0), Some(d0), Some(d1)) = (pause_t0, destroy_t0, destroy_end) {
        let analysis_ns = elapsed_ns(p0, d0);
        let destroy_ns = elapsed_ns(d0, d1);
        let pause_ns = elapsed_ns(p0, d1);
        let cap = timing_sample_cap();
        TIMING.with(|t| {
            let mut t = t.borrow_mut();
            t.analysis_ns = t.analysis_ns.saturating_add(analysis_ns);
            t.destroy_ns = t.destroy_ns.saturating_add(destroy_ns);
            t.reclaim_ns = t.reclaim_ns.saturating_add(reclaim_ns);
            t.push_pause(pause_ns, cap);
            t.record_analysis(kind, analysis.stats, analysis.identity, destroyed, analysis_ns, destroy_ns, group_identity_cap());
            if let Some(since) = taken.pending_since {
                let age_sp = sp_now.saturating_sub(since);
                let age_ns = taken.gen_t0.map(|g0| elapsed_ns(g0, p0));
                t.record_generation(age_sp, age_ns);
            }
            if !t.first_destroy_seen {
                if destroyed > 0 {
                    t.first_destroy_seen = true;
                    t.first_prev_left_pending = t.last_left_pending;
                    t.first_gen_events = taken.gen_events;
                    t.first_destroyed = destroyed;
                    t.rlat_sp = taken.pending_since.map(|since| sp_now.saturating_sub(since));
                    t.rlat_ns = match (taken.gen_t0, reclaim_end) {
                        (Some(g0), Some(rend)) => Some(elapsed_ns(g0, rend)),
                        _ => None,
                    };
                } else {
                    t.coll_before_first_destroy = t.coll_before_first_destroy.saturating_add(1);
                }
            }
            t.last_left_pending = u64::from(left_pending);
        });
    }
    if count_work {
        record_work(kind, &analysis);
        super::epoch::note_analysis(epoch_token);
    }
    bump(|s| {
        s.collections += 1;
        s.arenas_destroyed += destroyed as u64;
        match cause {
            Cause::Forced => s.cause_forced += 1,
            Cause::Eager => s.cause_eager += 1,
            Cause::Active => s.cause_active += 1,
            Cause::Pressure => s.cause_pressure += 1,
            Cause::PressureEmpty => s.cause_pressure_empty += 1,
        }
    });
    std::mem::forget(guard);
    Outcome::Collected(destroyed)
}

/// Settles the pending generation if the certificate proves that D has no garbage, consuming exactly what an empty
/// collection would; otherwise changes nothing a collection could see.
#[inline]
pub(super) fn settle_certified(runtime: &mut RuntimeState, token: super::epoch::GraphEpochToken) -> Result<(TakenGeneration, u64), policy::Miss> {
    runtime.policy.memo().expect("only R policies settle by certificate").check(token)?;
    Ok(consume_empty(runtime))
}

/// Consumes the pending generation exactly as a collection that found nothing.
fn consume_empty(runtime: &mut RuntimeState) -> (TakenGeneration, u64) {
    runtime.policy.consume_settled();
    let taken = runtime.trigger.take_generation();
    let (has_pending, timing) = (CyclePolicy::has_pending(&runtime.policy), runtime.config.timing);
    runtime.trigger.after_collection(has_pending, timing);
    sync_pending_of(runtime);
    (taken, runtime.trigger.safepoints)
}

fn note_pruned(cause: Cause, pruned: policy::Pruned, ns: u64) {
    let mut p = PRUNE.get();
    p.ns = p.ns.saturating_add(ns);
    p.max_ns = p.max_ns.max(ns);
    p.seeds.original += pruned.original;
    p.seeds.checked += pruned.checked;
    p.seeds.hits += pruned.hits;
    p.seeds.unknown += pruned.unknown;
    p.seeds.propagated += pruned.propagated;
    p.seeds.units += pruned.units;
    p.seeds.propagations += pruned.propagations;
    p.seeds.propagation_misses += pruned.propagation_misses;
    p.seeds.hint_attempts += pruned.hint_attempts;
    p.seeds.hint_hits += pruned.hint_hits;
    p.seeds.hint_units += pruned.hint_units;
    for (total, n) in p.seeds.hint_misses.iter_mut().zip(pruned.hint_misses) {
        *total += n;
    }
    match cause {
        _ if !pruned.settles() => p.analyses += 1,
        Cause::Active => p.noop_active += 1,
        // `PressureEmpty` has no candidate, so nothing of it is pruned.
        _ => p.noop_pressure += 1,
    }
    PRUNE.set(p);
}

fn note_certified(cause: Cause, t0: Option<Instant>) {
    let ns = t0.zip(timing_now(t0.is_some())).map(|(t0, t1)| elapsed_ns(t0, t1));
    MEMO.with_borrow_mut(|m| {
        match cause {
            Cause::Active => m.noop_active += 1,
            Cause::Pressure => m.noop_pressure += 1,
            Cause::PressureEmpty => m.noop_pressure_empty += 1,
            Cause::Forced | Cause::Eager => unreachable!("never settled by a certificate"),
        }
        if let Some(ns) = ns {
            m.ns = m.ns.saturating_add(ns);
            m.max_ns = m.max_ns.max(ns);
        }
    });
}

/// The generation of a no-op, kept apart from the collections and their pauses.
fn record_noop(taken: TakenGeneration, sp_now: u64, t0: Option<Instant>) {
    if let Some(p0) = t0 {
        TIMING.with_borrow_mut(|t| {
            if let Some(since) = taken.pending_since {
                t.record_generation(sp_now.saturating_sub(since), taken.gen_t0.map(|g0| elapsed_ns(g0, p0)));
            }
            t.last_left_pending = 0;
        });
    }
}

/// Differential oracle (RFC 0008 §9.6), absent from the release archive: what a `Full` analysis would destroy, compared
/// with what the collection is about to do. Its work is charged to nobody.
#[cfg(any(test, feature = "debug-runtime"))]
mod oracle {
    use super::super::epoch::GraphEpochToken;
    use super::super::{policy, ArenaId, RUNTIME};
    use super::{collector_abort, Entry};

    fn ids(garbage: &[ArenaId]) -> Vec<usize> {
        let mut ids: Vec<usize> = garbage.iter().map(|id| id.as_usize()).collect();
        ids.sort_unstable();
        ids
    }

    /// `None` when a test withheld an event on purpose, so R may legitimately miss garbage.
    pub(super) fn full_garbage() -> Option<Vec<usize>> {
        #[cfg(test)]
        if super::tests_hooks::CI_BROKEN.get() {
            super::tests_hooks::ORACLE_SKIPPED.set(super::tests_hooks::ORACLE_SKIPPED.get() + 1);
            return None;
        }
        match policy::analyze_with(policy::Batch::Full) {
            Ok(analysis) => Some(ids(&analysis.garbage)),
            Err(e) => collector_abort(&format!("{e:?}")),
        }
    }

    /// No candidate that pruning took out may be garbage. Comparing the results is not enough: another candidate may reach the same arena.
    pub(super) fn check_proofs(expected: Option<&[usize]>, before: Vec<ArenaId>, after: Option<Vec<ArenaId>>) {
        let Some(expected) = expected else { return };
        let kept = ids(&after.unwrap_or_default());
        let wrong: Vec<usize> = ids(&before).into_iter().filter(|id| kept.binary_search(id).is_err() && expected.binary_search(id).is_ok()).collect();
        if !wrong.is_empty() {
            collector_abort(&format!("garbage oracle: pruned as live but garbage: {wrong:?}, expected={expected:?}"));
        }
    }

    /// No arena a truncated closure stopped at may be garbage: what is behind it would leak, and another candidate may hide that here.
    pub(super) fn check_boundary(expected: Option<&[usize]>, boundary: &[ArenaId]) {
        let Some(expected) = expected else { return };
        let wrong: Vec<usize> = ids(boundary).into_iter().filter(|id| expected.binary_search(id).is_ok()).collect();
        if !wrong.is_empty() {
            collector_abort(&format!("garbage oracle: the closure stopped at garbage: {wrong:?}, expected={expected:?}"));
        }
    }

    pub(super) fn check(expected: Option<&[usize]>, actual: &[ArenaId], entry: Entry, token: Option<GraphEpochToken>, what: &str) {
        let Some(expected) = expected else { return };
        let actual = ids(actual);
        if actual != expected {
            let (mode, memo) = RUNTIME.with(|r| {
                let mut r = r.borrow_mut();
                (r.config.mode, format!("{:?}", r.policy.memo()))
            });
            collector_abort(&format!(
                "garbage oracle: {what} differs from Full: entry={entry:?} policy={} epoch={token:?} expected={expected:?} actual={actual:?} memo={memo}",
                mode.as_str()
            ));
        }
    }
}

/// Out of line: ordinary runs must not pay for the diagnostic counters (#498).
#[cold]
#[inline(never)]
fn record_work(kind: usize, analysis: &policy::Analysis) {
    WORK.with_borrow_mut(|w| w[kind].record(&analysis.stats, analysis.seeds, analysis.garbage.len()));
}

fn blocked() -> Outcome {
    bump(|s| s.blocked += 1);
    Outcome::Blocked
}

/// Body of `bork_gc_poll` and `bork_gc_poll_tracked`.
pub(super) fn poll(entry: Entry) {
    let _ = collect_once(entry);
}

/// Test harness: a Full collection at a stable operation boundary the caller establishes (no open observation under
/// construction, no drain, no borrow). Returns the number of arenas destroyed, `-1` before the gate, `-2` when blocked.
/// It runs the production pipeline; a domain that is not the owner never writes the global pending flag.
#[cfg(test)]
pub(super) fn force_collect() -> i64 {
    match collect_once(Entry::Force) {
        Outcome::Collected(n) => i64::try_from(n).expect("arena count fits i64"),
        Outcome::PreGate => -1,
        Outcome::Blocked => -2,
        Outcome::NotOwner => unreachable!("a forced collection does not need ownership"),
        Outcome::Skipped | Outcome::Deferred | Outcome::CertifiedNoop | Outcome::PrunedNoop => unreachable!("a forced collection always analyses"),
    }
}
