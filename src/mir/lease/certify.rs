//! Separation of the mutable fixpoint solver (`Working`), its immutable output (`Solution`),
//! and the frozen checker (`certify`) implementing C1, C2, C3, and C4 (RFC 0009 §4, #533).

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
#[cfg(test)]
use std::collections::VecDeque;
use std::fmt;

use super::super::body::{BlockId, Operand, TermKind};
use super::addressed;
use super::calls::{self, BufEffects, merge_writes};
use super::{
    body_field_effects, body_preserves_field_owners, buf_result, cap_result,
    captures_refs_only_ok, compute_contained_fields, fold_outs, has_by_address_capture, is_exportable,
    is_ret_in_sink, program_index, read_only_captures, ref_result, sig_of, BlockOut,
    ContainedEvidence, Ctx, EnvFound, FieldEffects, Found, ObsSt, Own, Report, Summaries, S,
};
use super::super::body::Body;
use crate::ty::TyCtx;

struct Working<S> {
    at: HashMap<usize, S>,
    heap: BinaryHeap<Reverse<(usize, usize)>>,
    in_queue: Vec<bool>,
    #[cfg(test)]
    queue: VecDeque<usize>,
}

/// Immutable block-entry states produced by [`solve`].
/// Callers read states through [`Solution::get`] and cannot mutate or repair the solution outside tests.
pub(super) struct Solution<S> {
    at: HashMap<usize, S>,
}

impl<S> Solution<S> {
    pub(super) fn get(&self, bi: usize) -> Option<&S> {
        self.at.get(&bi)
    }

    #[cfg(test)]
    pub(super) fn iter(&self) -> impl Iterator<Item = (usize, &S)> {
        self.at.iter().map(|(&bi, st)| (bi, st))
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
    C3,
    C4,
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
    env_found: EnvFound,
    outs: BTreeMap<usize, BlockOut>,
}

impl LocallyChecked {
    pub(super) fn outs(&self) -> &BTreeMap<usize, BlockOut> {
        &self.outs
    }

    /// Losslessly projects any [`VerifyKind::EnvLifetime`] findings into [`Found`] for legacy callers
    /// (Phase B/C contract publication, `can_reuse`, SCC verification, rollback).
    pub(super) fn into_parts(mut self) -> (Found, BTreeMap<usize, BlockOut>) {
        if !self.env_found.is_empty() {
            for (b, s, m, _) in self.env_found {
                self.found.push((b, s, m));
            }
            self.found.sort_by_key(|d| d.0 .0);
        }
        (self.found, self.outs)
    }

    pub(super) fn into_typed_parts(self) -> (Found, EnvFound, BTreeMap<usize, BlockOut>) {
        (self.found, self.env_found, self.outs)
    }
}

fn c5_err(what: impl Into<String>) -> Uncertified {
    Uncertified { rule: Rule::C5, at: BlockId(0), to: None, what: what.into() }
}

fn adapts_covers(expected: &BTreeSet<Option<usize>>, got: &BTreeSet<Option<usize>>) -> bool {
    expected.contains(&None) || got.is_subset(expected)
}

fn field_effects_covers(expected: &FieldEffects, got: &FieldEffects) -> bool {
    match (expected, got) {
        (FieldEffects::Unknown, _) => true,
        (FieldEffects::ClosureUnknown, FieldEffects::Known(_) | FieldEffects::ClosureUnknown) => true,
        (FieldEffects::Known(a), FieldEffects::Known(b)) => b.is_subset(a),
        _ => false,
    }
}

fn buf_effects_covers(expected: &BufEffects, got: &BufEffects) -> bool {
    got.requires.iter().all(|(k, &r)| expected.requires.get(k).is_some_and(|&er| er >= r))
        && got.relocates.is_subset(&expected.relocates)
        && got.fields <= expected.fields
        && adapts_covers(&expected.adapts, &got.adapts)
}

/// Checks every per-body property in `sums` against the recomputed facts from a C1/C2-certified run under `sums`.
/// Absent entries mean `Unknown` and claim nothing; a recomputed `Unknown` against a present entry fails C5.
pub(super) fn check_body_c5(
    body: &Body,
    tcx: &TyCtx,
    sums: &Summaries,
    is_closure: bool,
    outs: BTreeMap<usize, BlockOut>,
) -> Option<Uncertified> {
    let name = body.name.as_str();
    if let Some(err) = super::envs::check_body_c5(body, sums, &outs) {
        return Some(err);
    }
    let (rets, refs, caps, fx, all_in_sink, writes, _) = fold_outs(outs, None);
    if let Some(exp) = sums.closure_writes.get(name) {
        if !is_closure || !calls::covers(exp, &writes) {
            return Some(c5_err(format!("closure_writes contract for `{name}` is not confirmed")));
        }
    }
    if let Some(&exp) = sums.buf.get(name) {
        if buf_result(body, tcx, sums, &rets) != Some(exp) {
            return Some(c5_err(format!("buf contract for `{name}` is not confirmed")));
        }
    }
    if let Some(exp) = sums.ref_results.get(name) {
        match ref_result(body, tcx, &refs) {
            Some(got) if got.is_subset(exp) => {}
            _ => return Some(c5_err(format!("ref_results contract for `{name}` is not confirmed"))),
        }
    }
    if let Some(exp) = sums.cap_results.get(name) {
        match cap_result(body, tcx, &caps) {
            Some(got) if got.is_subset(exp) => {}
            _ => return Some(c5_err(format!("cap_results contract for `{name}` is not confirmed"))),
        }
    }
    if sums.ret_in_sink.contains(name) && !is_ret_in_sink(body, !rets.is_empty(), all_in_sink) {
        return Some(c5_err(format!("ret_in_sink contract for `{name}` is not confirmed")));
    }
    if let Some(exp) = sums.effects.get(name) {
        if !is_exportable(&rets, &refs, is_closure) || !buf_effects_covers(exp, &fx) {
            return Some(c5_err(format!("effects contract for `{name}` is not confirmed")));
        }
    }
    if let Some(exp) = sums.adapts.get(name) {
        if !adapts_covers(exp, &fx.adapts) {
            return Some(c5_err(format!("adapts contract for `{name}` is not confirmed")));
        }
    }
    if sums.field_preserving.contains(name) && !body_preserves_field_owners(body, sums) {
        return Some(c5_err(format!("field_preserving contract for `{name}` is not confirmed")));
    }
    if let Some(exp) = sums.field_effects.get(name) {
        let got = body_field_effects(body, tcx, sums, true);
        if !field_effects_covers(exp, &got) {
            return Some(c5_err(format!("field_effects contract for `{name}` is not confirmed")));
        }
    }
    if sums.captures_refs_only.contains(name) && !captures_refs_only_ok(body, tcx, sums) {
        return Some(c5_err(format!("captures_refs_only contract for `{name}` is not confirmed")));
    }
    None
}

/// Checks program-level C5 obligations: contract keys, syntax summaries, `closures_keep`, and `contained_fields`
/// grounded in Phase B audits whose premises are confirmed by final `sums`.
pub(in crate::mir) fn check_program_c5(
    bodies: &[Body],
    tcx: &TyCtx,
    sums: &Summaries,
    evidence: Option<&ContainedEvidence>,
) -> Option<(String, Uncertified)> {
    let body_refs: Vec<&Body> = bodies.iter().collect();
    let (unique, closure_bodies, all_names_unique) = program_index(&body_refs);
    let fail = |name: &str, what: String| Some((name.to_string(), c5_err(what)));
    fn check_keys<'a>(unique: &BTreeMap<&str, &Body>, keys: impl IntoIterator<Item = &'a String>, what: &str) -> Option<(String, Uncertified)> {
        keys.into_iter().find(|k| !unique.contains_key(k.as_str())).map(|k| (k.clone(), c5_err(format!("{what} names uncertified body `{k}`"))))
    }
    if let Some(err) = check_keys(&unique, sums.buf.keys(), "buf")
        .or_else(|| check_keys(&unique, &sums.field_preserving, "field_preserving"))
        .or_else(|| check_keys(&unique, sums.field_effects.keys(), "field_effects"))
        .or_else(|| check_keys(&unique, &sums.ret_in_sink, "ret_in_sink"))
        .or_else(|| check_keys(&unique, sums.ref_results.keys(), "ref_results"))
        .or_else(|| check_keys(&unique, sums.cap_results.keys(), "cap_results"))
        .or_else(|| check_keys(&unique, sums.effects.keys(), "effects"))
        .or_else(|| check_keys(&unique, sums.adapts.entries().keys(), "adapts"))
        .or_else(|| check_keys(&unique, &sums.captures_refs_only, "captures_refs_only"))
        .or_else(|| check_keys(&unique, sums.closure_writes.keys(), "closure_writes"))
        .or_else(|| check_keys(&unique, sums.sigs.keys(), "sigs"))
        .or_else(|| check_keys(&unique, sums.env_modes.keys(), "env_modes"))
        .or_else(|| check_keys(&unique, sums.read_only_captures.keys(), "read_only_captures"))
    {
        return Some(err);
    }
    let first = bodies.first().map_or("", |b| b.name.as_str());
    let sigs: BTreeMap<String, _> = unique.iter().filter_map(|(n, b)| Some((n.to_string(), sig_of(b)?))).collect();
    if sums.sigs != sigs {
        return fail(first, "sigs contract does not match program bodies".into());
    }
    let env_modes: BTreeMap<String, _> = closure_bodies.iter().filter_map(|&n| Some((n.to_string(), unique.get(n)?.env_modes.clone()))).collect();
    if sums.env_modes != env_modes {
        return fail(first, "env_modes contract does not match closure bodies".into());
    }
    let ro: BTreeMap<String, _> = closure_bodies.iter().filter_map(|&n| Some((n.to_string(), read_only_captures(unique.get(n)?, tcx)))).collect();
    if sums.read_only_captures != ro {
        return fail(first, "read_only_captures contract does not match closure bodies".into());
    }
    let views = super::super::verify::views(&body_refs, tcx, sums);
    if sums.views != views {
        return fail(first, "views contract does not match program bodies".into());
    }
    if sums.closures_keep {
        if let Some(c) = closure_bodies.iter().find(|&&c| !sums.adapts.get(c).is_some_and(BTreeSet::is_empty)) {
            return fail(c, format!("closures_keep is set but closure `{c}` does not prove empty adapts"));
        }
        if let Some((n, _)) = unique.iter().find(|(_, b)| has_by_address_capture(b, tcx, sums)) {
            return fail(n, format!("closures_keep is set but `{n}` captures a handle by address"));
        }
    }
    if !sums.contained_fields.is_empty() {
        if !all_names_unique {
            return fail(first, "contained_fields requires unique body names and complete closure bodies".into());
        }
        let Some(ev) = evidence else {
            return fail(first, "contained_fields has no Phase B audit evidence".into());
        };
        if let Some((n, _)) = ev.field_effects.iter().find(|(n, pb)| !sums.field_effects.get(n.as_str()).is_some_and(|k| field_effects_covers(pb, k))) {
            return fail(n, format!("Phase B field_effects premise for `{n}` is not confirmed by final contracts"));
        }
        if let Some((n, _)) = ev.adapts.iter().find(|(n, pb)| !sums.adapts.get(n.as_str()).is_some_and(|k| adapts_covers(pb, k))) {
            return fail(n, format!("Phase B adapts premise for `{n}` is not confirmed by final contracts"));
        }
        if let Some(n) = ev.field_preserving.iter().find(|n| !sums.field_preserving.contains(n.as_str())) {
            return fail(n, format!("Phase B field_preserving premise for `{n}` is not confirmed by final contracts"));
        }
        if let Some(n) = ev.ret_in_sink.iter().find(|n| !sums.ret_in_sink.contains(n.as_str())) {
            return fail(n, format!("Phase B ret_in_sink premise for `{n}` is not confirmed by final contracts"));
        }
        if ev.audits.len() != unique.len() || !unique.keys().all(|n| ev.audits.contains_key(*n)) {
            return fail(first, "Phase B audit set does not cover every program body".into());
        }
        let recomputed = compute_contained_fields(&ev.audits, &unique, &closure_bodies);
        if !sums.contained_fields.is_subset(&recomputed) {
            return fail(first, "contained_fields is not supported by Phase B audits".into());
        }
    }
    super::envs::check_program_c5(&unique, &closure_bodies, sums, all_names_unique, tcx)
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

/// Computes reverse-postorder ranks from block `0` over the actual CFG (cycle-safe, ignores unreachable blocks).
fn compute_rpo(succs: &dyn Fn(usize) -> Vec<BlockId>) -> Vec<usize> {
    let mut seen = vec![false; 1];
    let mut post = Vec::new();
    let mut stack: Vec<(usize, std::vec::IntoIter<BlockId>)> = vec![(0, succs(0).into_iter())];
    seen[0] = true;
    while let Some((bi, kids)) = stack.last_mut() {
        if let Some(next) = kids.next() {
            let n = next.0 as usize;
            if n >= seen.len() {
                seen.resize(n + 1, false);
            }
            if !seen[n] {
                seen[n] = true;
                stack.push((n, succs(n).into_iter()));
            }
        } else {
            post.push(*bi);
            stack.pop();
        }
    }
    let total = post.len();
    let mut rank = vec![usize::MAX; seen.len()];
    for (pos, bi) in post.into_iter().enumerate() {
        rank[bi] = total - 1 - pos;
    }
    rank
}

/// Forward worklist solver from block `0` using CFG reverse postorder and in-queue deduplication (#625).
/// Unreachable blocks are never analysed. Tests may override the queue order via [`order_guard`].
pub(super) fn solve<S: Clone + PartialEq>(
    entry: S,
    succs: &dyn Fn(usize) -> Vec<BlockId>,
    step: &dyn Fn(usize, &mut S, &mut Report),
    edges: &dyn Fn(usize, &S) -> Vec<Option<Cow<'_, S>>>,
    join: &dyn Fn(&S, &S) -> S,
) -> Solution<S> {
    #[cfg(test)]
    let (order, fault) = (TEST_ORDER.get(), active_fault());
    #[cfg(test)]
    let mut rng = match order {
        QueueOrder::Random(seed) => seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
        _ => 1,
    };
    #[cfg(test)]
    let mut skipped_first = false;
    #[cfg(test)]
    let mut stats = SolveStats::default();
    #[cfg(test)]
    let use_rpo = matches!(order, QueueOrder::Rpo | QueueOrder::RpoDedup);
    #[cfg(test)]
    let use_dedup = matches!(order, QueueOrder::FifoDedup | QueueOrder::RpoDedup);
    #[cfg(not(test))]
    let (use_rpo, use_dedup) = (true, true);

    let rank = if use_rpo { compute_rpo(succs) } else { Vec::new() };
    let mut w = Working {
        at: HashMap::from([(0, entry)]),
        heap: if use_rpo { BinaryHeap::from([Reverse((rank[0], 0usize))]) } else { BinaryHeap::new() },
        in_queue: if use_dedup { vec![true] } else { Vec::new() },
        #[cfg(test)]
        queue: VecDeque::from([0usize]),
    };
    #[cfg(test)]
    {
        stats.enqueues = 1;
        stats.requeue_attempts = 1;
        stats.max_queue_len = 1;
    }
    loop {
        let next_bi = {
            #[cfg(test)]
            {
                if use_rpo {
                    w.heap.pop().map(|Reverse((_, bi))| bi)
                } else {
                    pop_queue(&mut w.queue, order, &mut rng)
                }
            }
            #[cfg(not(test))]
            {
                w.heap.pop().map(|Reverse((_, bi))| bi)
            }
        };
        let Some(bi) = next_bi else { break };
        if use_dedup && bi < w.in_queue.len() {
            w.in_queue[bi] = false;
        }
        #[cfg(test)]
        {
            stats.dequeues += 1;
        }
        count!(lease_iters, 1);
        let mut st = w.at[&bi].clone();
        step(bi, &mut st, &mut |_, _| {});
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
            match w.at.entry(n) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(edge.into_owned());
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    if slot.get() == edge.as_ref() {
                        #[cfg(test)]
                        {
                            stats.edge_eq_skips += 1;
                        }
                        continue;
                    }
                    #[cfg(test)]
                    if fault.skip_join {
                        continue;
                    }
                    #[cfg(test)]
                    {
                        stats.joins += 1;
                    }
                    let merged = join(slot.get(), edge.as_ref());
                    if slot.get() == &merged {
                        continue;
                    }
                    #[cfg(test)]
                    {
                        stats.joins_changed += 1;
                    }
                    slot.insert(merged);
                }
            }
            #[cfg(test)]
            if fault.drop_requeue {
                continue;
            }
            #[cfg(test)]
            {
                stats.requeue_attempts += 1;
            }
            if use_dedup {
                if n >= w.in_queue.len() {
                    w.in_queue.resize(n + 1, false);
                }
                if w.in_queue[n] {
                    #[cfg(test)]
                    {
                        stats.dup_skips += 1;
                    }
                    continue;
                }
                w.in_queue[n] = true;
            }
            if use_rpo {
                let r = rank.get(n).copied().unwrap_or(usize::MAX);
                w.heap.push(Reverse((r, n)));
                #[cfg(test)]
                {
                    stats.max_queue_len = stats.max_queue_len.max(w.heap.len());
                }
            } else {
                #[cfg(test)]
                {
                    w.queue.push_back(n);
                    stats.max_queue_len = stats.max_queue_len.max(w.queue.len());
                }
            }
            #[cfg(test)]
            {
                stats.enqueues += 1;
            }
        }
    }
    #[cfg(test)]
    SOLVE_STATS.with(|s| {
        let mut a = s.get();
        a.enqueues += stats.enqueues;
        a.requeue_attempts += stats.requeue_attempts;
        a.dup_skips += stats.dup_skips;
        a.dequeues += stats.dequeues;
        a.max_queue_len = a.max_queue_len.max(stats.max_queue_len);
        a.joins += stats.joins;
        a.joins_changed += stats.joins_changed;
        a.edge_eq_skips += stats.edge_eq_skips;
        s.set(a);
    });
    Solution { at: w.at }
}

#[cfg(test)]
fn pop_queue(queue: &mut VecDeque<usize>, order: QueueOrder, rng: &mut u64) -> Option<usize> {
    match order {
        QueueOrder::Fifo | QueueOrder::FifoDedup => queue.pop_front(),
        QueueOrder::Lifo => queue.pop_back(),
        QueueOrder::Random(_) if !queue.is_empty() => {
            *rng ^= *rng << 13;
            *rng ^= *rng >> 7;
            *rng ^= *rng << 17;
            queue.remove((*rng % queue.len() as u64) as usize)
        }
        QueueOrder::Random(_) | QueueOrder::Rpo | QueueOrder::RpoDedup => None,
    }
}

/// Checks C1, C2, C3, and C4 from an immutable [`Solution`] and collects diagnostics (including addressed-capture
/// escapes and body-end adaptive findings even when `collect_outs` is false). Never modifies or repairs `sol`.
pub(super) fn certify(cx: &Ctx<'_>, entry: &S, sol: &Solution<S>, collect_outs: bool) -> Result<LocallyChecked, Uncertified> {
    let err = |rule, b: usize, to: Option<BlockId>, what: String| Uncertified { rule, at: BlockId(b as u32), to, what };
    let join_fn = |a: &S, b: &S| cx.addressed.join(a, b);
    let Some(x0) = sol.get(0) else {
        return Err(err(Rule::C1, 0, None, "missing entry state".into()));
    };
    if !leq(entry, x0, &join_fn) {
        return Err(err(Rule::C1, 0, None, "entry state is not covered by solution".into()));
    }
    // Derive C4 edges directly from `Event::Expose` and `sums.closure_writes`, never from `cx.addressed`.
    let c4_edges = addressed::edges_of(cx.body, cx.tcx, cx.sums);
    let mut reach = BTreeSet::from([0usize]);
    let mut todo = vec![0usize];
    let mut found = Vec::new();
    let mut env_found = Vec::new();
    let mut outs: BTreeMap<usize, BlockOut> = BTreeMap::new();
    let mut escapes = BTreeMap::new();
    let mut adaptive = BTreeMap::new();
    let mut any_adap_open = false;
    while let Some(b) = todo.pop() {
        let Some(x) = sol.get(b) else {
            return Err(err(Rule::C2, b, None, "reachable block has no state".into()));
        };
        if let Err(why) = shape(x) {
            return Err(err(Rule::C2, b, None, why));
        }
        let mut entry_writes = calls::Writes::new();
        if x.addr_open {
            for &(a, v) in &c4_edges {
                count!(addr_checks, 1);
                match cx.addressed.check_edge(x, a, v) {
                    Ok(true) => cx.judge_edge(x, a, v, &mut escapes, &mut adaptive, &mut entry_writes),
                    Ok(false) => {}
                    Err(()) => return Err(err(Rule::C4, b, None, format!("edge _{} -> _{} is not closed at block entry", a.0, v.0))),
                }
            }
        }
        let mut st = x.clone();
        let mut out = cx.block(b, &mut st, &mut |si, m| found.push((BlockId(b as u32), si, m)));
        for (si, m, note) in std::mem::take(&mut out.env_errs) {
            env_found.push((BlockId(b as u32), si, m, note));
        }
        if let Err(why) = shape(&st) {
            return Err(err(Rule::C2, b, None, why));
        }
        escapes.extend(std::mem::take(&mut out.escapes));
        for (l, at) in std::mem::take(&mut out.adaptive) {
            adaptive.entry(l).or_insert(at);
        }
        for (v, raw) in std::mem::take(&mut out.raises) {
            count!(addr_checks, 1);
            if !cx.addressed.fact_of(&st, v).is_some_and(|dst| cx.addressed.fact_leq(&raw, &dst)) {
                return Err(err(Rule::C3, b, None, format!("raise to _{} is not held at block exit", v.0)));
            }
            cx.judge(v, &raw.tg, &mut escapes, &mut adaptive, &mut out.writes);
        }
        merge_writes(&mut out.writes, &entry_writes);
        if st.addr_open {
            for &(a, v) in &c4_edges {
                count!(addr_checks, 1);
                match cx.addressed.check_edge(&st, a, v) {
                    Ok(true) => cx.judge_edge(&st, a, v, &mut escapes, &mut adaptive, &mut out.writes),
                    Ok(false) => {}
                    Err(()) => return Err(err(Rule::C4, b, None, format!("edge _{} -> _{} is not closed at block exit", a.0, v.0))),
                }
            }
        }
        any_adap_open |= st.addr_open && st.adap_open;
        let succs = cx.succs(b);
        let edge_outs = cx.edges(b, &st);
        if edge_outs.len() != succs.len() {
            return Err(err(Rule::C2, b, None, format!("edges returned {} entries for {} successors", edge_outs.len(), succs.len())));
        }
        let term = cx.body.blocks[b].term.as_ref().map(|t| &t.kind);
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
            if !leq(e.as_ref(), xn, &join_fn) {
                return Err(err(Rule::C2, b, Some(n), "edge output is not covered by successor state".into()));
            }
            if reach.insert(ni) {
                todo.push(ni);
            }
        }
        if collect_outs {
            outs.insert(b, out);
        }
    }
    if any_adap_open {
        for (l, at) in adaptive {
            if !cx.inside_every_scope(l) {
                escapes.entry((l, Own::AnyScoped)).or_insert(at);
            }
        }
    }
    for ((l, t), at) in escapes {
        found.push((at, None, cx.format_escape(l, t)));
    }
    found.sort_by_key(|d| d.0 .0);
    env_found.sort_by_key(|d| d.0 .0);
    super::envs::filter(cx, &mut found);
    Ok(LocallyChecked { found, env_found, outs })
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum QueueOrder {
    Fifo,
    FifoDedup,
    Rpo,
    #[default]
    RpoDedup,
    Lifo,
    Random(u64),
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SolveStats {
    pub(super) enqueues: usize,
    pub(super) requeue_attempts: usize,
    pub(super) dup_skips: usize,
    pub(super) dequeues: usize,
    pub(super) max_queue_len: usize,
    pub(super) joins: usize,
    pub(super) joins_changed: usize,
    pub(super) edge_eq_skips: usize,
}

#[cfg(test)]
pub(super) fn solve_stats_reset() {
    SOLVE_STATS.with(|s| s.set(SolveStats::default()));
}

#[cfg(test)]
pub(super) fn solve_stats() -> SolveStats {
    SOLVE_STATS.with(std::cell::Cell::get)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Final,
    PhaseB,
    PhaseC,
    PhaseCRollback,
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
    pub(super) skip_edge_close: bool,
    pub(super) drop_addr_grow: bool,
    pub(super) only_phase: Option<Phase>,
    pub(super) only_body: Option<&'static str>,
}

#[cfg(test)]
thread_local! {
    static TEST_ORDER: std::cell::Cell<QueueOrder> = const { std::cell::Cell::new(QueueOrder::RpoDedup) };
    static SOLVE_STATS: std::cell::Cell<SolveStats> = const { std::cell::Cell::new(SolveStats {
        enqueues: 0,
        requeue_attempts: 0,
        dup_skips: 0,
        dequeues: 0,
        max_queue_len: 0,
        joins: 0,
        joins_changed: 0,
        edge_eq_skips: 0,
    }) };
    static TEST_FAULT: std::cell::Cell<SolverFault> = const { std::cell::Cell::new(SolverFault {
        drop_requeue: false,
        skip_join: false,
        skip_first_edge_to_new: false,
        weaken_entry: false,
        skip_feasible_switch_edge: false,
        drop_edge_entry: false,
        reverse_leq: false,
        skip_edge_close: false,
        drop_addr_grow: false,
        only_phase: None,
        only_body: None,
    }) };
    static TEST_PHASE: std::cell::Cell<Phase> = const { std::cell::Cell::new(Phase::Final) };
    static CUR_BODY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static ROLLBACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn note_rollback() {
    ROLLBACKS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
pub(super) fn rollbacks_reset() {
    ROLLBACKS.with(|c| c.set(0));
}

#[cfg(test)]
pub(super) fn rollbacks() -> usize {
    ROLLBACKS.with(|c| c.get())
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
    f
}

#[cfg(test)]
pub(super) struct CellGuard<T: Copy + 'static>(&'static std::thread::LocalKey<std::cell::Cell<T>>, T);

#[cfg(test)]
impl<T: Copy + 'static> CellGuard<T> {
    fn set(key: &'static std::thread::LocalKey<std::cell::Cell<T>>, value: T) -> Self {
        Self(key, key.with(|c| c.replace(value)))
    }
}

#[cfg(test)]
impl<T: Copy + 'static> Drop for CellGuard<T> {
    fn drop(&mut self) {
        self.0.with(|c| c.set(self.1));
    }
}

#[cfg(test)]
pub(super) fn phase_guard(phase: Phase) -> CellGuard<Phase> {
    CellGuard::set(&TEST_PHASE, phase)
}

#[cfg(test)]
pub(super) fn order_guard(order: QueueOrder) -> CellGuard<QueueOrder> {
    CellGuard::set(&TEST_ORDER, order)
}

#[cfg(test)]
pub(super) fn fault_guard(fault: SolverFault) -> CellGuard<SolverFault> {
    CellGuard::set(&TEST_FAULT, fault)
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
