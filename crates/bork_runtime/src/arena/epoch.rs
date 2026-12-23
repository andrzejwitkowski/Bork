//! Graph Mutation Epoch (#499, RFC 0008 §9.5). The epoch changes whenever the set D of live dynamic arenas, or the
//! multiset E of counted `(owner in D, target)` edges, may have changed. It proves topology only, never liveness: the
//! liveness certificate (`policy::Memo`, RFC 0008 §9.6), the one collection decision that reads it, adds the rest.
//!
//! False positives are allowed, false negatives are not: every new path that changes D or E needs a `changed` call
//! and a regression test.

use std::cell::Cell;
use std::time::Instant;

use super::collector::{elapsed_ns, epoch_now, fmt_opt_u64};
use super::{gc_config, in_transaction, RUNTIME};

thread_local! {
    /// 0 = no epoch (collection off, or the backward gate is closed). One runtime per thread, so this is per domain.
    /// Const-initialised and without destructor: hooks read it without borrowing `RUNTIME`, teardown included.
    static EPOCH: Cell<u64> = const { Cell::new(0) };
    /// Telemetry, set by `activate` and never read by any decision. No destructor: hooks may run during teardown.
    static DIAGNOSE: Cell<bool> = const { Cell::new(false) };
    static DIAG: Cell<Diag> = const { Cell::new(Diag::ZERO) };
}

/// Per-domain telemetry (#499): O(1), meaningful only while `DIAGNOSE` is set.
#[derive(Clone, Copy)]
pub(super) struct Diag {
    /// Indexed by `Hook`. Every entry is at most the epoch value, whose overflow is fatal, so none can overflow first.
    causes: [u64; 7],
    unchanged_analyses: u64,
    comparable_analyses: u64,
    /// Analyses of an active domain that got no stable token: a diagnostic failure, never a hit.
    missing_tokens: u64,
    /// Token of the previous real analysis, `None` included.
    previous: Option<GraphEpochToken>,
    /// Timing only: start of the observation window and of the open stable interval.
    observed_from: Option<Instant>,
    stable_from: Option<Instant>,
    stable_ns: u64,
}

impl Diag {
    const ZERO: Diag = Diag {
        causes: [0; 7],
        unchanged_analyses: 0,
        comparable_analyses: 0,
        missing_tokens: 0,
        previous: None,
        observed_from: None,
        stable_from: None,
        stable_ns: 0,
    };

    fn close(&mut self, at: Instant) {
        if let Some(from) = self.stable_from.take() {
            self.stable_ns = self.stable_ns.saturating_add(elapsed_ns(from, at));
        }
    }
}

fn update(f: impl FnOnce(&mut Diag)) {
    let mut diag = DIAG.get();
    f(&mut diag);
    DIAG.set(diag);
}

/// Which mutation path reported the change (H1-H7 of the plan).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hook {
    Create,
    Destroy,
    Attribute,
    Register,
    Store,
    MoveDrop,
    Callback,
}

pub(crate) fn active() -> bool {
    EPOCH.get() != 0
}

#[cfg(test)]
pub(super) fn set_value(value: u64) {
    EPOCH.set(value);
}

/// The backward gate opened in the collecting domain.
pub(super) fn activate(diagnose: bool, timing: bool) {
    EPOCH.set(1);
    DIAGNOSE.set(diagnose);
    let observed_from = timing.then(epoch_now);
    DIAG.set(Diag { observed_from, ..Diag::ZERO });
}

pub(super) fn deactivate() {
    EPOCH.set(0);
    DIAGNOSE.set(false);
    DIAG.set(Diag::ZERO);
}

pub(crate) fn changed(hook: Hook) {
    let value = EPOCH.get();
    if value == 0 {
        return;
    }
    #[cfg(test)]
    if DISABLED.get() == Some(hook) {
        return;
    }
    // A reused value would be a false negative.
    EPOCH.set(value.checked_add(1).unwrap_or_else(|| gc_config::fatal("graph epoch overflow")));
    if DIAGNOSE.get() {
        record(hook);
    }
}

#[cold]
#[inline(never)]
fn record(hook: Hook) {
    update(|d| {
        d.causes[hook as usize] += 1;
        // The clock is read only for the change that ends an open interval.
        if d.stable_from.is_some() {
            d.close(epoch_now());
        }
    });
}

/// An analysis has run; `token` is the topology it started from, taken before it and its destruction. `previous` is
/// always overwritten, so a missing token never leaves an older one to be compared as the preceding analysis.
pub(super) fn note_analysis(token: Option<GraphEpochToken>) {
    if !DIAGNOSE.get() {
        return;
    }
    update(|d| {
        if token.is_none() {
            d.missing_tokens = d.missing_tokens.saturating_add(1);
        }
        if d.previous.zip(token).is_some_and(|(a, b)| a.domain == b.domain) {
            d.comparable_analyses = d.comparable_analyses.saturating_add(1);
            if epoch_matches(d.previous, token) {
                d.unchanged_analyses = d.unchanged_analyses.saturating_add(1);
            }
        }
        d.previous = token;
    });
}

/// The collection is about to destroy arenas (timing only, `at` = the existing destroy start stamp).
pub(super) fn close_stable(at: Instant) {
    update(|d| d.close(at));
}

/// A collection finished at a stable point (timing only). An interval that survived it keeps its start.
pub(super) fn open_stable(at: Instant) {
    if EPOCH.get() != 0 && DIAGNOSE.get() {
        update(|d| {
            d.stable_from.get_or_insert(at);
        });
    }
}

/// The `bork gc epoch:` record. Reads the open interval without closing it.
pub(super) fn report_line(at: &str) -> String {
    let value = EPOCH.get();
    let d = DIAG.get();
    let (stable, observed) = match d.observed_from {
        Some(from) => {
            let now = epoch_now();
            let open = d.stable_from.map_or(0, |s| elapsed_ns(s, now));
            (Some(d.stable_ns.saturating_add(open)), Some(elapsed_ns(from, now)))
        }
        None => (None, None),
    };
    let [create, destroy, attribute, register, store, move_drop, callback] = d.causes;
    format!(
        "bork gc epoch: at={at} epoch={} invalidations={} gate_activations={} invalidations_create={create} invalidations_destroy={destroy} invalidations_attribute={attribute} invalidations_register={register} invalidations_store={store} invalidations_move_drop={move_drop} invalidations_callback={callback} unchanged_analyses={} comparable_analyses={} missing_tokens={} stable_ns={} observed_ns={}",
        fmt_opt_u64((value != 0).then_some(value)),
        value.saturating_sub(1),
        // The gate opens once per domain, and the epoch is nonzero from then on.
        u8::from(value != 0),
        d.unchanged_analyses,
        d.comparable_analyses,
        d.missing_tokens,
        fmt_opt_u64(stable),
        fmt_opt_u64(observed),
    )
}

/// Size of the telemetry state, for the memory audit.
#[cfg(test)]
pub(super) const DIAG_BYTES: usize = std::mem::size_of::<Diag>() + std::mem::size_of::<bool>();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GraphEpochToken {
    domain: u64,
    value: u64,
}

impl GraphEpochToken {
    /// The graph has not changed since the token was taken. Needs no `RUNTIME` borrow and, unlike `stable_token`, says
    /// nothing about stability. A thread has one runtime, so the token's domain is this thread's.
    pub(super) fn is_current(self) -> bool {
        EPOCH.get() == self.value
    }

    #[cfg(test)]
    pub(super) fn from_parts(domain: u64, value: u64) -> Self {
        Self { domain, value }
    }

    #[cfg(test)]
    pub(super) fn parts(self) -> (u64, u64) {
        (self.domain, self.value)
    }
}

/// `None` is never a hit, not even against `None`.
pub(crate) fn epoch_matches(a: Option<GraphEpochToken>, b: Option<GraphEpochToken>) -> bool {
    a.is_some() && a == b
}

/// The token, only in a stable runtime state. The caller must also be at a MIR operation boundary (the collector's
/// entry, or a test between operations): no runtime flag can show that.
pub(crate) fn stable_token() -> Option<GraphEpochToken> {
    let value = EPOCH.get();
    if value == 0 || in_transaction() {
        return None;
    }
    let domain = RUNTIME.with(|r| r.try_borrow_mut().ok().and_then(|r| r.domain))?;
    Some(GraphEpochToken { domain, value })
}

/// `stable_token` for the collector, which has already ruled out a borrow, a transaction and a closed gate, and polls only
/// in the domain it owns.
pub(super) fn collector_token(domain: u64) -> Option<GraphEpochToken> {
    let value = EPOCH.get();
    (value != 0 && domain != 0).then_some(GraphEpochToken { domain, value })
}

// Test-only mutation switch: proves the oracle notices a missing hook.
#[cfg(test)]
thread_local! {
    pub(super) static DISABLED: Cell<Option<Hook>> = const { Cell::new(None) };
}

// The snapshot oracle: debug and test builds only. It never reads the telemetry above.
#[cfg(any(test, feature = "debug-runtime"))]
pub(crate) use oracle::*;

#[cfg(any(test, feature = "debug-runtime"))]
mod oracle {
    use std::cell::RefCell;

    use super::super::{policy, ArenaState, RUNTIME};
    use super::{epoch_matches, stable_token, GraphEpochToken};

    #[cfg(test)]
    pub(crate) fn current_value() -> u64 {
        super::EPOCH.get()
    }

    /// D and E re-traced from the drop registries, both sorted; E keeps multiplicity.
    #[derive(Default)]
    struct Snapshot {
        d: Vec<usize>,
        e: Vec<(usize, usize)>,
    }

    fn snapshot() -> Snapshot {
        RUNTIME.with(|runtime| {
            let mut s = Snapshot::default();
            let mut scratch = Vec::new();
            for (id, c) in runtime.borrow().controls.iter() {
                if c.state != ArenaState::Alive || !policy::is_dynamic(c.mode) {
                    continue;
                }
                let owner = id.as_usize();
                s.d.push(owner);
                for entry in c.drops() {
                    // SAFETY: registered values are initialized and live while the entry exists.
                    unsafe {
                        crate::trace::for_each_lease(entry, &mut scratch, &mut |lease| match lease {
                            crate::trace::Lease::Root { target } | crate::trace::Lease::Handle { target, .. } => s.e.push((owner, target)),
                        });
                    }
                }
            }
            s.d.sort_unstable();
            s.e.sort_unstable();
            s
        })
    }

    /// The first element whose multiplicity differs between two sorted slices, with both counts.
    fn first_difference<T: Ord + Copy>(old: &[T], new: &[T]) -> Option<(T, usize, usize)> {
        let at = old.iter().zip(new).position(|(a, b)| a != b).unwrap_or(old.len().min(new.len()));
        let item = match (old.get(at), new.get(at)) {
            (Some(&a), Some(&b)) => a.min(b),
            (Some(&a), None) => a,
            (None, Some(&b)) => b,
            (None, None) => return None,
        };
        let count = |s: &[T]| s.iter().filter(|&&x| x == item).count();
        Some((item, count(old), count(new)))
    }

    thread_local! {
        static LAST: RefCell<Option<(GraphEpochToken, Snapshot)>> = const { RefCell::new(None) };
    }

    /// Fails if the token equals the previous checkpoint's although D or E differ. O(arenas + registry entries).
    pub(crate) fn checkpoint() -> Result<(), String> {
        let Some(token) = stable_token() else { return Ok(()) };
        let now = snapshot();
        // Taken out first and stored last, so one difference is reported once.
        let previous = LAST.take();
        let result = match &previous {
            Some((before, old)) if epoch_matches(Some(*before), Some(token)) => compare(*before, token, old, &now),
            _ => Ok(()),
        };
        LAST.set(Some((token, now)));
        result
    }

    fn compare(before: GraphEpochToken, token: GraphEpochToken, old: &Snapshot, now: &Snapshot) -> Result<(), String> {
        if let Some((arena, was, is)) = first_difference(&old.d, &now.d) {
            return Err(format!("graph epoch {before:?} -> {token:?}: D changed, arena {arena}: {was} -> {is}"));
        }
        if let Some(((owner, target), was, is)) = first_difference(&old.e, &now.e) {
            return Err(format!("graph epoch {before:?} -> {token:?}: E changed, edge {owner} -> {target}: {was} -> {is}"));
        }
        Ok(())
    }
}
