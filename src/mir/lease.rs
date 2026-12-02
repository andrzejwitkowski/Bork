//! Lease ownership of one MIR body (RFC 0008 5.4 Conf, 5.5 T1 and event lemma, 5.6 O1; #412).
//!
//! One forward fixpoint over the CFG. It maps each local to a stable arena identity ([`Own`]), not to another local, so
//! `b = x.buf; x = y; BufGrow(b, ObjectArena(x))` is caught: `x` was redefined and `b` still names the old owner. Every
//! definition of a local drops its facts first, then the statement's own rule adds new ones.
//!
//! What a fact means depends on the local's type: an object handle maps to the arena the object lives in, an `arenaOf`
//! value to that arena, a `Buf`/`SegBuf` to the arena that owns its slots, a `Ref` to the arena of its target.
//!
//! An owner or target that is not proven is `None`. Where a proof is required that is an error, never a guess.
//!
//! shortcut: facts do not cross a call (a callee's `Ref` result has no target), so a lease taken inside a callee is
//! checked in the callee against its own parameters; the planner (P3) keeps `DynamicScoped` groups out of calls.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use super::body::*;
use crate::ty::{TyCtx, TyId};

/// Receives `(statement, message)` for each violation; the statement is `None` for the terminator.
type Report<'a> = dyn FnMut(Option<usize>, String) + 'a;
/// The state on each outgoing edge of a block.
type Edges<S> = Vec<(BlockId, S)>;
/// `(block, statement, message)`.
pub(super) type Found = Vec<(BlockId, Option<usize>, String)>;

/// A forward fixpoint from the entry block (unreachable blocks are never analysed): `step` advances a block's state,
/// `edges` gives the state on each outgoing edge, `join` merges two states at a block entry. Returns the violations
/// of the settled states, once per block in order.
fn fixpoint<S: Clone + PartialEq>(
    entry: S,
    step: &dyn Fn(usize, &mut S, &mut Report),
    edges: &dyn Fn(usize, &S) -> Edges<S>,
    join: &dyn Fn(&S, &S) -> S,
) -> Found {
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

/// A stable arena identity.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Own {
    /// A `Buf` with no slots (`bufEmpty`): compatible with every owner.
    Empty,
    /// The arena of a pushed region.
    Lex(RegionId),
    /// The dynamic arena made by the `ArenaCreateDynamic` that defines this local.
    Dyn(Local),
    Root,
    Sink,
    CallerParent,
    /// The arena of the object an argument held at entry.
    Param(Local),
    /// The target of a `Ref` read out of a field or a buffer slot: any `DynamicScoped` arena this body made.
    AnyScoped,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum ObsSt {
    Pinned,
    /// Observed an absent target: nothing to release.
    NoPin,
    /// Registered in an arena: its drop registry releases the pin when that arena is destroyed.
    Registered(Own),
    Released,
    /// This path never reached the `Observe`.
    Unborn,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct Obs {
    born: Option<RegionId>,
    target: Option<Own>,
    st: BTreeSet<ObsSt>,
}

/// A counted `Ref` temporary: where its target lives and whose kind (`Arena`/`Borrow`, not counted) it carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Lease {
    target: Option<Own>,
    carrier: Option<Own>,
}

#[derive(Clone, PartialEq, Eq, Default)]
struct S {
    f: BTreeMap<Local, Own>,
    carrier: BTreeMap<Local, Own>,
    /// Buffer identity per local, so a relocation kills every copy of the old buffer.
    buf_id: BTreeMap<Local, u32>,
    dead: BTreeSet<u32>,
    live: BTreeMap<Local, Lease>,
    obs: BTreeMap<Local, Obs>,
    /// `absent` flag local -> its observation.
    flag: BTreeMap<Local, Local>,
    /// Ref slots registered for drop in a lexical arena, until that region ends.
    registered: BTreeMap<Local, RegionId>,
    /// Arenas that exist on every path to here (regions entered, dynamic arenas created).
    created: BTreeSet<Own>,
    /// For each arena, the ones that certainly existed before it did: arena ids grow with creation, so a lease from
    /// it to one of those has `id(owner) > id(target)` and is `Weak` (not counted) while no `Back` kind exists (#388).
    older: BTreeMap<Own, BTreeSet<Own>>,
}

fn agree<V: Copy + PartialEq>(a: &BTreeMap<Local, V>, b: &BTreeMap<Local, V>) -> BTreeMap<Local, V> {
    a.iter().filter_map(|(l, x)| (b.get(l) == Some(x)).then_some((*l, *x))).collect()
}

fn join(a: &S, b: &S) -> S {
    let f = a
        .f
        .iter()
        .filter_map(|(l, x)| match (x, b.f.get(l)?) {
            (Own::Empty, y) | (y, Own::Empty) => Some((*l, *y)),
            (x, y) => (x == y).then_some((*l, *x)),
        })
        .collect();
    let mut obs = a.obs.clone();
    for (l, o) in &b.obs {
        match obs.get_mut(l) {
            Some(e) => {
                e.st.extend(o.st.iter().copied());
                e.born = if e.born == o.born { e.born } else { None };
                e.target = if e.target == o.target { e.target } else { None };
            }
            None => {
                let mut o = o.clone();
                o.st.insert(ObsSt::Unborn);
                obs.insert(*l, o);
            }
        }
    }
    for (l, o) in obs.iter_mut() {
        if !b.obs.contains_key(l) {
            o.st.insert(ObsSt::Unborn);
        }
    }
    let mut live = a.live.clone();
    for (l, x) in &b.live {
        let e = live.entry(*l).or_insert(*x);
        if e.target != x.target {
            e.target = None;
        }
        if e.carrier != x.carrier {
            e.carrier = None;
        }
    }
    let mut registered = a.registered.clone();
    registered.extend(b.registered.iter().map(|(l, r)| (*l, *r)));
    S {
        f,
        carrier: agree(&a.carrier, &b.carrier),
        buf_id: agree(&a.buf_id, &b.buf_id),
        dead: a.dead.union(&b.dead).copied().collect(),
        live,
        obs,
        flag: agree(&a.flag, &b.flag),
        registered,
        created: a.created.intersection(&b.created).copied().collect(),
        older: a.older.iter().filter_map(|(k, x)| b.older.get(k).map(|y| (*k, x.intersection(y).copied().collect()))).collect(),
    }
}

struct Ctx<'a> {
    body: &'a Body,
    tcx: &'a TyCtx,
    /// Regions with a `RegionEnter`: the ones that have an arena (`lower.rs` `region_slots`).
    pushed: BTreeSet<RegionId>,
    /// `DynamicScoped` arenas by their local, with the lexical region of their parent (`None`: not lexical).
    scoped: BTreeMap<Local, Option<RegionId>>,
}

pub(super) fn check(body: &Body, tcx: &TyCtx) -> Found {
    let mut pushed = BTreeSet::new();
    for s in body.blocks.iter().flat_map(|b| &b.stmts) {
        if let StmtKind::RegionEnter(r) = s.kind {
            pushed.insert(r);
        }
    }
    let mut cx = Ctx { body, tcx, pushed, scoped: BTreeMap::new() };
    for s in body.blocks.iter().flat_map(|b| &b.stmts) {
        if let StmtKind::ArenaCreateDynamic { dst, parent, scoped: true } = &s.kind {
            let lexical = match cx.resolve(parent, s.region, &S::default()) {
                Some(Own::Lex(r)) => Some(r),
                _ => None,
            };
            cx.scoped.insert(*dst, lexical);
        }
    }
    let mut entry = S::default();
    for (i, l) in body.locals.iter().enumerate() {
        if l.kind == LocalKind::Arg && !cx.is_buf(l.ty) && !tcx.is_managed_ref(l.ty) {
            entry.f.insert(Local(i as u32), Own::Param(Local(i as u32)));
        }
    }
    fixpoint(entry, &|bi, st, rep| cx.block(bi, st, rep), &|bi, st| cx.edges(bi, st), &join)
}

/// One definition by a statement: the local, what it now holds and its buffer identity.
struct Gen {
    local: Local,
    own: Option<Own>,
    carrier: Option<Own>,
    buf: Option<u32>,
}

impl Gen {
    fn new(local: Local) -> Gen {
        Gen { local, own: None, carrier: None, buf: None }
    }
}

impl Ctx<'_> {
    // --- identities ---

    /// The arena a region's allocations and registrations go to: its nearest pushed ancestor, as `arena_of` in lowering.
    fn eff(&self, r: RegionId) -> Own {
        let mut at = Some(r);
        while let Some(x) = at {
            if self.pushed.contains(&x) {
                return Own::Lex(x);
            }
            at = self.body.regions[x.0 as usize].parent;
        }
        Own::CallerParent
    }

    fn nested(&self, r: RegionId, p: RegionId) -> bool {
        let mut at = Some(r);
        while let Some(x) = at {
            if x == p {
                return true;
            }
            at = self.body.regions[x.0 as usize].parent;
        }
        false
    }

    /// The lexical parent region when `o` is a `DynamicScoped` arena.
    fn scoped_parent(&self, o: Own) -> Option<RegionId> {
        match o {
            Own::Dyn(n) => self.scoped.get(&n).copied().flatten(),
            _ => None,
        }
    }

    /// The `DynamicScoped` arenas `o` may be: itself, or every one of this body for `AnyScoped`.
    fn scoped_targets(&self, o: Own) -> Vec<Own> {
        match o {
            Own::AnyScoped => self.scoped.keys().map(|n| Own::Dyn(*n)).collect(),
            Own::Dyn(_) if self.scoped_parent(o).is_some() => vec![o],
            _ => Vec::new(),
        }
    }

    /// `Scope(p)` (RFC 5.4): the arenas whose lifetime lies inside region `p`.
    fn in_scope(&self, o: Own, p: RegionId) -> bool {
        match o {
            Own::Lex(r) => self.nested(r, p),
            Own::Dyn(_) => self.scoped_parent(o).is_some_and(|q| self.nested(q, p)),
            _ => false,
        }
    }

    /// The arena an operand names at a statement of `region`, mirroring `arena_ref` in lowering.
    fn resolve(&self, a: &ArenaRef, region: RegionId, st: &S) -> Option<Own> {
        match a {
            ArenaRef::Current => Some(self.eff(region)),
            ArenaRef::Region(r) => Some(self.eff(*r)),
            ArenaRef::Fresh(n) => Some(Own::Dyn(Local(*n))),
            ArenaRef::ObjectArena(l) => st.f.get(l).copied(),
            ArenaRef::Home(_) => None,
            ArenaRef::ResultSink => Some(Own::Sink),
            ArenaRef::CallerParent => Some(Own::CallerParent),
            ArenaRef::Root => Some(Own::Root),
        }
    }

    // --- types ---

    fn is_buf(&self, ty: TyId) -> bool {
        self.tcx.buf_elem(ty).or_else(|| self.tcx.segbuf_elem(ty)).is_some()
    }

    fn place_ty(&self, p: &Place) -> Option<TyId> {
        let mut ty = self.body.local(p.local)?.ty;
        for pr in &p.proj {
            match pr {
                Proj::Deref if !self.tcx.is_managed_ref(ty) => {}
                Proj::Field(i) => {
                    let name = crate::mono::class_instance_name(self.tcx, self.tcx.deref_ty(ty))?;
                    ty = *self.body.classes.get(&name)?.get(*i as usize)?;
                }
                _ => return None,
            }
        }
        Some(ty)
    }

    /// `x.f` or `x.*.f`: a field of the object `x` names, so it lives in `x`'s arena.
    fn field_base(p: &Place) -> Option<Local> {
        matches!(p.proj.as_slice(), [Proj::Field(_)] | [Proj::Deref, Proj::Field(_)]).then_some(p.local)
    }

    /// Whether a value of `ty` holds a raw `Buf` that a bitwise copy would share with another arena.
    fn holds_buf(&self, ty: TyId, depth: u32) -> bool {
        if self.is_buf(ty) {
            return true;
        }
        // `Vec` and `SegVec` have their own deep copy; any other class is copied field by field.
        if depth > 6 || self.tcx.is_vec(ty) {
            return false;
        }
        crate::mono::class_instance_name(self.tcx, ty)
            .and_then(|n| self.body.classes.get(&n))
            .is_some_and(|fs| fs.iter().any(|f| self.holds_buf(*f, depth + 1)))
    }

    fn is_ref_temp(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| d.kind == LocalKind::Temp && self.tcx.is_managed_ref(d.ty))
    }

    // --- facts ---

    /// What a place holds: a bare local follows the facts, a field of `x` is in `x`'s arena.
    fn read(&self, st: &S, p: &Place) -> Option<Own> {
        if p.is_bare() {
            st.f.get(&p.local).copied()
        } else {
            Self::field_base(p).and_then(|b| st.f.get(&b).copied())
        }
    }

    /// The target of a `Ref` read through a projection: not tracked per field, so any scoped arena of this body.
    fn field_target(&self, p: &Place) -> Option<Own> {
        (!p.is_bare() && !self.scoped.is_empty()).then_some(Own::AnyScoped)
    }

    /// The owner whose kind a `Ref` read from `p` carries.
    fn carrier_of(&self, st: &S, p: &Place) -> Option<Own> {
        if !p.is_bare() {
            return Self::field_base(p).and_then(|b| st.f.get(&b).copied());
        }
        st.carrier.get(&p.local).copied().or_else(|| {
            let d = self.body.local(p.local)?;
            (matches!(d.kind, LocalKind::Var | LocalKind::Val) && self.tcx.is_managed_ref(d.ty)).then(|| self.eff(d.region))
        })
    }

    fn conf(&self, st: &S, owner: Option<Own>, target: Option<Own>, what: &str, rep: &mut Report, si: Option<usize>) {
        for t in target.map(|t| self.scoped_targets(t)).unwrap_or_default() {
            let Some(q) = self.scoped_parent(t) else { continue };
            if owner.is_some_and(|o| st.older.get(&o).is_some_and(|x| x.contains(&t))) {
                continue;
            }
            match owner {
                Some(o) if self.in_scope(o, q) => {}
                Some(o) => rep(si, format!("Conf: {what}: counted lease {o:?} -> scoped arena {t:?} is outside Scope(parent r{})", q.0)),
                None => rep(si, format!("Conf: {what}: the owner of a counted lease into scoped arena {t:?} is not proven")),
            }
        }
    }

    /// Why a lease with this `target` and `carrier` cannot be live where region `r` ends.
    fn outlives(&self, target: Option<Own>, carrier: Option<Own>, r: RegionId) -> Option<String> {
        let ends = |o: Own| matches!(o, Own::Lex(x) if self.nested(x, r));
        if let Some(t) = target {
            for t in self.scoped_targets(t) {
                if self.scoped_parent(t).is_some_and(|q| self.nested(q, r)) {
                    return Some(format!("outlives the lexical parent (r{}) of its DynamicScoped target {t:?}", r.0));
                }
            }
            if ends(t) {
                return Some(format!("outlives its target arena {t:?}"));
            }
        }
        carrier.filter(|c| ends(*c)).map(|c| format!("outlives the arena {c:?} whose kind it carries"))
    }

    /// Region `r` ends (`reset`: its arena is cleared and reused).
    fn close(&self, st: &mut S, r: RegionId, reset: bool, rep: &mut Report, si: usize) {
        let what = if reset { "reset" } else { "end" };
        for (l, ls) in &st.live {
            if let Some(m) = self.outlives(ls.target, ls.carrier, r) {
                rep(Some(si), format!("Ref temporary _{} {m} at the {what} of r{}", l.0, r.0));
            }
        }
        for (l, o) in st.obs.iter_mut() {
            if o.born == Some(r) && o.st.contains(&ObsSt::Pinned) {
                rep(Some(si), format!("observation _{} outlives the region it was taken in (r{})", l.0, r.0));
                o.st.remove(&ObsSt::Pinned);
            }
            let released: Vec<ObsSt> = o.st.iter().copied().filter(|s| matches!(s, ObsSt::Registered(Own::Lex(x)) if self.nested(*x, r))).collect();
            for s in released {
                o.st.remove(&s);
                o.st.insert(ObsSt::Released);
            }
            if o.st.iter().any(|s| matches!(s, ObsSt::Pinned | ObsSt::Registered(_))) {
                if let Some(m) = self.outlives(o.target, None, r) {
                    rep(Some(si), format!("observation _{} {m} at the {what} of r{}", l.0, r.0));
                }
            }
        }
        st.registered.retain(|_, q| !self.nested(*q, r));
    }

    // --- transfer ---

    fn block(&self, bi: usize, st: &mut S, rep: &mut Report) {
        let block = &self.body.blocks[bi];
        for (si, s) in block.stmts.iter().enumerate() {
            self.stmt(st, s, ((bi as u32) << 12) | si as u32, si, rep);
        }
        let Some(t) = &block.term else { return };
        let mut defs = Vec::new();
        let (mut tdef, mut tcons) = (Vec::new(), Vec::new());
        t.kind.walk(&mut |u| self.collect(u, &mut defs, &mut tdef, &mut tcons));
        for c in tcons {
            st.live.remove(&c);
        }
        for d in &defs {
            self.kill(st, *d);
        }
        for d in tdef {
            st.live.insert(d, Lease { target: None, carrier: None });
        }
        let args: &[Operand] = match &t.kind {
            TermKind::Call { args, .. } | TermKind::CallClosure { args, .. } => args,
            _ => &[],
        };
        for a in args {
            self.leaves_body(st, a, "passed to a call", rep, None);
        }
        if let TermKind::Return = t.kind {
            self.leaves_body(st, &Operand::Copy(Place::local(self.body.ret)), "returned", rep, None);
            for (l, o) in &st.obs {
                if o.st.contains(&ObsSt::Pinned) {
                    rep(None, format!("observation _{} still holds its pin at return", l.0));
                }
            }
        }
    }

    fn collect(&self, u: Use<'_>, defs: &mut Vec<Local>, tdef: &mut Vec<Local>, tcons: &mut Vec<Local>) {
        let temp = |p: &Place| (p.is_bare() && self.is_ref_temp(p.local)).then_some(p.local);
        match u {
            Use::Def(p) => {
                if p.is_bare() {
                    defs.push(p.local);
                }
                tdef.extend(temp(p));
            }
            Use::Local(l) => defs.push(l),
            Use::Consume(p) | Use::Op(Operand::Move(p)) => tcons.extend(temp(p)),
            _ => {}
        }
    }

    /// A `Ref` whose target is a `DynamicScoped` arena may not leave the body by a call, a return or a capture: the
    /// callee or the caller could store it under an owner outside `Scope(parent)`. The planner keeps such groups out of
    /// those flows (P3); this checks it.
    fn leaves_body(&self, st: &S, op: &Operand, how: &str, rep: &mut Report, si: Option<usize>) {
        let Some(p) = op.place().filter(|p| p.is_bare()) else { return };
        if !self.body.local(p.local).is_some_and(|d| self.tcx.is_managed_ref(d.ty)) {
            return;
        }
        if let Some(t) = st.f.get(&p.local).copied().filter(|t| self.scoped_parent(*t).is_some()) {
            rep(si, format!("Conf: a Ref into scoped arena {t:?} is {how}"));
        }
    }

    fn kill(&self, st: &mut S, l: Local) {
        st.f.remove(&l);
        st.carrier.remove(&l);
        st.buf_id.remove(&l);
        st.flag.remove(&l);
    }

    /// A buffer operand must not name storage that a relocation already consumed.
    fn live_buf(&self, st: &S, p: &Place, rep: &mut Report, si: usize) {
        if p.is_bare() && st.buf_id.get(&p.local).is_some_and(|i| st.dead.contains(i)) {
            rep(Some(si), format!("T1: `_{}` names a buffer whose storage was relocated by a grow", p.local.0));
        }
    }

    /// A buffer written into a field of the object `x`: `x`'s arena must own it.
    fn field_store(&self, st: &S, dst: &Place, owner: Option<Own>, rep: &mut Report, si: usize) {
        let expected = Self::field_base(dst).and_then(|b| st.f.get(&b).copied());
        let ok = match (owner, expected) {
            (Some(Own::Empty), _) => true,
            (Some(o), Some(e)) => o == e,
            _ => false,
        };
        if !ok {
            rep(Some(si), format!("T1: a buffer is stored into `{dst:?}` without a proof that its owner is that object's arena"));
        }
    }

    /// A value copy `dst = src` (assignment, move, borrow): the facts follow the value.
    fn copy(&self, st: &S, dst: &Place, src: &Place, site: u32, rep: &mut Report, si: usize, gens: &mut Vec<Gen>) {
        let dst_buf = self.place_ty(dst).is_some_and(|t| self.is_buf(t));
        let src_buf = self.place_ty(src).is_some_and(|t| self.is_buf(t));
        if dst_buf || src_buf {
            self.live_buf(st, src, rep, si);
            let owner = self.read(st, src);
            if !dst.is_bare() {
                self.field_store(st, dst, owner, rep, si);
            } else {
                let mut g = Gen::new(dst.local);
                g.own = owner;
                g.buf = if src.is_bare() { st.buf_id.get(&src.local).copied() } else { None }.or(Some(site));
                gens.push(g);
            }
        } else if dst.is_bare() {
            let mut g = Gen::new(dst.local);
            g.own = self.read(st, src).filter(|_| src.is_bare());
            g.carrier = self.carrier_of(st, src);
            gens.push(g);
        }
    }

    fn stmt(&self, st: &mut S, s: &Statement, site: u32, si: usize, rep: &mut Report) {
        let region = s.region;
        match &s.kind {
            StmtKind::RegionExit(r) => self.close(st, *r, false, rep, si),
            StmtKind::RegionReset { region: r, .. } => self.close(st, *r, true, rep, si),
            _ => {}
        }
        let mut defs = Vec::new();
        let (mut tdef, mut tcons) = (Vec::new(), Vec::new());
        s.kind.walk(&mut |u| self.collect(u, &mut defs, &mut tdef, &mut tcons));
        let mut gens: Vec<Gen> = Vec::new();
        let mut dead: Option<u32> = None;
        let mut after: Option<(Local, Obs)> = None;
        let mut flag: Option<(Local, Local)> = None;
        let mut registered: Option<(Local, RegionId)> = None;
        let mut obs_edit: Option<(Local, ObsSt, Vec<ObsSt>)> = None;
        match &s.kind {
            StmtKind::Alloc { dst, arena, .. } if dst.is_bare() => {
                let mut g = Gen::new(dst.local);
                g.own = self.resolve(arena, region, st);
                gens.push(g);
            }
            StmtKind::ArenaCreateDynamic { dst, scoped: true, .. } if self.scoped.get(dst) == Some(&None) => {
                rep(Some(si), "Conf: a DynamicScoped arena needs a lexical parent".into());
            }
            StmtKind::RegisterStrongRoot { owner, arena } => {
                self.conf(st, self.resolve(owner, region, st), Some(Own::Dyn(*arena)), "RegisterStrongRoot", rep, Some(si));
            }
            StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src) | Operand::Reborrow(src))) | StmtKind::Move { dst, src } | StmtKind::Borrow { dst, src, .. } => {
                self.copy(st, dst, src, site, rep, si, &mut gens);
            }
            StmtKind::CopyInto { src, .. } | StmtKind::Promote { src, .. } if self.place_ty(src).is_some_and(|t| self.holds_buf(t, 0)) => {
                rep(Some(si), "T1: a value holding a raw `Buf` is copied across arenas without its slots being re-homed".into());
            }
            // A captured `Ref` the environment owns is a lease from the environment's arena.
            StmtKind::Assign(_, Rvalue::Closure { captures, owned_refs, arena, .. }) => {
                let owner = self.resolve(arena, region, st);
                for (c, owned) in captures.iter().zip(owned_refs) {
                    let target = c.place().filter(|p| p.is_bare()).and_then(|p| st.f.get(&p.local).copied());
                    if *owned {
                        self.conf(st, owner, target, "closure capture", rep, Some(si));
                    }
                }
            }
            StmtKind::Ref(op) => self.ref_op(st, op, region, rep, si, &mut gens),
            StmtKind::RegisterDrop { arena, place, glue: DropGlue::RefSlot } if place.is_bare() => {
                if let Some(Own::Lex(r)) = self.resolve(arena, region, st) {
                    registered = Some((place.local, r));
                }
            }
            StmtKind::Observe { obs, object, absent, value } => {
                let target = value.place().filter(|p| p.is_bare()).and_then(|p| st.f.get(&p.local).copied());
                if st.obs.get(obs).is_some_and(|o| o.st.iter().any(|x| matches!(x, ObsSt::Pinned | ObsSt::Registered(_)))) {
                    rep(Some(si), format!("observation _{} is taken again while its pin is still held", obs.0));
                }
                let born = match self.eff(region) {
                    Own::Lex(r) => Some(r),
                    _ => None,
                };
                after = Some((*obs, Obs { born, target, st: BTreeSet::from([ObsSt::Pinned, ObsSt::NoPin]) }));
                flag = Some((*absent, *obs));
                let mut g = Gen::new(*object);
                g.own = target;
                gens.push(g);
            }
            StmtKind::ObservationRegister { arena, obs } => match st.obs.get(obs) {
                Some(o) if o.st == BTreeSet::from([ObsSt::Pinned]) => {
                    let a = self.resolve(arena, region, st);
                    if a.is_none() {
                        rep(Some(si), format!("observation _{} is registered in an arena that is not proven", obs.0));
                    }
                    for q in o.target.map(|t| self.scoped_targets(t)).unwrap_or_default().into_iter().filter_map(|t| self.scoped_parent(t)) {
                        if a.is_some_and(|a| !self.in_scope(a, q)) {
                            rep(Some(si), format!("Conf: observation _{} is registered in {a:?}, outside Scope(parent r{}) of its target", obs.0, q.0));
                        }
                    }
                    if let Some(a) = a {
                        obs_edit = Some((*obs, ObsSt::Registered(a), vec![ObsSt::Pinned]));
                    }
                }
                _ => rep(Some(si), format!("observation _{} is registered without a pin on every path", obs.0)),
            },
            StmtKind::ObservationRelease(obs) => match st.obs.get(obs) {
                Some(o) if !o.st.is_empty() && o.st.iter().all(|x| matches!(x, ObsSt::Pinned | ObsSt::Registered(_))) => {
                    obs_edit = Some((*obs, ObsSt::Released, o.st.iter().copied().collect()));
                }
                _ => rep(Some(si), format!("observation _{} is released twice, never taken or has no pin on every path", obs.0)),
            },
            StmtKind::Intrinsic { dst, op, args, arena } => self.intrinsic(st, dst.as_ref(), *op, args, arena.as_ref(), region, site, rep, si, &mut gens, &mut dead),
            _ => {}
        }
        // Event lemma (RFC 5.5): a slot registered for drop owns a lease, so only `Store` (acquire, then release) may write it.
        if !matches!(s.kind, StmtKind::Ref(RefOp::Store { .. })) {
            for d in &defs {
                if st.registered.contains_key(d) {
                    rep(Some(si), format!("T1: registered Ref slot _{} is overwritten without releasing its lease (only `Store` may write it)", d.0));
                }
            }
        }
        for c in tcons {
            st.live.remove(&c);
        }
        for d in &defs {
            self.kill(st, *d);
        }
        for g in gens {
            if let Some(o) = g.own {
                st.f.insert(g.local, o);
            }
            if let Some(c) = g.carrier {
                st.carrier.insert(g.local, c);
            }
            if let Some(b) = g.buf {
                st.buf_id.insert(g.local, b);
                st.dead.remove(&b);
            }
        }
        if let Some(i) = dead {
            st.dead.insert(i);
        }
        let born = match &s.kind {
            StmtKind::RegionEnter(r) => Some(Own::Lex(*r)),
            StmtKind::ArenaCreateDynamic { dst, .. } => Some(Own::Dyn(*dst)),
            _ => None,
        };
        if let Some(o) = born {
            st.older.insert(o, st.created.clone());
            st.created.insert(o);
        }
        for d in tdef {
            st.live.insert(d, Lease { target: st.f.get(&d).copied(), carrier: st.carrier.get(&d).copied() });
        }
        if let Some((l, o)) = after {
            st.obs.insert(l, o);
        }
        if let Some((a, o)) = flag {
            st.flag.insert(a, o);
        }
        if let Some((l, r)) = registered {
            st.registered.insert(l, r);
        }
        if let Some((l, add, remove)) = obs_edit {
            if let Some(o) = st.obs.get_mut(&l) {
                for r in remove {
                    o.st.remove(&r);
                }
                o.st.insert(add);
            }
        }
    }

    fn ref_op(&self, st: &S, op: &RefOp, region: RegionId, rep: &mut Report, si: usize, gens: &mut Vec<Gen>) {
        let target_of = |v: &Operand| v.place().filter(|p| p.is_bare()).and_then(|p| st.f.get(&p.local).copied());
        match op {
            RefOp::Create { dst, source, target, .. } => {
                let (o, t) = (self.resolve(source, region, st), self.resolve(target, region, st));
                self.conf(st, o, t, "Create", rep, Some(si));
                if dst.is_bare() {
                    let mut g = Gen::new(dst.local);
                    (g.own, g.carrier) = (t, o);
                    gens.push(g);
                }
            }
            RefOp::Clone { dst, src } => {
                if let (true, Some(p)) = (dst.is_bare(), src.place()) {
                    let mut g = Gen::new(dst.local);
                    // Same-owner clone keeps `Arena`/`Borrow` kinds uncounted, so the copy is valid only while the
                    // arena of the source lives: it carries that owner.
                    (g.own, g.carrier) = (target_of(src).or_else(|| self.field_target(p)), self.carrier_of(st, p));
                    gens.push(g);
                }
            }
            RefOp::MoveOut { dst, src } => {
                if dst.is_bare() {
                    let mut g = Gen::new(dst.local);
                    (g.own, g.carrier) = (self.read(st, src).filter(|_| src.is_bare()).or_else(|| self.field_target(src)), self.carrier_of(st, src));
                    gens.push(g);
                }
            }
            RefOp::Rehome { dst, owner, value } => {
                let (o, t) = (self.resolve(owner, region, st), target_of(value));
                self.conf(st, o, t, "Rehome", rep, Some(si));
                if dst.is_bare() {
                    let mut g = Gen::new(dst.local);
                    (g.own, g.carrier) = (t, o);
                    gens.push(g);
                }
            }
            RefOp::Store { owner, value, .. } => self.conf(st, self.resolve(owner, region, st), target_of(value), "Store", rep, Some(si)),
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn intrinsic(&self, st: &S, dst: Option<&Place>, op: IntrinsicOp, args: &[Operand], arena: Option<&ArenaRef>, region: RegionId, site: u32, rep: &mut Report, si: usize, gens: &mut Vec<Gen>, dead: &mut Option<u32>) {
        let a0 = args.first().and_then(Operand::place);
        if matches!(op, IntrinsicOp::SlotLoad | IntrinsicOp::SlotStore | IntrinsicOp::SlotTake | IntrinsicOp::SlotDrop | IntrinsicOp::BufGrow | IntrinsicOp::SegGrow | IntrinsicOp::BufCap) {
            if let Some(p) = a0 {
                self.live_buf(st, p, rep, si);
            }
        }
        let buf_owner = a0.and_then(|p| self.read(st, p));
        let dest = arena.and_then(|a| self.resolve(a, region, st));
        let (mut own, mut carrier, mut buf) = (None, None, None);
        match op {
            IntrinsicOp::BufEmpty => (own, buf) = (Some(Own::Empty), Some(site)),
            IntrinsicOp::ArenaOf => own = dest,
            IntrinsicOp::BufAlloc => (own, buf) = (buf_owner.filter(|_| a0.is_some_and(Place::is_bare)), Some(site)),
            IntrinsicOp::BufGrow | IntrinsicOp::SegGrow if arena.is_some() => {
                if !matches!((buf_owner, dest), (Some(Own::Empty), _)) && !matches!((buf_owner, dest), (Some(b), Some(d)) if b == d) {
                    rep(Some(si), format!("T1: {op:?}: the source buffer is not proven to be owned by the destination arena"));
                }
                *dead = a0.filter(|p| p.is_bare()).and_then(|p| st.buf_id.get(&p.local).copied());
                (own, buf) = (dest, Some(site));
            }
            IntrinsicOp::SlotStore if arena.is_some() => {
                if !matches!((buf_owner, dest), (Some(b), Some(d)) if b == d) {
                    rep(Some(si), "T1: SlotStore: the buffer is not proven to be owned by the destination arena".into());
                }
                let value = args.get(2).and_then(Operand::place).filter(|p| p.is_bare()).and_then(|p| st.f.get(&p.local).copied());
                self.conf(st, dest, value, "SlotStore", rep, Some(si));
            }
            IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake => (carrier, own) = (buf_owner, (!self.scoped.is_empty()).then_some(Own::AnyScoped)),
            _ => {}
        }
        let Some(d) = dst else { return };
        if d.is_bare() {
            gens.push(Gen { local: d.local, own, carrier, buf });
        } else if self.place_ty(d).is_some_and(|t| self.is_buf(t)) {
            self.field_store(st, d, own, rep, si);
        }
    }

    // --- control flow ---

    /// The state on each outgoing edge. A switch on an `absent` flag splits the observation's states: `1` is absent
    /// (no pin), `0` present. An edge the state rules out is infeasible and is not followed.
    fn edges(&self, bi: usize, st: &S) -> Edges<S> {
        let Some(term) = &self.body.blocks[bi].term else { return Vec::new() };
        let TermKind::Switch { value: Operand::Copy(v) | Operand::Move(v), cases, otherwise } = &term.kind else {
            return term.kind.successors().into_iter().map(|t| (t, st.clone())).collect();
        };
        let Some(obs) = v.is_bare().then(|| st.flag.get(&v.local).copied()).flatten() else {
            return term.kind.successors().into_iter().map(|t| (t, st.clone())).collect();
        };
        let refine = |absent: bool| {
            let mut g = st.clone();
            let o = g.obs.get_mut(&obs)?;
            o.st.remove(&if absent { ObsSt::Pinned } else { ObsSt::NoPin });
            (!o.st.is_empty()).then_some(g)
        };
        let mut out = Vec::new();
        for (c, t) in cases {
            out.extend(refine(*c != 0).map(|g| (*t, g)));
        }
        out.extend(refine(cases.iter().all(|(c, _)| *c == 0)).map(|g| (*otherwise, g)));
        out
    }
}
