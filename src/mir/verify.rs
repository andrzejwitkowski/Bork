//! MIR verifier v0 (RFC 0006 3.6). A failure is an internal compiler error.
//!
//! Checked here, in two kinds (RFC 0006 3.6):
//! - **Structural facts**, identical on every path into a block (the builder emits structured control flow and
//!   lowering keeps one state per block): CFG shape, references to locals/regions/hidden ABI, region nesting, live
//!   `Ref` temporaries, live debug scopes (`StorageLive`/`StorageDead` pair up and none is live at `return`), and that
//!   an arena named by an op exists at that point (`Region(r)` is open, `Current` has an open region or a caller
//!   parent, `Fresh(n)` is a dynamic-arena local).
//! - **Value facts**, joined as a fixpoint over the CFG: a bare local is not read after it was moved (maybe-moved,
//!   union at joins) or before it was initialised (definitely-initialised, intersection at joins).
//!
//! - **Lease ownership** (RFC 0008 5.4, 5.5, #412): `Buf` owner provenance for grow and slot stores, observation pin
//!   confinement, and Conf for leases into `DynamicScoped` arenas.
//!
//! Not checked here: that the value stored into an arena does not outlive it (that is `mir::escape`; a second copy
//! here would be a duplicate), nor moves out of a projected place (`a.f`).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;

use super::body::*;
use crate::ty::TyCtx;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    pub block: Option<BlockId>,
    pub stmt: Option<usize>,
    pub message: String,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(b) = self.block {
            write!(f, "bb{}", b.0)?;
            if let Some(s) = self.stmt {
                write!(f, "[{s}]")?;
            }
            f.write_str(": ")?;
        }
        f.write_str(&self.message)
    }
}

/// Value facts at a point: definitely-initialised and maybe-moved bare locals.
#[derive(Clone, PartialEq, Eq)]
struct ValueState {
    init: BTreeSet<Local>,
    moved: BTreeSet<Local>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
    Read,
    Consume,
    Define,
}

/// Receives `(statement, message)` for each violation; the statement is `None` for the terminator.
/// The state on each outgoing edge of a block.
type Edges<S> = Vec<(BlockId, S)>;
type Report<'a> = dyn FnMut(Option<usize>, String) + 'a;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum ObsSt {
    /// Observed a present target: the pin is held.
    Pinned,
    /// Observed an absent target: nothing to release.
    NoPin,
    /// Registered in a region: that region's drop registry releases it.
    Registered(RegionId),
    Released,
}

#[derive(Clone, PartialEq, Eq, Default)]
struct ObsFacts {
    regions: Vec<RegionId>,
    /// Per `Observe` local: the region it was taken in and its possible states.
    obs: BTreeMap<Local, (Option<RegionId>, BTreeSet<ObsSt>)>,
}

impl ObsFacts {
    fn join(&self, o: &ObsFacts) -> ObsFacts {
        let mut obs = self.obs.clone();
        for (l, (r, st)) in &o.obs {
            let e = obs.entry(*l).or_insert((*r, BTreeSet::new()));
            e.1.extend(st.iter().copied());
        }
        ObsFacts { regions: self.regions.clone(), obs }
    }

    /// Region `r` ends or is reset: its registrations are released, a pin taken in it must be gone.
    fn close(&mut self, r: RegionId, on_err: &mut dyn FnMut(String)) {
        for (l, (born, st)) in &mut self.obs {
            if *born == Some(r) && st.contains(&ObsSt::Pinned) {
                on_err(format!("observation _{} outlives the region it was taken in", l.0));
                st.remove(&ObsSt::Pinned);
            }
            if st.remove(&ObsSt::Registered(r)) {
                st.insert(ObsSt::Released);
            }
        }
    }
}

/// Who owns the slots of a `Buf`/`SegBuf` local: a missing entry is "not proven".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BufOwner {
    /// No slots (`bufEmpty`): compatible with every owner.
    Empty,
    /// The arena of the object `_n` points to.
    Object(Local),
    /// Not a buffer: the arena value `arenaOf(_n)` names.
    ArenaOf(Local),
}

type BufFacts = BTreeMap<Local, BufOwner>;

fn join_buf_facts(a: &BufFacts, b: &BufFacts) -> BufFacts {
    a.iter()
        .filter_map(|(l, x)| {
            let y = b.get(l)?;
            match (x, y) {
                (BufOwner::Empty, o) | (o, BufOwner::Empty) => Some((*l, *o)),
                _ => (x == y).then_some((*l, *x)),
            }
        })
        .collect()
}

/// Region stack and live `Ref` temporaries at a point of the CFG.
#[derive(Clone, PartialEq, Eq)]
struct State {
    regions: Vec<RegionId>,
    live: BTreeSet<Local>,
    /// Live `DebugScope` locals, innermost last.
    scopes: Vec<Local>,
}

pub fn verify(body: &Body, tcx: &TyCtx) -> Vec<VerifyError> {
    let mut v = Verifier { body, tcx, errors: Vec::new() };
    v.run();
    v.errors
}

pub fn verify_or_panic(body: &Body, tcx: &TyCtx) {
    let errors = verify(body, tcx);
    if !errors.is_empty() {
        let list: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
        panic!("internal compiler error: invalid MIR for `{}`:\n  {}", body.name, list.join("\n  "));
    }
}

struct Verifier<'a> {
    body: &'a Body,
    tcx: &'a TyCtx,
    errors: Vec<VerifyError>,
}

impl Verifier<'_> {
    fn err(&mut self, block: Option<BlockId>, stmt: Option<usize>, message: impl Into<String>) {
        self.errors.push(VerifyError { block, stmt, message: message.into() });
    }

    fn run(&mut self) {
        let body = self.body;
        if body.blocks.is_empty() {
            self.err(None, None, "body has no blocks");
            return;
        }
        if body.local(body.ret).is_none_or(|l| l.kind != LocalKind::Return) {
            self.err(None, None, "`ret` is not a Return local");
        }
        for (i, r) in body.regions.iter().enumerate() {
            if r.parent.is_some_and(|p| p.0 as usize >= body.regions.len() || p.0 as usize >= i) {
                self.err(None, None, format!("region r{i} has an invalid parent"));
            }
        }
        // Structure first: the path walk below assumes every id resolves.
        for (bi, block) in body.blocks.iter().enumerate() {
            let b = BlockId(bi as u32);
            for (si, s) in block.stmts.iter().enumerate() {
                self.check_uses(b, Some(si), |f| s.kind.walk(f));
            }
            match &block.term {
                None => self.err(Some(b), None, "block has no terminator"),
                Some(t) => {
                    self.check_uses(b, None, |f| t.kind.walk(f));
                    for target in t.kind.successors() {
                        if target.0 as usize >= body.blocks.len() {
                            self.err(Some(b), None, format!("jump to missing bb{}", target.0));
                        }
                    }
                }
            }
        }
        if self.errors.is_empty() {
            self.walk_paths();
        }
        if self.errors.is_empty() {
            self.check_values();
        }
        if self.errors.is_empty() {
            self.check_buf_owners();
        }
        if self.errors.is_empty() {
            self.check_observations();
        }
        if self.errors.is_empty() {
            self.check_conf();
        }
    }

    /// RFC 0008 5.4 Conf, as far as the arena operands of one body show it: every counted lease into a `DynamicScoped`
    /// arena (`RegisterStrongRoot`, `RefOp::Create`) belongs to `Scope(parent)`: the lexical `current`/region, or a
    /// scoped sibling. A `DynamicFree` arena, the result sink, the caller's parent, `root` and an unknown owner are
    /// not in any scope, so the lease is rejected statically. The scoped arena's own parent must be lexical.
    /// shortcut: leases made by `Store`/`Rehome`/calls are not followed to their target (needs the owner lattice, #412).
    fn check_conf(&mut self) {
        let body = self.body;
        let scoped: BTreeSet<u32> = body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| match s.kind {
            StmtKind::ArenaCreateDynamic { dst, scoped: true, .. } => Some(dst.0),
            _ => None,
        }).collect();
        let in_scope = |a: &ArenaRef| matches!(a, ArenaRef::Current | ArenaRef::Region(_)) || matches!(a, ArenaRef::Fresh(n) if scoped.contains(n));
        for (bi, block) in body.blocks.iter().enumerate() {
            for (si, s) in block.stmts.iter().enumerate() {
                let at = (Some(BlockId(bi as u32)), Some(si));
                match &s.kind {
                    StmtKind::ArenaCreateDynamic { parent, scoped: true, .. } if !matches!(parent, ArenaRef::Current | ArenaRef::Region(_)) => {
                        self.err(at.0, at.1, format!("Conf: a DynamicScoped arena needs a lexical parent, got {parent:?}"));
                    }
                    StmtKind::RegisterStrongRoot { owner, arena } if scoped.contains(&arena.0) && !in_scope(owner) => {
                        self.err(at.0, at.1, format!("Conf: counted lease {owner:?} -> scoped arena _{} is outside Scope(parent)", arena.0));
                    }
                    StmtKind::Ref(RefOp::Create { source, target: ArenaRef::Fresh(n), .. }) if scoped.contains(n) && !in_scope(source) => {
                        self.err(at.0, at.1, format!("Conf: counted lease {source:?} -> scoped arena _{n} is outside Scope(parent)"));
                    }
                    _ => {}
                }
            }
        }
    }

    /// RFC 0008 5.4/5.6: an observation pin is released before the region it was taken in ends, on every path, and
    /// at most once explicitly. Forward fixpoint; a join is the union of the possible states. `Observe` leaves
    /// `{Pinned, NoPin}` and the `absent` switch tells them apart, so a failed guard needs no release. A registered
    /// observation is released by its region's drop registry (consuming, #409), so it needs no explicit release.
    /// shortcut: pins are tracked per `Observe` local, not through copies of the guard; the builder never copies one.
    fn check_observations(&mut self) {
        let body = self.body;
        let mut absent: HashMap<Local, Local> = HashMap::new();
        for s in body.blocks.iter().flat_map(|b| &b.stmts) {
            if let StmtKind::Observe { obs, absent: a, .. } = &s.kind {
                absent.insert(*a, *obs);
            }
        }
        if absent.is_empty() {
            return;
        }
        let found = self.fixpoint(ObsFacts::default(), &|bi, f, on_err| self.obs_block(bi, f, on_err), &|bi, f| self.obs_edges(bi, f, &absent), &|a, b| a.join(b));
        for (b, si, m) in found {
            self.err(Some(b), si, m);
        }
    }

    /// The state on each outgoing edge of `bi`, refined by the `absent` flag of a switch (`1` means absent: no pin).
    fn obs_edges(&self, bi: usize, f: &ObsFacts, absent: &HashMap<Local, Local>) -> Edges<ObsFacts> {
        let Some(term) = &self.body.blocks[bi].term else { return Vec::new() };
        let refine = |g: &mut ObsFacts, obs: Local, gone: bool| {
            if let Some(st) = g.obs.get_mut(&obs) {
                let keep = if gone { ObsSt::NoPin } else { ObsSt::Pinned };
                if st.1.contains(&keep) {
                    st.1.retain(|x| *x == keep || !matches!(x, ObsSt::Pinned | ObsSt::NoPin));
                }
            }
        };
        match &term.kind {
            TermKind::Switch { value: Operand::Copy(v) | Operand::Move(v), cases, otherwise } if v.is_bare() && absent.contains_key(&v.local) => {
                let obs = absent[&v.local];
                let mut out = Vec::new();
                for (c, t) in cases {
                    let mut g = f.clone();
                    refine(&mut g, obs, *c != 0);
                    out.push((*t, g));
                }
                let mut g = f.clone();
                refine(&mut g, obs, cases.iter().all(|(c, _)| *c == 0));
                out.push((*otherwise, g));
                out
            }
            k => k.successors().into_iter().map(|t| (t, f.clone())).collect(),
        }
    }

    fn obs_block(&self, bi: usize, f: &mut ObsFacts, on_err: &mut Report) {
        let block = &self.body.blocks[bi];
        for (si, s) in block.stmts.iter().enumerate() {
            let here = f.regions.last().copied();
            match &s.kind {
                StmtKind::RegionEnter(r) => f.regions.push(*r),
                StmtKind::RegionExit(r) | StmtKind::RegionReset { region: r, .. } => {
                    f.close(*r, &mut |m| on_err(Some(si), m));
                    if matches!(s.kind, StmtKind::RegionExit(_)) {
                        f.regions.pop();
                    }
                }
                StmtKind::Observe { obs, .. } => {
                    if f.obs.get(obs).is_some_and(|(_, st)| st.iter().any(|x| matches!(x, ObsSt::Pinned | ObsSt::Registered(_)))) {
                        on_err(Some(si), format!("observation _{} is taken again while its pin is still held", obs.0));
                    }
                    f.obs.insert(*obs, (here, BTreeSet::from([ObsSt::Pinned, ObsSt::NoPin])));
                }
                StmtKind::ObservationRegister { obs, .. } => match f.obs.get_mut(obs) {
                    Some((_, st)) if *st == BTreeSet::from([ObsSt::Pinned]) => *st = BTreeSet::from([here.map_or(ObsSt::Released, ObsSt::Registered)]),
                    _ => on_err(Some(si), format!("observation _{} is registered without a pin on every path", obs.0)),
                },
                StmtKind::ObservationRelease(obs) => match f.obs.get_mut(obs) {
                    Some((_, st)) if !st.contains(&ObsSt::Released) => {
                        st.retain(|x| *x != ObsSt::Pinned && !matches!(x, ObsSt::Registered(_)));
                        st.insert(ObsSt::Released);
                    }
                    _ => on_err(Some(si), format!("observation _{} is released twice or never taken", obs.0)),
                },
                _ => {}
            }
        }
        if matches!(block.term.as_ref().map(|t| &t.kind), Some(TermKind::Return)) {
            for (l, (_, st)) in &f.obs {
                if st.contains(&ObsSt::Pinned) {
                    on_err(None, format!("observation _{} still holds its pin at return", l.0));
                }
            }
        }
    }

    fn is_buf_local(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| self.tcx.buf_elem(d.ty).or_else(|| self.tcx.segbuf_elem(d.ty)).is_some())
    }

    /// The owner of the buffer a place names. A bare local follows the facts; `x.f` (fields behind handles only) is
    /// owned by the arena of `x`: every store into such a field is checked below, so the field invariant holds.
    fn buf_owner_of(&self, f: &BufFacts, p: &Place) -> Option<BufOwner> {
        if p.is_bare() {
            f.get(&p.local).copied()
        } else {
            p.proj.iter().all(|pr| matches!(pr, Proj::Deref | Proj::Field(_))).then_some(BufOwner::Object(p.local))
        }
    }

    /// RFC 0008 5.5 T1, the relocation exception: a `Buf`/`SegBuf` is moved bitwise only inside one owner. The owner is
    /// a compile-time fact (a `Buf` carries no arena): forward fixpoint, `BufEmpty` is `Empty`, `bufGrow`/`segGrow`
    /// yield `Object(x)` when their arena is `ObjectArena(x)`, a join keeps a fact only when both sides agree
    /// (`Empty` yields to the other side). `BufGrow`/`SegGrow`/`SlotStore` need their destination arena to be the owner
    /// of the buffer operand, and a buffer stored into `x.f` must be owned by `x`.
    /// shortcut: a `Buf` that reaches a function through a parameter or a call result has no fact, so it is rejected
    /// where an owner is needed; the prelude keeps its buffers in fields of `this`, extend if a `Buf` ever leaves it.
    fn check_buf_owners(&mut self) {
        let found = self.fixpoint(
            BufFacts::new(),
            &|bi, f, on_err| self.buf_block(bi, f, on_err),
            &|bi, f| self.successors(bi).into_iter().map(|t| (t, f.clone())).collect(),
            &join_buf_facts,
        );
        for (b, si, m) in found {
            self.err(Some(b), si, format!("T1: {m}"));
        }
    }

    fn successors(&self, bi: usize) -> Vec<BlockId> {
        self.body.blocks[bi].term.iter().flat_map(|t| t.kind.successors()).collect()
    }

    /// A forward fixpoint from the entry block (unreachable blocks are never analysed): `step` advances a block's state,
    /// `edges` gives the state on each outgoing edge, `join` merges two states at a block entry. Returns the violations
    /// of the settled states, once per block in order; `None` is the terminator.
    fn fixpoint<S: Clone + PartialEq>(
        &self,
        entry: S,
        step: &dyn Fn(usize, &mut S, &mut Report),
        edges: &dyn Fn(usize, &S) -> Edges<S>,
        join: &dyn Fn(&S, &S) -> S,
    ) -> Vec<(BlockId, Option<usize>, String)> {
        let mut at: HashMap<usize, S> = HashMap::from([(0, entry)]);
        let mut work = VecDeque::from([0usize]);
        while let Some(bi) = work.pop_front() {
            let mut st = at[&bi].clone();
            step(bi, &mut st, &mut |_, _| {});
            for (next, edge) in edges(bi, &st) {
                let n = next.0 as usize;
                let merged = at.get(&n).map_or(edge.clone(), |old| join(old, &edge));
                if at.get(&n) != Some(&merged) {
                    at.insert(n, merged);
                    work.push_back(n);
                }
            }
        }
        let mut reached: Vec<usize> = at.keys().copied().collect();
        reached.sort_unstable();
        let mut found = Vec::new();
        for bi in reached {
            let mut st = at[&bi].clone();
            step(bi, &mut st, &mut |si, m| found.push((BlockId(bi as u32), si, m)));
        }
        found
    }

    fn buf_block(&self, bi: usize, f: &mut BufFacts, on_err: &mut Report) {
        for (si, s) in self.body.blocks[bi].stmts.iter().enumerate() {
            match &s.kind {
                StmtKind::Assign(dst, Rvalue::Use(src)) => {
                    let src_owner = src.place().and_then(|p| self.buf_owner_of(f, p));
                    if dst.is_bare() && self.is_buf_local(dst.local) {
                        match src_owner {
                            Some(o) => f.insert(dst.local, o),
                            None => f.remove(&dst.local),
                        };
                    } else if !dst.is_bare()
                        && src.place().is_some_and(|p| p.is_bare() && self.is_buf_local(p.local))
                        && src_owner != Some(BufOwner::Empty)
                        && src_owner != Some(BufOwner::Object(dst.local))
                    {
                        on_err(Some(si), format!("a buffer is stored into `{dst:?}` without a proof that its owner is the object `_{}`", dst.local.0));
                    }
                }
                StmtKind::Intrinsic { dst, op, args, arena } => {
                    let buf = args.first().and_then(Operand::place).and_then(|p| self.buf_owner_of(f, p));
                    let obj = match arena {
                        Some(ArenaRef::ObjectArena(x)) => Some(*x),
                        _ => None,
                    };
                    let result = match op {
                        IntrinsicOp::BufEmpty => Some(BufOwner::Empty),
                        IntrinsicOp::ArenaOf => obj.map(BufOwner::ArenaOf),
                        IntrinsicOp::BufAlloc => match args.first().and_then(Operand::place).and_then(|p| self.buf_owner_of(f, p)) {
                            Some(BufOwner::ArenaOf(x)) => Some(BufOwner::Object(x)),
                            _ => None,
                        },
                        IntrinsicOp::BufGrow | IntrinsicOp::SegGrow if arena.is_some() => {
                            let ok = match (buf, obj) {
                                (Some(BufOwner::Empty), _) => true,
                                (Some(BufOwner::Object(o)), Some(x)) => o == x,
                                _ => false,
                            };
                            if !ok {
                                on_err(Some(si), format!("{op:?}: the source buffer is not proven to be owned by the destination arena"));
                            }
                            obj.map(BufOwner::Object)
                        }
                        IntrinsicOp::SlotStore if arena.is_some() => {
                            if !matches!((buf, obj), (Some(BufOwner::Object(o)), Some(x)) if o == x) {
                                on_err(Some(si), "SlotStore: the buffer is not proven to be owned by the destination arena".into());
                            }
                            None
                        }
                        _ => None,
                    };
                    if let Some(d) = dst.as_ref().filter(|d| d.is_bare() && (self.is_buf_local(d.local) || *op == IntrinsicOp::ArenaOf)) {
                        match result {
                            Some(o) => f.insert(d.local, o),
                            None => f.remove(&d.local),
                        };
                    }
                }
                _ => {}
            }
        }
    }

    /// Locals whose value the init/move check follows: variables and temporaries, not the hidden ABI locals.
    fn is_value_local(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| !matches!(d.kind, LocalKind::Hidden(_)))
    }

    /// Value facts as a forward fixpoint from the entry block only (unreachable blocks are never analysed): `moved`
    /// grows by union at joins (maybe-moved), `init` shrinks by intersection (definitely-initialised). A conditional
    /// move with no later read therefore passes, a read after it does not.
    fn check_values(&mut self) {
        let body = self.body;
        let entry = ValueState { init: body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).map(|(i, _)| Local(i as u32)).collect(), moved: BTreeSet::new() };
        let mut at: HashMap<usize, ValueState> = HashMap::from([(0, entry)]);
        let mut work = VecDeque::from([0usize]);
        while let Some(bi) = work.pop_front() {
            let mut st = at[&bi].clone();
            self.run_block(bi, &mut st, &mut |_, _| {});
            for next in body.blocks[bi].term.iter().flat_map(|t| t.kind.successors()) {
                let n = next.0 as usize;
                let merged = match at.get(&n) {
                    None => st.clone(),
                    Some(old) => ValueState { init: old.init.intersection(&st.init).copied().collect(), moved: old.moved.union(&st.moved).copied().collect() },
                };
                if at.get(&n) != Some(&merged) {
                    at.insert(n, merged);
                    work.push_back(n);
                }
            }
        }
        // Report from the settled entry states, once per block in order.
        let mut reached: Vec<usize> = at.keys().copied().collect();
        reached.sort_unstable();
        let mut found = Vec::new();
        for bi in reached {
            let mut st = at[&bi].clone();
            self.run_block(bi, &mut st, &mut |s, m| found.push((BlockId(bi as u32), s, m)));
        }
        for (b, s, m) in found {
            self.err(Some(b), s, m);
        }
    }

    /// Advances `st` over block `bi`; `on_err(statement, message)` gets every violation (`None` = the terminator).
    fn run_block(&self, bi: usize, st: &mut ValueState, on_err: &mut dyn FnMut(Option<usize>, String)) {
        let body = self.body;
        let block = &body.blocks[bi];
        for (si, s) in block.stmts.iter().enumerate() {
            self.apply_values(st, |f| s.kind.walk(f)).into_iter().for_each(|m| on_err(Some(si), m));
        }
        let Some(term) = &block.term else { return };
        self.apply_values(st, |f| term.kind.walk(f)).into_iter().for_each(|m| on_err(None, m));
        if matches!(term.kind, TermKind::Return) {
            let ret_unit = body.local(body.ret).is_some_and(|d| d.ty == self.tcx.prim_id(crate::hir::Prim::Unit));
            if !ret_unit && !st.init.contains(&body.ret) {
                on_err(None, "return of a value that was not assigned on every path".into());
            }
        }
    }

    /// One statement or terminator: reads are checked against `st` before its definitions apply (the order `walk`
    /// reports). Returns the violations and advances `st`.
    fn apply_values<'b>(&self, st: &mut ValueState, walk: impl FnOnce(&mut dyn FnMut(Use<'b>))) -> Vec<String> {
        let mut errors: Vec<String> = Vec::new();
        let read = |st: &ValueState, p: &Place, errors: &mut Vec<String>| {
            let mut check = |l: Local| {
                if self.is_value_local(l) {
                    if st.moved.contains(&l) {
                        errors.push(format!("_{} is read after it was moved", l.0));
                    } else if !st.init.contains(&l) {
                        errors.push(format!("_{} is read before it was assigned on every path", l.0));
                    }
                }
            };
            check(p.local);
            for pr in &p.proj {
                if let Proj::Index(idx) = pr {
                    if let Operand::Copy(i) | Operand::Move(i) | Operand::Reborrow(i) = &**idx {
                        check(i.local);
                    }
                }
            }
        };
        let mut moves: Vec<Local> = Vec::new();
        let mut defs: Vec<Local> = Vec::new();
        walk(&mut |u| match u {
            Use::Read(p) | Use::Op(Operand::Copy(p) | Operand::Reborrow(p)) => read(st, p, &mut errors),
            Use::Consume(p) | Use::Op(Operand::Move(p)) => {
                read(st, p, &mut errors);
                if p.is_bare() {
                    moves.push(p.local);
                }
            }
            Use::Def(p) if p.is_bare() => defs.push(p.local),
            // A store into `a.f` / `a[i]` needs `a` (and `i`) to be there; it does not initialise `a`.
            Use::Def(p) => read(st, p, &mut errors),
            Use::Local(l) => defs.push(l),
            _ => {}
        });
        st.moved.extend(moves);
        for l in defs {
            st.moved.remove(&l);
            st.init.insert(l);
        }
        errors
    }

    fn check_uses<'b>(&mut self, b: BlockId, s: Option<usize>, walk: impl FnOnce(&mut dyn FnMut(Use<'b>))) {
        let mut found: Vec<String> = Vec::new();
        let body = self.body;
        let local = |l: Local, found: &mut Vec<String>| {
            if body.local(l).is_none() {
                found.push(format!("use of missing local _{}", l.0));
            }
        };
        fn place_locals(p: &Place, local: &impl Fn(Local, &mut Vec<String>), found: &mut Vec<String>) {
            local(p.local, found);
            for pr in &p.proj {
                if let Proj::Index(o) = pr {
                    op_locals(o, local, found);
                }
            }
        }
        fn op_locals(o: &Operand, local: &impl Fn(Local, &mut Vec<String>), found: &mut Vec<String>) {
            if let Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p) = o {
                place_locals(p, local, found);
            }
        }
        let abi = body.abi;
        let nregions = body.regions.len();
        walk(&mut |u| match u {
            Use::Def(p) | Use::Read(p) | Use::Consume(p) => place_locals(p, &local, &mut found),
            Use::Op(o) => op_locals(o, &local, &mut found),
            Use::Local(l) => local(l, &mut found),
            Use::Region(r) if r.0 as usize >= nregions => found.push(format!("missing region r{}", r.0)),
            Use::Region(_) => {}
            Use::Arena(a) => match a {
                ArenaRef::Region(r) if r.0 as usize >= nregions => found.push(format!("missing region r{}", r.0)),
                ArenaRef::Home(l) | ArenaRef::ObjectArena(l) => local(*l, &mut found),
                ArenaRef::ResultSink if !abi.result_sink => {
                    found.push("`result_sink` used but the CallAbi has no result sink".into())
                }
                ArenaRef::CallerParent if !abi.caller_parent => {
                    found.push("`caller_parent` used but the CallAbi has no caller parent".into())
                }
                _ => {}
            },
        });
        for m in found {
            self.err(Some(b), s, m);
        }
    }

    fn is_ref_ty(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| self.tcx.is_managed_ref(d.ty))
    }

    /// A bare local of a managed-Ref type whose kind is one of `kinds`.
    fn is_ref_local(&self, p: &Place, kinds: &[LocalKind]) -> bool {
        p.is_bare() && self.is_ref_ty(p.local) && self.body.local(p.local).is_some_and(|d| kinds.contains(&d.kind))
    }

    fn is_ref_temp(&self, l: Local) -> bool {
        self.body
            .local(l)
            .is_some_and(|d| d.kind == LocalKind::Temp && self.tcx.is_managed_ref(d.ty))
    }

    /// Depth-first over the CFG; every block must be reached with one agreed state.
    fn walk_paths(&mut self) {
        let mut seen: HashMap<usize, State> = HashMap::new();
        let mut stack = vec![(0usize, State { regions: Vec::new(), live: BTreeSet::new(), scopes: Vec::new() })];
        while let Some((bi, entry)) = stack.pop() {
            match seen.get(&bi) {
                Some(prev) if *prev == entry => continue,
                Some(prev) => {
                    let mut differ = Vec::new();
                    if prev.regions != entry.regions {
                        differ.push("open regions");
                    }
                    if prev.live != entry.live {
                        differ.push("live Ref temporaries");
                    }
                    if prev.scopes != entry.scopes {
                        differ.push("live debug scopes");
                    }
                    let message = format!("paths reach this block with different {}", differ.join(" and "));
                    self.err(Some(BlockId(bi as u32)), None, message);
                    continue;
                }
                None => {
                    seen.insert(bi, entry.clone());
                }
            }
            let b = BlockId(bi as u32);
            let block = &self.body.blocks[bi];
            let mut st = entry;
            for (si, s) in block.stmts.iter().enumerate() {
                match &s.kind {
                    StmtKind::RegionEnter(r) => st.regions.push(*r),
                    StmtKind::RegionExit(r) => {
                        if st.regions.pop() != Some(*r) {
                            self.err(Some(b), Some(si), format!("region_exit r{} does not close the innermost open region", r.0));
                        }
                    }
                    StmtKind::StorageLive(l) => {
                        if self.body.local(*l).is_none_or(|d| d.kind != LocalKind::Hidden(HiddenKind::DebugScope)) {
                            self.err(Some(b), Some(si), "storage_live of a local that is not a DebugScope");
                        } else if st.scopes.contains(l) {
                            self.err(Some(b), Some(si), format!("storage_live _{} while its scope is already live", l.0));
                        } else {
                            st.scopes.push(*l);
                        }
                    }
                    StmtKind::StorageDead(l) => {
                        if st.scopes.pop() != Some(*l) {
                            self.err(Some(b), Some(si), format!("storage_dead _{} does not close the innermost live debug scope", l.0));
                        }
                    }
                    StmtKind::RegionReset { region, dst } => {
                        if st.regions.last() != Some(region) {
                            self.err(Some(b), Some(si), format!("region_reset r{} outside its region", region.0));
                        }
                        if self.body.local(*dst).is_none_or(|d| d.kind != LocalKind::Hidden(HiddenKind::RegionArena)) {
                            self.err(Some(b), Some(si), "region_reset target is not a RegionArena local");
                        }
                    }
                    _ => {}
                }
                self.check_t1(&s.kind, b, si);
                let mut events = Vec::new();
                let mut arenas = Vec::new();
                s.kind.walk(&mut |u| {
                    if let Use::Arena(a) = u {
                        arenas.push(a);
                    } else {
                        events.push(self.temp_event(u));
                    }
                });
                for a in arenas {
                    self.check_arena(a, &st, b, Some(si));
                }
                self.apply_temps(&mut st, events, b, Some(si));
            }
            let Some(term) = &block.term else { continue };
            let mut events = Vec::new();
            let mut arenas = Vec::new();
            term.kind.walk(&mut |u| {
                if let Use::Arena(a) = u {
                    arenas.push(a);
                } else {
                    events.push(self.temp_event(u));
                }
            });
            for a in arenas {
                self.check_arena(a, &st, b, None);
            }
            self.apply_temps(&mut st, events, b, None);
            match &term.kind {
                TermKind::Return => {
                    if !st.regions.is_empty() {
                        self.err(Some(b), None, "return leaves regions open");
                    }
                    if !st.live.is_empty() {
                        self.err(Some(b), None, format!("return with unconsumed Ref temporaries {:?}", st.live));
                    }
                    if !st.scopes.is_empty() {
                        self.err(Some(b), None, format!("return leaves debug scopes live {:?}", st.scopes));
                    }
                }
                other => {
                    for next in other.successors() {
                        stack.push((next.0 as usize, st.clone()));
                    }
                }
            }
        }
    }

    /// RFC 0008 5.5 T1, as far as MIR can see it. A counted lease is written only as: a same-owner clone or a move
    /// into a bare Ref temporary (`Clone`, `MoveOut`, `SlotLoad`, `SlotTake`), through an owner-naming store
    /// (`Store`, `Rehome`, `SlotStore`: acquire, then release), or as the one bitwise relocation, `BufGrow`.
    /// shortcut: a bare Ref temporary is not proven to be a `ScopedTemporary`, tighten with the lease-owner lattice (#412).
    /// The `BufGrow` owner equality is `check_buf_owners`.
    fn check_t1(&mut self, kind: &StmtKind, b: BlockId, si: usize) {
        let mut problem = None;
        match kind {
            // A clone is one more lease for a local of its own; a move, rehome or create yields a protected temporary.
            StmtKind::Ref(RefOp::Clone { dst, .. }) if !self.is_ref_local(dst, &[LocalKind::Temp, LocalKind::Var, LocalKind::Val]) => {
                problem = Some(format!("Clone writes a lease into `{dst:?}`, not a bare Ref local"));
            }
            StmtKind::Ref(RefOp::MoveOut { dst, .. } | RefOp::Rehome { dst, .. } | RefOp::Create { dst, .. }) if !self.is_ref_local(dst, &[LocalKind::Temp]) => {
                problem = Some(format!("a transferred lease is written into `{dst:?}`, not a bare Ref temporary"));
            }
            // A raw handle copy into a field or slot: only `Store` may write a lease there.
            StmtKind::Assign(dst, Rvalue::Use(src)) if !dst.is_bare() && src.place().is_some_and(|p| p.is_bare() && self.is_ref_ty(p.local)) => {
                problem = Some(format!("a Ref handle is copied into `{dst:?}` without `Store`"));
            }
            StmtKind::Intrinsic { dst, op, args, arena } => {
                let buf = args.first().and_then(Operand::place).filter(|p| p.is_bare()).and_then(|p| self.body.local(p.local));
                let elem = buf.and_then(|l| self.tcx.buf_elem(l.ty).or_else(|| self.tcx.segbuf_elem(l.ty)));
                let ref_elem = elem.is_some_and(|e| self.tcx.is_managed_ref(e));
                problem = match op {
                    IntrinsicOp::SlotStore | IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake if elem.is_none() => {
                        Some(format!("{op:?}: buffer operand is not a bare `Buf`/`SegBuf` local, slot type unknown"))
                    }
                    IntrinsicOp::SlotTake | IntrinsicOp::SlotLoad if ref_elem => dst
                        .as_ref()
                        .map_or(Some(format!("{op:?} of a Ref has no destination")), |d| {
                            (!self.is_ref_local(d, &[LocalKind::Temp])).then(|| format!("{op:?} writes a Ref handle into `{d:?}`, not a bare Ref temporary"))
                        }),
                    IntrinsicOp::SlotStore if ref_elem && arena.is_none() => Some("SlotStore of a Ref handle without a destination owner".into()),
                    IntrinsicOp::BufGrow | IntrinsicOp::SegGrow if arena.is_none() => Some(format!("{op:?} without a destination arena")),
                    _ => None,
                };
            }
            _ => {}
        }
        if let Some(m) = problem {
            self.err(Some(b), Some(si), format!("T1: {m}"));
        }
    }

    /// The arena `a` exists at this point of the path.
    fn check_arena(&mut self, a: &ArenaRef, st: &State, b: BlockId, s: Option<usize>) {
        match a {
            ArenaRef::Region(r) if !st.regions.contains(r) => self.err(Some(b), s, format!("arena r{} is not open here", r.0)),
            ArenaRef::Current if st.regions.is_empty() && !self.body.abi.caller_parent => {
                self.err(Some(b), s, "`current` arena with no open region and no caller parent")
            }
            ArenaRef::Fresh(n) if self.body.local(Local(*n)).is_none_or(|d| d.kind != LocalKind::Hidden(HiddenKind::DynamicArena)) => {
                self.err(Some(b), s, format!("fresh arena _{n} is not a DynamicArena local"))
            }
            _ => {}
        }
    }

    /// The uses that matter to the Ref-temporary check.
    fn temp_event(&self, u: Use<'_>) -> Option<(Local, Event)> {
        let bare_ref = |p: &Place| (p.is_bare() && self.is_ref_temp(p.local)).then_some(p.local);
        match u {
            Use::Def(p) => bare_ref(p).map(|l| (l, Event::Define)),
            Use::Consume(p) => bare_ref(p).map(|l| (l, Event::Consume)),
            Use::Read(p) => bare_ref(p).map(|l| (l, Event::Read)),
            Use::Op(Operand::Move(p)) => bare_ref(p).map(|l| (l, Event::Consume)),
            Use::Op(Operand::Copy(p) | Operand::Reborrow(p)) => bare_ref(p).map(|l| (l, Event::Read)),
            _ => None,
        }
    }

    fn apply_temps(&mut self, st: &mut State, events: Vec<Option<(Local, Event)>>, b: BlockId, s: Option<usize>) {
        // Uses come before the definition within one statement, so reads see the old state.
        for (l, kind) in events.into_iter().flatten() {
            match kind {
                Event::Read | Event::Consume if !st.live.contains(&l) => {
                    self.err(Some(b), s, format!("Ref temporary _{} used while not live (never defined or already consumed)", l.0));
                }
                Event::Consume => {
                    st.live.remove(&l);
                }
                Event::Define => {
                    if !st.live.insert(l) {
                        self.err(Some(b), s, format!("Ref temporary _{} overwritten before being consumed", l.0));
                    }
                }
                Event::Read => {}
            }
        }
    }
}
