//! What a call means for the buffer facts of its caller (#467): the buffer a callee returns (`BufResult`), the owner
//! requirements it leaves to its callers (`OwnerReq`), the buffers it may relocate and the growth it causes through fields
//! (`BufEffects`), and the one rule that proves a buffer is owned by an arena (`prove_owner`).
//!
//! A missing entry in a verified summary means "no such requirement or effect"; a missing summary means "nothing is known".
//! Callers never treat the two alike.

use std::collections::{BTreeMap, BTreeSet};

use super::addressed::MAX_ADDR;
use super::storage::{provably_disjoint, Source, Store};
use super::{BufKey, Ctx, LocalKind, Local, Operand, Own, Place, RefTarget, RegionId, Report, TermKind, S};

/// What a callee's returned `Buf` is, for its callers (#467). Indices are positions in `Call.args`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BufResult {
    /// A new, live, unpublished allocation the callee made in the arena of argument `k`.
    FreshIn(usize),
    /// The existing storage of argument `i`, handed back unchanged: no new `Site`, no `born`, no freshness.
    Forwarded(usize),
}

/// What an operation needs from the arena that is about to own or move a buffer. The order is part of the contract: a stricter
/// requirement wins when two paths of a body demand different ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum OwnerReq {
    /// An empty buffer (`bufEmpty`) has no storage, so no owner: `BufGrow`/`SegGrow` accept it.
    AllowEmpty,
    /// The buffer must have a storage and its owner must be the arena (`SlotStore` into an arena).
    Strict,
}

/// How a body grows a buffer that a field names, as seen by its callers. The order is part of the contract.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum FieldGrowth {
    /// No growth through a field whose effect a caller must learn from this axis. It says nothing about field writes,
    /// relocated parameters or any other effect.
    #[default]
    NoGrowth,
    /// A field's storage may have been relocated, and on every normal return the relocation is settled (the field names a new
    /// storage again). Old aliases of the storage are dead; a fresh load of the field is fine.
    Rebound,
    /// A relocation whose source is unknown or that is not settled: the caller must assume every field storage is consumed.
    Unknown,
}

/// #533 (U3): what a closure body may write into a variable it has the address of, on any path and even if overwritten later.
/// An absent key in [`Writes`] is proven `Never`; an absent whole [`Writes`] in `Summaries` means `Unknown` for every capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CaptureWrite {
    /// Only references (or callables) targeting these; an empty set means only `None` was stored.
    Targets(BTreeSet<RefTarget>),
    /// An object always placed in the home of this captured variable (representation/algebra for PR 3; HomeProof rules are PR 4).
    #[cfg_attr(not(test), allow(dead_code))]
    InHome,
    /// A write of an unknown value (or more than [`MAX_ADDR`] targets).
    Unknown,
}

/// Keyed by capture position in the lifted closure body.
pub(super) type Writes = BTreeMap<usize, CaptureWrite>;

impl CaptureWrite {
    pub(super) fn join(&mut self, other: CaptureWrite) {
        *self = match (std::mem::replace(self, CaptureWrite::Unknown), other) {
            (CaptureWrite::Targets(mut a), CaptureWrite::Targets(b)) => {
                a.extend(b);
                if a.len() <= MAX_ADDR { CaptureWrite::Targets(a) } else { CaptureWrite::Unknown }
            }
            (CaptureWrite::InHome, CaptureWrite::InHome) => CaptureWrite::InHome,
            _ => CaptureWrite::Unknown,
        };
    }

    pub(super) fn covers(&self, other: &CaptureWrite) -> bool {
        let mut merged = self.clone();
        merged.join(other.clone());
        merged == *self
    }
}

pub(super) fn merge_writes(into: &mut Writes, from: &Writes) {
    for (&i, w) in from {
        into.entry(i).and_modify(|e| e.join(w.clone())).or_insert_with(|| w.clone());
    }
}

/// Whether contract `said` covers everything `found` computed (absent key = `Never`).
pub(super) fn covers(said: &Writes, found: &Writes) -> bool {
    found.iter().all(|(i, w)| said.get(i).is_some_and(|s| s.covers(w)))
}

/// The effects a verified body leaves to its callers, in terms of positions in `Call.args`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct BufEffects {
    /// `(b, o)`: the buffer argument `b` must be owned by the arena of the object argument `o` (receiver included).
    pub(super) requires: BTreeMap<(usize, usize), OwnerReq>,
    /// Buffer arguments whose storage the call may relocate.
    pub(super) relocates: BTreeSet<usize>,
    pub(super) fields: FieldGrowth,
    /// #530: the arenas of its caller the body, with everything it calls, may make an adaptive `Ref` into (`Ctx::adapt`): the arena of
    /// the argument at a position, or (`None`) one it cannot name.
    pub(super) adapts: BTreeSet<Option<usize>>,
}

/// #530: `BufEffects::adapts` by the name of the body. No entry: nothing is known, so the body may adapt any arena of its caller.
/// There is no way to walk it. One walk for every recursive component would be quadratic in the size of the program (#536).
#[derive(Clone, Debug, Default)]
pub(super) struct Contracts(BTreeMap<String, BTreeSet<Option<usize>>>);

impl Contracts {
    pub(super) fn get(&self, body: &str) -> Option<&BTreeSet<Option<usize>>> {
        self.touch(1);
        self.0.get(body)
    }

    pub(super) fn insert(&mut self, body: &str, adapts: BTreeSet<Option<usize>>) {
        self.touch(1);
        self.0.insert(body.to_string(), adapts);
    }

    pub(super) fn remove(&mut self, body: &str) {
        self.touch(1);
        self.0.remove(body);
    }

    pub(super) fn entries(&self) -> &BTreeMap<String, BTreeSet<Option<usize>>> {
        &self.0
    }

    pub(super) fn into_entries(self) -> BTreeMap<String, BTreeSet<Option<usize>>> {
        self.0
    }

    /// One operation that looks at `_entries` entries.
    fn touch(&self, _entries: usize) {
        count!(contract_ops, 1);
        count!(contract_entries, _entries);
    }
}

impl BufEffects {
    /// Joins `other` into `self`: the stronger requirement per key, every relocation, the stronger growth.
    pub(super) fn join(&mut self, other: &BufEffects) {
        for (k, r) in &other.requires {
            let e = self.requires.entry(*k).or_insert(*r);
            *e = (*e).max(*r);
        }
        self.relocates.extend(other.relocates.iter().copied());
        self.fields = self.fields.max(other.fields);
        self.adapts.extend(&other.adapts);
    }
}

/// Why an owner requirement is not proven, in priority order (an earlier reason hides the later ones).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OwnerReqFailure {
    /// An `Empty` alternative where the requirement is `Strict`.
    Empty,
    /// Several non-empty alternatives that are not all `Known(Site)`.
    MultipleAlternatives,
    /// The buffer's owner or the arena is not a proof of an identity.
    OwnerUnknown,
    /// Both are proven and provably two different arenas.
    OwnerMismatch,
}

/// An owner that identifies one arena. `Fresh`, `RefArg`, `AnyScoped` and `NotScoped` are not (two of them may be two arenas), `Empty` is the
/// absence of storage and handled through the alternatives, never as an identity.
fn identity(o: Option<Own>) -> Option<Own> {
    o.filter(|o| matches!(o, Own::Lex(_) | Own::Dyn(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_)))
}

/// The alternatives that have a storage, and whether `req` forbids the empty ones that were dropped (`Strict`).
fn with_storage(alts: &BTreeSet<Store>, req: OwnerReq) -> Result<Vec<&Store>, OwnerReqFailure> {
    let non_empty: Vec<&Store> = alts.iter().filter(|s| !matches!(s, Store::Empty(_))).collect();
    if req == OwnerReq::Strict && non_empty.len() < alts.len() {
        return Err(OwnerReqFailure::Empty);
    }
    Ok(non_empty)
}

/// The one rule that proves a buffer may be grown or stored in `target`'s arena (RFC 0008 5.5): `alts` are all the storages the
/// name may have (`Fact::alts`, not the joined owner), `owner` the owner the body proved for the name, `target` the current
/// instance of the destination arena.
pub(super) fn prove_owner(alts: &BTreeSet<Store>, owner: Option<Own>, target: Option<Own>, req: OwnerReq) -> Result<(), OwnerReqFailure> {
    let non_empty = with_storage(alts, req)?;
    match non_empty.len() {
        0 => return Ok(()),
        1 => {}
        _ if non_empty.iter().all(|s| matches!(s, Store::Known(BufKey::Site(_)))) => {}
        _ => return Err(OwnerReqFailure::MultipleAlternatives),
    }
    match (identity(owner), identity(target)) {
        (Some(a), Some(b)) if a == b => Ok(()),
        (Some(a), Some(b)) if provably_disjoint(a, b) => Err(OwnerReqFailure::OwnerMismatch),
        _ => Err(OwnerReqFailure::OwnerUnknown),
    }
}

/// What a call does to the facts of its caller, read from the state before the call (`Ctx::plan_call`).
pub(super) struct CallPlan {
    /// Buffers the callee may relocate, as the sources they name before the call.
    pub(super) sources: Vec<Source>,
    /// The growth through fields the call causes.
    pub(super) fields: FieldGrowth,
}

impl<'a> Ctx<'a> {
    /// The position of the parameter `l` in `Call.args` (receiver included, hidden arguments not).
    pub(super) fn arg_pos(&self, l: Local) -> Option<usize> {
        self.body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).position(|(i, _)| Local(i as u32) == l)
    }

    /// Every storage the buffer a place names may have (the alternatives, never only the joined owner).
    pub(super) fn alts_of(&self, st: &S, p: &Place) -> BTreeSet<Store> {
        if let Some(l) = self.buf_local(p) {
            st.bufs.fact(l).alts
        } else if let Some(k) = self.field_key(p) {
            BTreeSet::from([Store::Known(k)])
        } else {
            BTreeSet::from([Store::Unrecorded])
        }
    }

    /// The only shape of requirement a body may hand to its callers: the buffer is exactly one parameter's storage and the arena is
    /// a parameter's. Both are positions in `Call.args`.
    fn exportable(&self, alts: &BTreeSet<Store>, target: Option<Own>, req: OwnerReq) -> Option<(usize, usize)> {
        let non_empty = with_storage(alts, req).ok()?;
        match (non_empty.as_slice(), target) {
            ([Store::Entry(i)], Some(Own::Param(j))) => self.arg_pos(j).map(|o| (*i, o)),
            _ => None,
        }
    }

    /// An owner requirement of an operation of this body or of a call edge (`what` says which): recorded as a requirement of this
    /// body's contract when it exports one and a parameter's arena is the only proof, otherwise proven here or reported.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn require_owner(&self, alts: &BTreeSet<Store>, owner: Option<Own>, target: Option<Own>, req: OwnerReq, what: &str, rep: &mut Report, si: Option<usize>) {
        let key = self.exportable(alts, target, req);
        if let (true, Some(key)) = (self.defer, key) {
            let mut cur = self.cur.borrow_mut();
            let e = cur.fx.requires.entry(key).or_insert(req);
            *e = (*e).max(req);
            return;
        }
        if let Err(why) = prove_owner(alts, owner, target, req) {
            let n = alts.iter().filter(|s| !matches!(s, Store::Empty(_))).count();
            let note = if key.is_some() { "; this body does not export its contract, so the requirement cannot be left to its callers" } else { "" };
            rep(si, format!("{what} ({req:?}; reason: {why:?}, non_empty_alts: {n}, owner: {owner:?}, storage: {alts:?}){note}"));
        }
    }

    /// What relocating the buffer `p` names consumes, read from the state before the statement or call.
    pub(super) fn relocation_source(&self, st: &S, region: RegionId, p: &Place) -> Source {
        let l = self.buf_local(p);
        st.bufs.source_of(l, if l.is_some() { None } else { self.field_key(p) }, self.read(st, region, p))
    }

    /// The buffer locals a relocation may consume, with their owners.
    pub(super) fn buf_candidates(&self, st: &S) -> Vec<(Local, Option<Own>)> {
        self.body.locals.iter().enumerate().filter(|(_, l)| self.is_buf(l.ty)).map(|(i, _)| (Local(i as u32), Self::owner_fact(st, Local(i as u32)))).collect()
    }

    /// Reads a call edge before anything of the call is applied: checks the requirements of a known callee, and names what it
    /// may relocate. A callee without a contract may relocate every buffer it can reach.
    pub(super) fn plan_call(&self, st: &S, region: RegionId, t: &TermKind, rep: &mut Report) -> CallPlan {
        let (callee, args): (Option<&str>, &[Operand]) = match t {
            TermKind::Call { callee, args, .. } => (Some(callee.as_str()), args),
            TermKind::CallClosure { args, .. } => (None, args),
            _ => return CallPlan { sources: Vec::new(), fields: FieldGrowth::NoGrowth },
        };
        let source_of = |p: &Place| self.relocation_source(st, region, p);
        let is_buf_place = |p: &Place| self.place_ty(p).is_some_and(|ty| self.is_buf(ty));
        let Some(fx) = callee.and_then(|c| self.sums.effects.get(c)) else {
            // No contract: the callee may grow any buffer it is handed and any field storage it can reach.
            let mut sources = Vec::new();
            let mut holder = false;
            let callee_op = if let TermKind::CallClosure { callee, .. } = t { Some(callee) } else { None };
            for p in callee_op.into_iter().chain(args).filter_map(Operand::place) {
                if is_buf_place(p) && self.buf_local(p).is_some() {
                    sources.push(source_of(p));
                } else if self.place_ty(p).is_none_or(|ty| self.may_hold_buf(ty)) {
                    holder = true;
                }
            }
            return CallPlan { sources, fields: if holder { FieldGrowth::Unknown } else { FieldGrowth::NoGrowth } };
        };
        let name = callee.unwrap_or_default();
        for (&(b, o), &req) in &fx.requires {
            let (bp, op) = (args.get(b).and_then(Operand::place), args.get(o).and_then(Operand::place));
            let what = format!("T1: call `{name}`: {req:?} owner requirement for buffer argument {b} and receiver argument {o} is not proven");
            match (bp, op) {
                (Some(bp), Some(op)) if op.is_bare() => {
                    let target = self.cur_owner(st, region, op.local);
                    self.require_owner(&self.alts_of(st, bp), self.read(st, region, bp), target, req, &what, rep, None);
                }
                _ => self.require_owner(&BTreeSet::from([Store::Unrecorded]), None, None, req, &what, rep, None),
            }
        }
        let sources = fx.relocates.iter().map(|&i| args.get(i).and_then(Operand::place).filter(|p| is_buf_place(p)).map_or_else(|| st.bufs.source_of(None, None, None), source_of)).collect();
        CallPlan { sources, fields: fx.fields }
    }

    /// Applies what `plan_call` read, before any destination of the call is redefined: the relocations and the growth through
    /// fields hit the storage the operands name now, so a result (defined afterwards) is never one of the storages consumed.
    pub(super) fn apply_call(&self, st: &mut S, plan: &CallPlan) {
        let candidates = if plan.sources.is_empty() && matches!(plan.fields, FieldGrowth::NoGrowth) { Vec::new() } else { self.buf_candidates(st) };
        for src in &plan.sources {
            let entries = st.bufs.relocate(src, &candidates, &[]);
            self.cur.borrow_mut().fx.relocates.extend(entries);
        }
        match plan.fields {
            FieldGrowth::NoGrowth => {}
            FieldGrowth::Rebound => {
                st.bufs.consume_field_aliases(candidates.iter().map(|c| c.0));
                st.bufs.inherit(FieldGrowth::Rebound);
            }
            FieldGrowth::Unknown => {
                st.bufs.invalidate_unknown_fields(candidates.iter().map(|c| c.0));
                st.bufs.inherit(FieldGrowth::Unknown);
            }
        }
    }
}

