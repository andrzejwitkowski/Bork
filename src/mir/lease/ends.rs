//! Whose end may end what a handle points to (#591).
//!
//! `S::carrier` holds a set of these for every `Ref` local and everything that leads to an object (`leads_to_object`). They are **obligations**: each one names something that
//! has to outlive the handle, and none of them is a proof of an owner, a target or a protection. That is why they have a type of their own
//! and are no variants of `Own`: a rule that looks for evidence cannot match one by accident.
//!
//! A handle may hold no lease (`Arena`, `Borrow`: RFC 0008 5.2). It is then good only as long as the arena of the object it was read from,
//! and that arena is kept by something: its region, the end owners of its strong root, or the pin of an observation.
//!
//! Where they are asked: a temporary, and the return slot, when a region ends (`close`) or an observation (`end_observation`); a handle whose
//! observation is over, at every use that goes on to its target (`needs_kept`). Copies, joins and call results keep them.

use std::collections::{BTreeMap, BTreeSet};

use super::Own;
use crate::mir::body::Local;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum End {
    /// This arena ends. `AnyScoped`: one that nothing is known about.
    Arena(Own),
    /// The observation in this slot ends.
    Pin(Local),
    /// The observation that was in this slot has ended. A new one in the same slot keeps something else.
    Gone(Local),
}

pub(super) type Ends = BTreeSet<End>;

pub(super) fn arena(o: Own) -> Ends {
    BTreeSet::from([End::Arena(o)])
}

pub(super) fn arenas(owners: impl IntoIterator<Item = Own>) -> Ends {
    owners.into_iter().map(End::Arena).collect()
}

/// No fact is an unknown obligation, not "no obligations".
pub(super) fn unknown_end() -> Ends {
    arena(Own::AnyScoped)
}

/// Obligations only grow at a join: what either path knows stays, and a path without an entry adds the unknown one.
pub(super) fn join_ends(a: &BTreeMap<Local, Ends>, b: &BTreeMap<Local, Ends>) -> BTreeMap<Local, Ends> {
    let mut out = a.clone();
    for (l, ends) in b {
        out.entry(*l).or_insert_with(unknown_end).extend(ends);
    }
    for (l, ends) in &mut out {
        if !b.contains_key(l) {
            ends.extend(unknown_end());
        }
    }
    out
}

/// The observation in slot `o` ends, or a new one takes the slot: whatever the old one kept is no longer kept by it.
pub(super) fn end_pin(ends: &mut Ends, o: Local) {
    if ends.remove(&End::Pin(o)) {
        ends.insert(End::Gone(o));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mir::body::RegionId;

    const L: Local = Local(4);
    const O: Local = Local(9);

    fn one(ends: Ends) -> BTreeMap<Local, Ends> {
        BTreeMap::from([(L, ends)])
    }

    #[test]
    fn a_join_with_a_path_that_knows_nothing_keeps_every_obligation() {
        let known = BTreeSet::from([End::Arena(Own::Lex(RegionId(1))), End::Pin(O), End::Gone(Local(8))]);
        let want: Ends = known.iter().copied().chain(unknown_end()).collect();
        assert_eq!(join_ends(&one(known.clone()), &BTreeMap::new())[&L], want);
        assert_eq!(join_ends(&BTreeMap::new(), &one(known))[&L], want);
    }

    #[test]
    fn a_join_is_the_union_in_either_order_and_adds_nothing_when_both_paths_know() {
        let (a, b) = (one(arena(Own::Lex(RegionId(1)))), one(BTreeSet::from([End::Pin(O)])));
        let want = one(BTreeSet::from([End::Arena(Own::Lex(RegionId(1))), End::Pin(O)]));
        assert_eq!(join_ends(&a, &b), want);
        assert_eq!(join_ends(&b, &a), want);
        assert_eq!(join_ends(&want, &want), want);
        // A path on which the handle is `None` has an entry, the empty one.
        assert_eq!(join_ends(&a, &one(Ends::new())), a);
    }

    #[test]
    fn a_pin_that_ended_does_not_come_back_with_the_slot() {
        let mut old = BTreeSet::from([End::Pin(O), End::Pin(Local(8))]);
        end_pin(&mut old, O);
        assert_eq!(old, BTreeSet::from([End::Gone(O), End::Pin(Local(8))]));
        // Joined with a handle read under the new observation in the slot, the old way stays ended.
        let joined = join_ends(&one(old), &one(BTreeSet::from([End::Pin(O)])));
        assert!(joined[&L].contains(&End::Gone(O)) && joined[&L].contains(&End::Pin(O)));
    }
}
