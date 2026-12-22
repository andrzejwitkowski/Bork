//! Graph Mutation Epoch (#499, RFC 0008 §9.5). The epoch changes whenever the set D of live dynamic arenas, or the
//! multiset E of counted `(owner in D, target)` edges, may have changed. It proves topology only, never liveness, and
//! no collection decision reads it.
//!
//! False positives are allowed, false negatives are not: every new path that changes D or E needs a `changed` call
//! and a regression test.

use std::cell::Cell;

use super::gc_config;

thread_local! {
    /// 0 = no epoch (collection off, or the backward gate is closed). One runtime per thread, so this is per domain.
    /// Const-initialised and without destructor: hooks read it without borrowing `RUNTIME`, teardown included.
    static EPOCH: Cell<u64> = const { Cell::new(0) };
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
pub(super) fn activate() {
    EPOCH.set(1);
}

pub(super) fn deactivate() {
    EPOCH.set(0);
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
    let _ = hook;
    // A reused value would be a false negative.
    EPOCH.set(value.checked_add(1).unwrap_or_else(|| gc_config::fatal("graph epoch overflow")));
}

// Test-only mutation switch: proves the oracle notices a missing hook.
#[cfg(test)]
thread_local! {
    pub(super) static DISABLED: Cell<Option<Hook>> = const { Cell::new(None) };
}

// shortcut: the token and its comparison exist only for the oracle; #500 (M9c) lifts the `cfg`.
#[cfg(any(test, feature = "debug-runtime"))]
pub(crate) use oracle::*;

#[cfg(any(test, feature = "debug-runtime"))]
mod oracle {
    use std::cell::RefCell;

    use super::super::{policy, ArenaState, AWAITING, IN_DESTRUCTION, PENDING, RUNTIME};
    use super::EPOCH;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct GraphEpochToken {
        pub(crate) domain: u64,
        pub(crate) value: u64,
    }

    /// `None` is never a hit, not even against `None`.
    pub(crate) fn epoch_matches(a: Option<GraphEpochToken>, b: Option<GraphEpochToken>) -> bool {
        a.is_some() && a == b
    }

    #[cfg(test)]
    pub(crate) fn current_value() -> u64 {
        EPOCH.get()
    }

    /// The token, only in a stable runtime state. The caller must also be at a MIR operation boundary (the collector's
    /// entry, or a test between operations): no runtime flag can show that.
    pub(crate) fn stable_token() -> Option<GraphEpochToken> {
        let value = EPOCH.get();
        if value == 0 || IN_DESTRUCTION.get() || PENDING.with(|q| !q.borrow().is_empty()) || AWAITING.get() != 0 {
            return None;
        }
        let domain = RUNTIME.with(|r| r.try_borrow_mut().ok().and_then(|r| r.domain))?;
        Some(GraphEpochToken { domain, value })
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
        // The new snapshot is kept either way, so one difference is reported once.
        LAST.with_borrow_mut(|last| {
            if let Some((before, old)) = last.replace((token, now)) {
                let now = &last.as_ref().expect("just stored").1;
                if epoch_matches(Some(before), Some(token)) {
                    if let Some((arena, was, is)) = first_difference(&old.d, &now.d) {
                        return Err(format!("graph epoch {before:?} -> {token:?}: D changed, arena {arena}: {was} -> {is}"));
                    }
                    if let Some(((owner, target), was, is)) = first_difference(&old.e, &now.e) {
                        return Err(format!("graph epoch {before:?} -> {token:?}: E changed, edge {owner} -> {target}: {was} -> {is}"));
                    }
                }
            }
            Ok(())
        })
    }
}
