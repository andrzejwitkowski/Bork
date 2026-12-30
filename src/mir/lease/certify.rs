//! Separation of the mutable fixpoint solver (`Working`), its immutable output (`Solution`),
//! and the frozen replay pass (`certify` in Step 5).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};

use super::super::body::BlockId;
use super::Report;

struct Working<S> {
    at: HashMap<usize, S>,
    queue: VecDeque<usize>,
}

/// Immutable block-entry states produced by [`solve`].
/// Callers read states through [`Solution::get`] and cannot mutate or repair the solution.
pub(super) struct Solution<S> {
    at: BTreeMap<usize, S>,
}

impl<S> Solution<S> {
    pub(super) fn get(&self, bi: usize) -> Option<&S> {
        self.at.get(&bi)
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = usize> + '_ {
        self.at.keys().copied()
    }
}

/// Forward worklist solver from block `0`. Unreachable blocks are never analysed.
pub(super) fn solve<S: Clone + PartialEq>(
    entry: S,
    succs: &dyn Fn(usize) -> Vec<BlockId>,
    step: &dyn Fn(usize, &mut S, &mut Report),
    edges: &dyn Fn(usize, &S) -> Vec<Option<Cow<'_, S>>>,
    join: &dyn Fn(&S, &S) -> S,
) -> Solution<S> {
    let mut w = Working { at: HashMap::from([(0, entry)]), queue: VecDeque::from([0usize]) };
    while let Some(bi) = w.queue.pop_front() {
        count!(lease_iters, 1);
        let mut st = w.at[&bi].clone();
        step(bi, &mut st, &mut |_, _| {});
        let nexts = succs(bi);
        for (next, edge) in nexts.into_iter().zip(edges(bi, &st)) {
            let Some(edge) = edge else { continue };
            let n = next.0 as usize;
            let merged = match w.at.get(&n) {
                None => edge.into_owned(),
                Some(old) if old == edge.as_ref() => continue,
                Some(old) => join(old, edge.as_ref()),
            };
            if w.at.get(&n) != Some(&merged) {
                w.at.insert(n, merged);
                w.queue.push_back(n);
            }
        }
    }
    Solution { at: w.at.into_iter().collect() }
}
