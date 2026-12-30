//! Separation of the mutable fixpoint solver (`Working`), its immutable output (`Solution`),
//! and the frozen checker (`certify`) implementing C1 and C2 (RFC 0009 §4).
//!
//! C3 (cell raises) and C4 (cell-to-cell edges) are the extension boundary for #533:
//! E2a has no shared cells, so `certify` checks flow states and edges only.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;

use super::super::body::{BlockId, Operand, TermKind};
use super::{join, BlockOut, Ctx, Found, ObsSt, Own, Report, S};

struct Working<S> {
    at: HashMap<usize, S>,
    queue: VecDeque<usize>,
}

/// Immutable block-entry states produced by [`solve`].
/// Callers read states through [`Solution::get`] and cannot mutate or repair the solution outside tests.
pub(super) struct Solution<S> {
    at: BTreeMap<usize, S>,
}

impl<S> Solution<S> {
    pub(super) fn get(&self, bi: usize) -> Option<&S> {
        self.at.get(&bi)
    }

    #[cfg(test)]
    pub(super) fn keys(&self) -> impl Iterator<Item = usize> + '_ {
        self.at.keys().copied()
    }

    #[cfg(test)]
    pub(super) fn insert_for_test(&mut self, bi: usize, st: S) {
        self.at.insert(bi, st);
    }

    #[cfg(test)]
    pub(super) fn remove_for_test(&mut self, bi: usize) -> Option<S> {
        self.at.remove(&bi)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::mir) enum Rule {
    C1,
    C2,
    C5,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::mir) struct Uncertified {
    pub(in crate::mir) rule: Rule,
    pub(in crate::mir) at: BlockId,
    pub(in crate::mir) to: Option<BlockId>,
    pub(in crate::mir) what: String,
}

impl fmt::Display for Uncertified {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "internal certificate error ({:?}) at bb{}", self.rule, self.at.0)?;
        if let Some(to) = self.to {
            write!(f, " -> bb{}", to.0)?;
        }
        write!(f, ": {}", self.what)
    }
}

/// Result of one body that passed C1 and C2. Private fields: constructed only by [`certify`].
pub(super) struct LocallyChecked {
    found: Found,
    sp_found: Found,
    outs: BTreeMap<usize, BlockOut>,
}

impl LocallyChecked {
    pub(super) fn into_parts(self) -> (Found, Found, BTreeMap<usize, BlockOut>) {
        (self.found, self.sp_found, self.outs)
    }
}

/// `e <= x` in the argument order `join` promises to cover (the right operand is covered by the result).
pub(super) fn leq(e: &S, x: &S, join: &dyn Fn(&S, &S) -> S) -> bool {
    #[cfg(test)]
    if active_fault().reverse_leq {
        return e == x || join(e, x) == *x;
    }
    e == x || join(x, e) == *x
}

/// Structural invariant required by `join_rooted`: a root kept from one path is only sound if its arena is in `maybe`.
pub(super) fn shape(s: &S) -> Result<(), String> {
    if let Some(k) = s.rooted.keys().find(|k| !s.maybe.contains(&Own::Dyn(**k))) {
        return Err(format!("rooted arena _{} is missing from maybe", k.0));
    }
    Ok(())
}

/// Frozen proof that edge `i` of `term` is infeasible under `st`. Missing observation or empty state is never proof.
fn ruled_out(st: &S, term: &TermKind, i: usize) -> bool {
    let TermKind::Switch { value: Operand::Copy(v) | Operand::Move(v), cases, .. } = term else {
        return false;
    };
    let Some(obs) = v.is_bare().then(|| st.flag.get(&v.local).copied()).flatten() else {
        return false;
    };
    let Some(o) = st.obs.get(&obs) else {
        return false;
    };
    if o.st.is_empty() {
        return false;
    }
    let absent = match cases.get(i) {
        Some((c, _)) => *c != 0,
        None if i == cases.len() => cases.iter().all(|(c, _)| *c == 0),
        None => return false,
    };
    let banned = if absent { ObsSt::Pinned } else { ObsSt::NoPin };
    o.st.iter().all(|&x| x == banned)
}

/// Forward worklist solver from block `0`. Unreachable blocks are never analysed.
pub(super) fn solve<S: Clone + PartialEq>(
    entry: S,
    succs: &dyn Fn(usize) -> Vec<BlockId>,
    step: &dyn Fn(usize, &mut S, &mut Report),
    edges: &dyn Fn(usize, &S) -> Vec<Option<Cow<'_, S>>>,
    join: &dyn Fn(&S, &S) -> S,
) -> Solution<S> {
    #[cfg(test)]
    let _solve = SolveGuard::enter();
    #[cfg(test)]
    let (order, fault) = (TEST_ORDER.get(), active_fault());
    #[cfg(test)]
    let mut rng = match order {
        QueueOrder::Random(seed) => seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
        QueueOrder::Fifo | QueueOrder::Lifo => 1,
    };
    #[cfg(test)]
    let mut skipped_first = false;
    let mut w = Working { at: HashMap::from([(0, entry)]), queue: VecDeque::from([0usize]) };
    while let Some(bi) = pop_queue(&mut w.queue, #[cfg(test)] order, #[cfg(test)] &mut rng) {
        count!(lease_iters, 1);
        let mut st = w.at[&bi].clone();
        #[cfg(test)]
        let mut solver_rep = |si: Option<usize>, m: String| {
            if fault.emit_solver_only_diag {
                let _ = (si, m);
            }
        };
        #[cfg(not(test))]
        let mut solver_rep = |_, _| {};
        step(bi, &mut st, &mut solver_rep);
        let nexts = succs(bi);
        let outs = edges(bi, &st);
        for (next, edge) in nexts.into_iter().zip(outs) {
            let Some(edge) = edge else { continue };
            let n = next.0 as usize;
            #[cfg(test)]
            if fault.skip_first_edge_to_new && !skipped_first && !w.at.contains_key(&n) {
                skipped_first = true;
                continue;
            }
            let merged = match w.at.get(&n) {
                None => edge.into_owned(),
                Some(old) if old == edge.as_ref() => continue,
                #[cfg(test)]
                Some(old) if fault.skip_join => {
                    let _ = old;
                    continue;
                }
                Some(old) => join(old, edge.as_ref()),
            };
            if w.at.get(&n) != Some(&merged) {
                w.at.insert(n, merged);
                #[cfg(test)]
                if fault.drop_requeue {
                    continue;
                }
                w.queue.push_back(n);
            }
        }
    }
    Solution { at: w.at.into_iter().collect() }
}

fn pop_queue(
    queue: &mut VecDeque<usize>,
    #[cfg(test)] order: QueueOrder,
    #[cfg(test)] rng: &mut u64,
) -> Option<usize> {
    #[cfg(test)]
    return match order {
        QueueOrder::Fifo => queue.pop_front(),
        QueueOrder::Lifo => queue.pop_back(),
        QueueOrder::Random(_) if !queue.is_empty() => {
            *rng ^= *rng << 13;
            *rng ^= *rng >> 7;
            *rng ^= *rng << 17;
            queue.remove((*rng % queue.len() as u64) as usize)
        }
        QueueOrder::Random(_) => None,
    };
    #[cfg(not(test))]
    queue.pop_front()
}

/// Checks C1 and C2 from an immutable [`Solution`] and collects diagnostics and [`BlockOut`] once per reachable block.
/// States outside the reachable CFG are ignored; the checker never modifies or repairs `sol`.
pub(super) fn certify(cx: &Ctx<'_>, entry: &S, sol: &Solution<S>) -> Result<LocallyChecked, Uncertified> {
    let err = |rule, b: usize, to: Option<BlockId>, what: String| Uncertified { rule, at: BlockId(b as u32), to, what };
    let Some(x0) = sol.get(0) else {
        return Err(err(Rule::C1, 0, None, "missing entry state".into()));
    };
    if !leq(entry, x0, &join) {
        return Err(err(Rule::C1, 0, None, "entry state is not covered by solution".into()));
    }
    let mut reach = BTreeSet::from([0usize]);
    let mut todo = vec![0usize];
    let mut diag_by_block: BTreeMap<usize, (Found, Found)> = BTreeMap::new();
    let mut outs: BTreeMap<usize, BlockOut> = BTreeMap::new();
    while let Some(b) = todo.pop() {
        let Some(x) = sol.get(b) else {
            return Err(err(Rule::C2, b, None, "reachable block has no state".into()));
        };
        if let Err(why) = shape(x) {
            return Err(err(Rule::C2, b, None, why));
        }
        let mut st = x.clone();
        let (mut bf, mut bsp) = (Vec::new(), Vec::new());
        // #533 extension point (C3): shared-cell raises during replay will be checked here without writing.
        let out = cx.block(b, &mut st, &mut |si, m| {
            if m.starts_with("SP:") {
                bsp.push((BlockId(b as u32), si, m));
            } else {
                bf.push((BlockId(b as u32), si, m));
            }
        });
        if let Err(why) = shape(&st) {
            return Err(err(Rule::C2, b, None, why));
        }
        let succs = cx.succs(b);
        let edge_outs = cx.edges(b, &st);
        if edge_outs.len() != succs.len() {
            return Err(err(Rule::C2, b, None, format!("edges returned {} entries for {} successors", edge_outs.len(), succs.len())));
        }
        let term = cx.body.blocks[b].term.as_ref().map(|t| &t.kind);
        // #533 extension point (C4): cell-to-cell edges derived from E1 events will be checked after this loop.
        for (i, (n, e)) in succs.into_iter().zip(edge_outs).enumerate() {
            let Some(e) = e else {
                if term.is_some_and(|t| ruled_out(&st, t, i)) {
                    continue;
                }
                return Err(err(Rule::C2, b, Some(n), format!("feasible edge {i} skipped")));
            };
            let ni = n.0 as usize;
            let Some(xn) = sol.get(ni) else {
                return Err(err(Rule::C2, b, Some(n), "successor has no state".into()));
            };
            if !leq(e.as_ref(), xn, &join) {
                return Err(err(Rule::C2, b, Some(n), "edge output is not covered by successor state".into()));
            }
            if reach.insert(ni) {
                todo.push(ni);
            }
        }
        outs.insert(b, out);
        diag_by_block.insert(b, (bf, bsp));
    }
    let mut found = Vec::new();
    let mut sp_found = Vec::new();
    for (bf, bsp) in diag_by_block.into_values() {
        found.extend(bf);
        sp_found.extend(bsp);
    }
    Ok(LocallyChecked { found, sp_found, outs })
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum QueueOrder {
    #[default]
    Fifo,
    Lifo,
    Random(u64),
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Final,
    PhaseB,
    PhaseC,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SolverFault {
    pub(super) drop_requeue: bool,
    pub(super) skip_join: bool,
    pub(super) skip_first_edge_to_new: bool,
    pub(super) weaken_entry: bool,
    pub(super) skip_feasible_switch_edge: bool,
    pub(super) drop_edge_entry: bool,
    pub(super) reverse_leq: bool,
    pub(super) emit_solver_only_diag: bool,
    pub(super) only_phase: Option<Phase>,
    pub(super) only_body: Option<&'static str>,
    pub(super) only_in_solve: bool,
}

#[cfg(test)]
thread_local! {
    static TEST_ORDER: std::cell::Cell<QueueOrder> = const { std::cell::Cell::new(QueueOrder::Fifo) };
    static TEST_FAULT: std::cell::Cell<SolverFault> = const { std::cell::Cell::new(SolverFault {
        drop_requeue: false,
        skip_join: false,
        skip_first_edge_to_new: false,
        weaken_entry: false,
        skip_feasible_switch_edge: false,
        drop_edge_entry: false,
        reverse_leq: false,
        emit_solver_only_diag: false,
        only_phase: None,
        only_body: None,
        only_in_solve: false,
    }) };
    static TEST_PHASE: std::cell::Cell<Phase> = const { std::cell::Cell::new(Phase::Final) };
    static IN_SOLVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static CUR_BODY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

#[cfg(test)]
pub(super) fn active_fault() -> SolverFault {
    let f = TEST_FAULT.get();
    if f.only_phase.is_some_and(|p| p != TEST_PHASE.get()) {
        return SolverFault::default();
    }
    if f.only_body.is_some_and(|b| CUR_BODY.with(|cur| cur.borrow().as_str() != b)) {
        return SolverFault::default();
    }
    if f.only_in_solve && !IN_SOLVE.get() {
        return SolverFault::default();
    }
    f
}

#[cfg(test)]
pub(super) struct PhaseGuard(Phase);

#[cfg(test)]
impl PhaseGuard {
    pub(super) fn enter(phase: Phase) -> Self {
        Self(TEST_PHASE.replace(phase))
    }
}

#[cfg(test)]
impl Drop for PhaseGuard {
    fn drop(&mut self) {
        TEST_PHASE.set(self.0);
    }
}

#[cfg(test)]
pub(super) struct BodyGuard(String);

#[cfg(test)]
impl BodyGuard {
    pub(super) fn enter(name: &str) -> Self {
        Self(CUR_BODY.with(|c| std::mem::replace(&mut *c.borrow_mut(), name.to_string())))
    }
}

#[cfg(test)]
impl Drop for BodyGuard {
    fn drop(&mut self) {
        CUR_BODY.with(|c| *c.borrow_mut() = std::mem::take(&mut self.0));
    }
}

#[cfg(test)]
pub(super) struct SolveGuard(bool);

#[cfg(test)]
impl SolveGuard {
    pub(super) fn enter() -> Self {
        Self(IN_SOLVE.replace(true))
    }
}

#[cfg(test)]
impl Drop for SolveGuard {
    fn drop(&mut self) {
        IN_SOLVE.set(self.0);
    }
}

#[cfg(test)]
pub(super) struct OrderGuard(QueueOrder);

#[cfg(test)]
impl OrderGuard {
    pub(super) fn set(order: QueueOrder) -> Self {
        Self(TEST_ORDER.replace(order))
    }
}

#[cfg(test)]
impl Drop for OrderGuard {
    fn drop(&mut self) {
        TEST_ORDER.set(self.0);
    }
}

#[cfg(test)]
pub(super) struct FaultGuard(SolverFault);

#[cfg(test)]
impl FaultGuard {
    pub(super) fn set(fault: SolverFault) -> Self {
        Self(TEST_FAULT.replace(fault))
    }
}

#[cfg(test)]
impl Drop for FaultGuard {
    fn drop(&mut self) {
        TEST_FAULT.set(self.0);
    }
}
