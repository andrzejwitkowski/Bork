//! Object-lifetime rules on MIR (RFC 0006 M4a, #217): a handle to an object allocated in an inner region that is
//! stored into an object that outlives that region. Run by `check` on the MIR `bork build` lowers.
//!
//! Not here, and staying in `escape.rs`: `return_via_var`, an alias returned, and the rest of "returning a value whose
//! bytes live in an inner region". MIR sees those objects allocated in the result sink, which is correct for the
//! lifetime, so rejecting them is a language rule, not a lifetime fact.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use super::body::*;
use super::lease::place_ty;
use super::plan::{carries, copy_holds_handles};
use crate::region_walk::RegionSite;
use crate::span::Span;
use crate::hir::CaptureMode;
use crate::ty::{TyCtx, TyId};

/// Where something a body hands on comes from, as its caller names it (the terms of RFC 0009 §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Src {
    /// The object argument `i` is.
    Arg(u32),
    /// Something argument `i` holds (for a callable: what calling it can return).
    Under(u32),
    /// Made by the callee. Where it was allocated is a separate fact.
    Fresh,
    /// Made by the callee and not shown to be allocated in the result sink.
    Local,
}

/// Where it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Dst {
    /// Into the object argument `j` is.
    Arg(u32),
    /// Into something argument `j` holds.
    Under(u32),
    /// Into the variable capture `j` names by address.
    Var(u32),
    /// It is the result.
    Ret,
    /// The result holds it.
    InRet,
}

/// For each body (by name) what it does with what it is given, directly or through its calls. The only escape contract of
/// a function; transitional (#575 takes it over). A name that is missing means every effect, never none.
pub type Stores = HashMap<String, BTreeSet<(Src, Dst)>>;

/// Whether the statement leaves the destination holding something of the source's lifetime. `CopyInto` makes new storage
/// (arrays, `Vec`s, text, enum slots): the copy keeps only the handles its *elements* hold, never the source's own storage.
fn retains(body: &Body, tcx: &TyCtx, k: &StmtKind, src: &Place) -> bool {
    let Some(ty) = place_ty(body, tcx, src) else { return true };
    if !matches!(k, StmtKind::CopyInto { .. }) {
        return carries(tcx, ty);
    }
    copy_holds_handles(tcx, ty)
}

/// An abstract object. The set of them is fixed by the body before anything is propagated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Obj {
    Arg(u32),
    Under(u32),
    /// An allocation, a closure literal or a buffer read: block and statement.
    Site(u32, u32),
    /// The result of the call that ends a block: a point for what the callee says about it.
    Res(u32),
    /// What the callee made and its result holds.
    Content(u32),
}

type Set = BTreeSet<Obj>;

#[cfg(test)]
thread_local! {
    /// Objects popped by [`Facts::walk`], for the scaling test.
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Makes [`Cx::facts`] read the statements backwards, for the order test.
    static BACKWARDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const FRESH: u8 = 1;
const LOCAL: u8 = 2;

/// Where an object may have been allocated.
enum Made<'a> {
    Alloc(&'a ArenaTarget),
    Closure(&'a ArenaTarget, bool),
    /// A closure read from a buffer: no depth is known (its environment is #589).
    Load(Local),
    /// `sink` is `hidden[1]`: the builder pushes the caller parent first and the result sink only if there is one.
    Call { sink: Option<&'a ArenaTarget>, callable: bool, direct: bool },
}

/// What is known so far. Everything only grows.
#[derive(Default)]
struct Facts {
    may: HashMap<Local, Set>,
    holds: HashMap<Obj, Set>,
    /// What the environment of a closure literal holds.
    env: HashMap<Obj, Set>,
    /// `FRESH` / `LOCAL` of a call's objects.
    flags: HashMap<Obj, u8>,
    grew: bool,
}

impl Facts {
    fn add<K: std::hash::Hash + Eq>(map: &mut HashMap<K, Set>, key: K, more: &Set, grew: &mut bool) {
        if more.is_empty() {
            return;
        }
        let to = map.entry(key).or_default();
        let before = to.len();
        to.extend(more.iter().copied());
        *grew |= to.len() != before;
    }
    fn may(&mut self, l: Local, more: &Set) {
        Self::add(&mut self.may, l, more, &mut self.grew);
    }
    fn holds(&mut self, o: Obj, more: &Set) {
        Self::add(&mut self.holds, o, more, &mut self.grew);
    }
    fn flag(&mut self, o: Obj, bit: u8) {
        let f = self.flags.entry(o).or_default();
        self.grew |= *f & bit == 0;
        *f |= bit;
    }
    fn of(&self, l: Local) -> Set {
        self.may.get(&l).cloned().unwrap_or_default()
    }

    /// One field or element down.
    fn step(&self, from: &Set) -> Set {
        let mut out = Set::new();
        for o in from {
            out.extend(self.holds.get(o).into_iter().flatten().copied());
            if let Obj::Arg(i) | Obj::Under(i) = o {
                out.insert(Obj::Under(*i));
            }
        }
        out
    }

    /// `from` and everything it holds. `env` also goes into closure environments; `skip` leaves out what the results of
    /// these calls hold of their arguments.
    fn walk(&self, from: &Set, env: bool, skip: &HashSet<Obj>) -> Set {
        let mut seen = from.clone();
        let mut work: Vec<Obj> = from.iter().copied().collect();
        while let Some(o) = work.pop() {
            #[cfg(test)]
            STEPS.with(|s| s.set(s.get() + 1));
            let held = self.holds.get(&o).into_iter().flatten().filter(|_| !skip.contains(&o));
            for n in held.chain(self.env.get(&o).into_iter().flatten().filter(|_| env)) {
                if seen.insert(*n) {
                    work.push(*n);
                }
            }
        }
        seen
    }

    /// Everything reached from inside `from`, itself left out unless it holds itself.
    fn contents(&self, from: &Set) -> Set {
        let mut inside = self.step(from);
        inside.extend(from.iter().flat_map(|o| self.env.get(o).into_iter().flatten().copied()));
        self.walk(&inside, true, &HashSet::new())
    }
}

/// Whether a value of `ty` brings a lexical lifetime obligation. A reference does not: its rules are the verifier's.
fn obliges(tcx: &TyCtx, ty: TyId) -> bool {
    !tcx.is_managed_ref(ty) && carries(tcx, ty)
}

/// The order [`Cx::facts`] reads blocks and statements in. The result does not depend on it; a test reads backwards.
fn order(n: usize) -> impl Iterator<Item = usize> {
    #[cfg(test)]
    let backwards = BACKWARDS.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let backwards = false;
    (0..n).map(move |i| if backwards { n - 1 - i } else { i })
}

fn fields(p: &Place) -> usize {
    p.proj.iter().filter(|x| matches!(x, Proj::Field(_) | Proj::Index(_))).count()
}

/// The place capture or argument `n` of a callee is at a call: captures first.
fn actual<'a>(n: u32, caps: &'a [Option<Place>], args: &'a [Operand]) -> Option<&'a Place> {
    match (n as usize).checked_sub(caps.len()) {
        None => caps[n as usize].as_ref(),
        Some(m) => args.get(m).and_then(Operand::place),
    }
}

struct Cx<'a> {
    body: &'a Body,
    tcx: &'a TyCtx,
    stores: &'a Stores,
    args: Vec<Local>,
    callees: HashMap<BlockId, Held>,
    made: HashMap<Obj, Made<'a>>,
}

impl<'a> Cx<'a> {
    fn new(body: &'a Body, stores: &'a Stores, tcx: &'a TyCtx) -> Cx<'a> {
        let args = body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).map(|(i, _)| Local(i as u32)).collect();
        let mut made = HashMap::new();
        for (bi, block) in body.blocks.iter().enumerate() {
            for (si, s) in block.stmts.iter().enumerate() {
                let at = Obj::Site(bi as u32, si as u32);
                match &s.kind {
                    StmtKind::Alloc { dst, kind: AllocKind::Object { .. } | AllocKind::EnumSlot { .. }, arena } if dst.is_bare() => {
                        made.insert(at, Made::Alloc(arena));
                    }
                    StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) => {
                        made.insert(at, Made::Closure(arena, !captures.is_empty()));
                    }
                    StmtKind::Intrinsic { dst: Some(d), op: IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake | IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw, .. } => {
                        made.insert(at, Made::Load(d.local));
                    }
                    _ => {}
                }
            }
            if let Some(Terminator { kind: kind @ (TermKind::Call { dest, hidden, .. } | TermKind::CallClosure { dest, hidden, .. }), .. }) = &block.term {
                let callable = body.local(dest.local).is_some_and(|d| tcx.is_callable(d.ty));
                let direct = matches!(kind, TermKind::Call { .. });
                for o in [Obj::Res(bi as u32), Obj::Content(bi as u32)] {
                    made.insert(o, Made::Call { sink: hidden.get(1), callable: callable && matches!(o, Obj::Res(_)), direct });
                }
            }
        }
        Cx { body, tcx, stores, args, callees: callees_of(body), made }
    }

    /// What a closure call ending `block` may run: each known body with its captures, and `None` for something unseen.
    fn run_by(&self, block: BlockId) -> Vec<Option<(&'a BTreeSet<(Src, Dst)>, Vec<Option<Place>>)>> {
        let Some(held) = self.callees.get(&block) else { return Vec::new() };
        let known = held.known.iter().map(|(function, caps)| self.stores.get(function).map(|pairs| (pairs, caps.iter().map(|c| c.map(Place::local)).collect())));
        known.chain(held.unknown.then_some(None)).collect()
    }

    fn val(&self, f: &Facts, p: &Place) -> Set {
        if place_ty(self.body, self.tcx, p).is_some_and(|ty| !obliges(self.tcx, ty)) {
            return Set::new();
        }
        (0..fields(p)).fold(f.of(p.local), |s, _| f.step(&s))
    }

    /// The objects a store into `d` writes into (`d` has at least one field or index).
    fn targets(&self, f: &Facts, d: &Place) -> Set {
        (1..fields(d)).fold(f.of(d.local), |s, _| f.step(&s))
    }

    fn put(&self, f: &mut Facts, d: &Place, v: &Set) {
        if fields(d) == 0 {
            f.may(d.local, v);
        } else {
            for o in self.targets(f, d) {
                f.holds(o, v);
            }
        }
    }

    fn source(&self, f: &Facts, s: Src, caps: &[Option<Place>], args: &[Operand]) -> Set {
        match s {
            Src::Arg(i) => actual(i, caps, args).map(|p| self.val(f, p)).unwrap_or_default(),
            Src::Under(i) => actual(i, caps, args).map(|p| f.contents(&self.val(f, p))).unwrap_or_default(),
            Src::Fresh | Src::Local => Set::new(),
        }
    }

    /// The effects a callee's summary has on this body.
    fn apply(&self, f: &mut Facts, pairs: &BTreeSet<(Src, Dst)>, caps: &[Option<Place>], args: &[Operand], result: Option<(u32, Local)>) {
        for &(s, d) in pairs {
            let v = self.source(f, s, caps, args);
            let bit = match s {
                Src::Fresh => FRESH,
                Src::Local => LOCAL,
                _ => 0,
            };
            match d {
                Dst::Arg(j) | Dst::Under(j) => {
                    let Some(p) = actual(j, caps, args) else { continue };
                    let into = self.val(f, p);
                    let into = if matches!(d, Dst::Under(_)) { f.contents(&into) } else { into };
                    for o in into {
                        f.holds(o, &v);
                    }
                }
                Dst::Var(j) => {
                    if let Some(p) = actual(j, caps, args) {
                        f.may(p.local, &v);
                    }
                }
                Dst::Ret | Dst::InRet => {
                    let Some((b, dest)) = result else { continue };
                    let (res, content) = (Obj::Res(b), Obj::Content(b));
                    match (d, bit) {
                        (Dst::Ret, 0) => f.may(dest, &v),
                        (Dst::Ret, _) => f.flag(res, bit),
                        (_, 0) => f.holds(res, &v),
                        _ => {
                            f.holds(res, &Set::from([content]));
                            f.flag(content, bit);
                        }
                    }
                }
            }
        }
    }

    /// A call nothing is known about: any argument may be stored into any other or into the callee's environment, and the
    /// result may be or hold any of them.
    fn unknown(&self, f: &mut Facts, callee: Option<&Place>, args: &[Operand], result: Option<(u32, Local)>) {
        let values: Vec<Set> = args.iter().map(|a| a.place().map(|p| self.val(f, p)).unwrap_or_default()).collect();
        let environment = callee.map(|c| f.of(c.local)).unwrap_or_default();
        for (a, v) in values.iter().enumerate() {
            let others = values.iter().enumerate().filter(|(b, _)| *b != a).flat_map(|(_, s)| s.iter().copied());
            for o in others.chain(environment.iter().copied()).collect::<Vec<_>>() {
                f.holds(o, v);
            }
        }
        let Some((b, dest)) = result else { return };
        let mut all: Set = values.into_iter().flatten().collect();
        all.extend(f.contents(&environment));
        let (res, content) = (Obj::Res(b), Obj::Content(b));
        f.may(dest, &all);
        f.holds(res, &all);
        f.holds(res, &Set::from([content]));
        for o in [res, content] {
            f.flag(o, FRESH);
            f.flag(o, LOCAL);
        }
    }

    /// The least facts closed under every statement: flow-insensitive, only unions, so order does not matter.
    fn facts(&self) -> Facts {
        let body = self.body;
        let mut f = Facts::default();
        for (k, l) in self.args.iter().enumerate() {
            f.may(*l, &Set::from([Obj::Arg(k as u32)]));
        }
        loop {
            f.grew = false;
            for bi in order(body.blocks.len()) {
                let block = &body.blocks[bi];
                for si in order(block.stmts.len()) {
                    let s = &block.stmts[si];
                    let site = Set::from([Obj::Site(bi as u32, si as u32)]);
                    match &s.kind {
                        StmtKind::Alloc { dst, .. } if self.made.contains_key(&Obj::Site(bi as u32, si as u32)) => f.may(dst.local, &site),
                        StmtKind::Assign(d, Rvalue::Closure { function, captures, .. }) => {
                            f.may(d.local, &site);
                            let caps: Vec<Option<Place>> = captures.iter().map(|c| c.place().cloned()).collect();
                            for p in caps.iter().flatten() {
                                let v = self.val(&f, p);
                                Facts::add(&mut f.env, Obj::Site(bi as u32, si as u32), &v, &mut f.grew);
                            }
                            if let Some(pairs) = self.stores.get(function) {
                                self.apply(&mut f, pairs, &caps, &[], None);
                            }
                        }
                        StmtKind::Assign(d, Rvalue::Use(op) | Rvalue::Cast(op, _)) => {
                            if let Some(x) = op.place().filter(|x| retains(body, self.tcx, &s.kind, x)) {
                                let v = self.val(&f, x);
                                self.put(&mut f, d, &v);
                            }
                        }
                        StmtKind::Move { dst, src } | StmtKind::CopyInto { dst, src, .. } if retains(body, self.tcx, &s.kind, src) => {
                            let v = self.val(&f, src);
                            self.put(&mut f, dst, &v);
                        }
                        StmtKind::Borrow { dst, src, .. } => {
                            let v = self.val(&f, src);
                            self.put(&mut f, dst, &v);
                        }
                        StmtKind::Intrinsic { dst: Some(d), .. } if self.made.contains_key(&Obj::Site(bi as u32, si as u32)) => f.may(d.local, &site),
                        _ => {}
                    }
                }
                let Some(t) = &block.term else { continue };
                let b = bi as u32;
                let result = |dest: &Place| body.local(dest.local).is_some_and(|d| obliges(self.tcx, d.ty)).then_some((b, dest.local));
                match &t.kind {
                    TermKind::Match { arms, .. } => {
                        for (l, p) in arms.iter().flat_map(|a| &a.bindings) {
                            let v = self.val(&f, p);
                            f.may(*l, &v);
                        }
                    }
                    TermKind::Call { callee, args, dest, .. } => {
                        let result = result(dest);
                        if let Some((_, d)) = result {
                            f.may(d, &Set::from([Obj::Res(b)]));
                        }
                        match self.stores.get(callee) {
                            Some(pairs) => self.apply(&mut f, pairs, &[], args, result),
                            None => self.unknown(&mut f, None, args, result),
                        }
                    }
                    TermKind::CallClosure { callee, args, dest, .. } => {
                        let result = result(dest);
                        if let Some((_, d)) = result {
                            f.may(d, &Set::from([Obj::Res(b)]));
                        }
                        for run in self.run_by(BlockId(b)) {
                            match run {
                                Some((pairs, caps)) => self.apply(&mut f, pairs, &caps, args, result),
                                None => self.unknown(&mut f, callee.place(), args, result),
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !f.grew {
                return f;
            }
        }
    }

    /// Whether `o` has an allocation at all (a call's object has one only once the callee says it made it).
    fn placed(&self, f: &Facts, o: Obj) -> bool {
        match self.made.get(&o) {
            Some(Made::Alloc(_) | Made::Closure(..)) => true,
            Some(Made::Call { .. }) => f.flags.contains_key(&o),
            _ => false,
        }
    }

    fn in_sink(&self, f: &Facts, o: Obj, seen: &mut HashSet<Obj>) -> bool {
        let target = match self.made.get(&o) {
            Some(Made::Alloc(a) | Made::Closure(a, _)) => *a,
            Some(Made::Call { sink: Some(a), .. }) if f.flags.get(&o).is_some_and(|b| b & LOCAL == 0) => *a,
            _ => return false,
        };
        match target {
            ArenaTarget::ResultSink => true,
            ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l) => {
                let holders = f.of(*l);
                let mut any = false;
                for h in holders {
                    if matches!(h, Obj::Arg(_) | Obj::Under(_)) {
                        return false;
                    }
                    if self.placed(f, h) && seen.insert(h) {
                        if !self.in_sink(f, h, seen) {
                            return false;
                        }
                        any = true;
                    }
                }
                any
            }
            _ => false,
        }
    }

    fn summary(&self) -> BTreeSet<(Src, Dst)> {
        let f = self.facts();
        let mut out = BTreeSet::new();
        let none = HashSet::new();
        let param = |o: Obj| match o {
            Obj::Arg(i) => Some((Src::Arg(i), i)),
            Obj::Under(i) => Some((Src::Under(i), i)),
            _ => None,
        };
        let held = |from: &Set| -> Set { f.walk(&from.iter().flat_map(|o| f.holds.get(o).into_iter().flatten().copied()).collect(), false, &none) };
        for j in 0..self.args.len() as u32 {
            for (root, dst) in [(Obj::Arg(j), Dst::Arg(j)), (Obj::Under(j), Dst::Under(j))] {
                out.extend(held(&Set::from([root])).into_iter().filter_map(param).filter(|(_, i)| *i != j).map(|(s, _)| (s, dst)));
            }
            if self.body.env_modes.get(j as usize) == Some(&CaptureMode::ByAddress) {
                let variable = f.walk(&f.of(self.args[j as usize]), false, &none);
                out.extend(variable.into_iter().filter_map(param).filter(|(_, i)| *i != j).map(|(s, _)| (s, Dst::Var(j))));
            }
        }
        let returned = f.of(self.body.ret);
        for (objects, dst) in [(returned.clone(), Dst::Ret), (held(&returned), Dst::InRet)] {
            for o in objects {
                if let Some((s, _)) = param(o) {
                    out.insert((s, dst));
                } else if self.placed(&f, o) {
                    out.insert((Src::Fresh, dst));
                    if !self.in_sink(&f, o, &mut HashSet::new()) {
                        out.insert((Src::Local, dst));
                    }
                }
            }
        }
        out
    }
}

pub fn stores_of(bodies: &[&Body], tcx: &TyCtx) -> Stores {
    stores_counted(bodies, tcx).0
}

/// [`stores_of`] and how many body analyses it took. A body is looked at again only when a summary it reads has grown.
pub(crate) fn stores_counted(bodies: &[&Body], tcx: &TyCtx) -> (Stores, usize) {
    let mut out: Stores = bodies.iter().map(|b| (b.name.clone(), BTreeSet::new())).collect();
    let mut readers: HashMap<&str, BTreeSet<usize>> = HashMap::new();
    for (i, body) in bodies.iter().enumerate() {
        for block in &body.blocks {
            for s in &block.stmts {
                if let StmtKind::Assign(_, Rvalue::Closure { function, .. }) = &s.kind {
                    readers.entry(function).or_default().insert(i);
                }
            }
            if let Some(Terminator { kind: TermKind::Call { callee, .. }, .. }) = &block.term {
                readers.entry(callee).or_default().insert(i);
            }
        }
    }
    let mut queue: VecDeque<usize> = (0..bodies.len()).collect();
    let mut queued = vec![true; bodies.len()];
    let mut analyses = 0;
    while let Some(i) = queue.pop_front() {
        queued[i] = false;
        analyses += 1;
        let found = Cx::new(bodies[i], &out, tcx).summary();
        let mine = out.get_mut(&bodies[i].name).expect("every body is listed");
        let before = mine.len();
        mine.extend(found);
        if mine.len() != before {
            for &r in readers.get(bodies[i].name.as_str()).into_iter().flatten() {
                if !queued[r] {
                    queued[r] = true;
                    queue.push_back(r);
                }
            }
        }
    }
    (out, analyses)
}

type Closures = Vec<(String, Vec<Option<Local>>)>;

/// What a local may hold as a callable: closure literals it was bound to, and whether it may also hold something
/// unseen (a parameter, a call result, a field read). Unseen never means "no effects" (#420 review).
#[derive(Clone, PartialEq)]
struct Held {
    known: Closures,
    unknown: bool,
}

impl Held {
    fn unseen() -> Held {
        Held { known: Vec::new(), unknown: true }
    }
}

type Flow = HashMap<Local, Held>;

fn join_flow(into: &mut Flow, from: &Flow) -> bool {
    let mut changed = false;
    let keys: Vec<Local> = into.keys().chain(from.keys()).copied().collect();
    for l in keys {
        let mut m = into.get(&l).cloned().unwrap_or_else(Held::unseen);
        let b = from.get(&l).cloned().unwrap_or_else(Held::unseen);
        m.unknown |= b.unknown;
        for c in b.known {
            if !m.known.contains(&c) {
                m.known.push(c);
            }
        }
        if into.get(&l) != Some(&m) {
            into.insert(l, m);
            changed = true;
        }
    }
    changed
}

/// For each block ending in a `CallClosure`: what its callee may be there. Forward dataflow over the CFG: an assignment
/// replaces what a local held (strong update), paths join by union.
fn callees_of(body: &Body) -> HashMap<BlockId, Held> {
    let mut entry: HashMap<BlockId, Flow> = HashMap::from([(BlockId(0), Flow::new())]);
    let mut out = HashMap::new();
    let mut work = vec![BlockId(0)];
    while let Some(id) = work.pop() {
        let mut st = entry[&id].clone();
        let block = &body.blocks[id.0 as usize];
        for s in &block.stmts {
            let held = match &s.kind {
                StmtKind::Assign(d, Rvalue::Closure { function, captures, .. }) if d.is_bare() => {
                    Some((d.local, Held { known: vec![(function.clone(), captures.iter().map(|c| c.place().map(|p| p.local).filter(|_| c.place().is_some_and(|p| p.is_bare()))).collect())], unknown: false }))
                }
                StmtKind::Assign(d, Rvalue::Use(Operand::Copy(x) | Operand::Move(x))) | StmtKind::Borrow { dst: d, src: x, .. } | StmtKind::Move { dst: d, src: x } | StmtKind::CopyInto { dst: d, src: x, .. }
                    if d.is_bare() && x.is_bare() =>
                {
                    Some((d.local, st.get(&x.local).cloned().unwrap_or_else(Held::unseen)))
                }
                _ => None,
            };
            if let Some((l, h)) = held {
                st.insert(l, h);
                continue;
            }
            s.kind.walk(&mut |u| {
                if let Use::Def(p) = u {
                    if p.is_bare() {
                        st.insert(p.local, Held::unseen());
                    }
                }
            });
        }
        if let Some(t) = &block.term {
            if let TermKind::CallClosure { callee, .. } = &t.kind {
                out.insert(id, callee.place().filter(|p| p.is_bare()).and_then(|p| st.get(&p.local).cloned()).unwrap_or_else(Held::unseen));
            }
            t.kind.walk(&mut |u| match u {
                Use::Def(p) if p.is_bare() => {
                    st.insert(p.local, Held::unseen());
                }
                Use::Local(l) => {
                    st.insert(l, Held::unseen());
                }
                _ => {}
            });
            for next in t.kind.successors() {
                let changed = match entry.get_mut(&next) {
                    Some(e) => join_flow(e, &st),
                    None => {
                        entry.insert(next, st.clone());
                        true
                    }
                };
                if changed {
                    work.push(next);
                }
            }
        }
    }
    out
}

fn in_loop(body: &Body, stack: &[RegionId]) -> bool {
    stack.iter().any(|r| matches!(body.regions[r.0 as usize].site, RegionSite::For | RegionSite::While))
}

/// Where region `r` is among the open ones, counted from 1; 0 if it is not open.
fn depth_of(stack: &[RegionId], r: RegionId) -> usize {
    stack.iter().position(|x| *x == r).map_or(0, |i| i + 1)
}

/// Depths an object's arena may have: (0 = outlives every region, whether a loop frees it).
type Depths = BTreeSet<(usize, bool)>;

struct Judge<'c, 'a> {
    cx: &'c Cx<'a>,
    f: Facts,
    /// The open regions where each object is made.
    at: HashMap<Obj, Vec<RegionId>>,
    /// The depths of what a local is known to have been allocated as: the rule from before #578, kept for callables
    /// (the lifetime of their environments is #589) and for what a callback nothing is known about is handed.
    alloc: HashMap<Local, Depths>,
}

impl Judge<'_, '_> {
    fn declared(&self, l: Local, stack: &[RegionId]) -> usize {
        let d = &self.cx.body.locals[l.0 as usize];
        if d.kind == LocalKind::Arg {
            0
        } else {
            depth_of(stack, d.region)
        }
    }

    /// The depths of `o` as a value stored (`owner` false), or as the object stored into.
    fn depths(&self, o: Obj, owner: bool, seen: &mut HashSet<Obj>, out: &mut Depths) {
        if matches!(o, Obj::Arg(_) | Obj::Under(_)) {
            out.insert((0, false));
            return;
        }
        let (Some(made), Some(stack)) = (self.cx.made.get(&o), self.at.get(&o)) else { return };
        if !seen.insert(o) {
            return;
        }
        let in_loop = in_loop(self.cx.body, stack);
        match made {
            Made::Alloc(a) => self.target(a, stack, in_loop, owner, seen, out),
            // A captureless closure's environment is a constant (codegen/llvm/lower.rs): it outlives every region.
            Made::Closure(a, captures) => match a {
                _ if !captures => {}
                // #565: the home of a captured variable is judged here as the region of its local.
                ArenaTarget::Home(h) => {
                    out.insert((self.declared(*h, stack), in_loop));
                }
                _ => self.target(a, stack, in_loop, owner, seen, out),
            },
            Made::Load(d) => {
                out.insert((if owner { 0 } else { self.declared(*d, stack) }, in_loop));
            }
            Made::Call { sink, callable, .. } => {
                let flags = self.f.flags.get(&o).copied().unwrap_or(0);
                if flags & FRESH != 0 {
                    match sink {
                        // The sink is where it is put, not how long the variable that names it lives.
                        Some(ArenaTarget::ResultSink) if owner => {
                            out.insert((stack.len(), in_loop));
                        }
                        Some(a) => self.target(a, stack, in_loop, owner, seen, out),
                        None => {
                            out.insert((stack.len(), in_loop));
                        }
                    }
                }
                // A callable returned by a call owns its environment from the region it lands in.
                if flags & LOCAL != 0 || *callable {
                    out.insert((stack.len(), in_loop));
                }
            }
        }
    }

    fn target(&self, a: &ArenaTarget, stack: &[RegionId], in_loop: bool, owner: bool, seen: &mut HashSet<Obj>, out: &mut Depths) {
        let depth = match a {
            ArenaTarget::Current => stack.len(),
            ArenaTarget::Region(r) => depth_of(stack, *r),
            ArenaTarget::ObjectArena(l) => {
                let mut of_object = Depths::new();
                for o in self.f.of(*l) {
                    self.depths(o, owner, &mut seen.clone(), &mut of_object);
                }
                if !of_object.is_empty() {
                    out.extend(of_object);
                    return;
                }
                if owner { 0 } else { self.declared(*l, stack) }
            }
            ArenaTarget::Home(l) => {
                let in_sink = self.f.of(*l).iter().any(|o| matches!(self.cx.made.get(o), Some(Made::Alloc(ArenaTarget::ResultSink))));
                if in_sink {
                    0
                } else {
                    self.declared(*l, stack)
                }
            }
            _ => 0,
        };
        out.insert((depth, in_loop));
    }

    fn of(&self, objects: &Set, owner: bool) -> Depths {
        let mut out = Depths::new();
        for o in objects {
            self.depths(*o, owner, &mut HashSet::new(), &mut out);
        }
        out
    }

    /// The object `block` allocates for `l`.
    fn at_site(&self, id: BlockId, block: &Block, l: Local) -> Obj {
        let si = block.stmts.iter().position(|s| matches!(&s.kind, StmtKind::Alloc { dst, .. } if dst.local == l)).unwrap_or(0);
        Obj::Site(id.0, si as u32)
    }

    /// The loop flag of the violation, if `value` or anything it holds dies before one of `owners`. A closure that is
    /// only held does not count: how long its environment lives is #589.
    fn outlived(&self, owners: &Depths, value: &Set, skip: &HashSet<Obj>) -> Option<bool> {
        let mut reached = self.f.walk(value, false, skip);
        reached.retain(|o| value.contains(o) || !matches!(self.cx.made.get(o), Some(Made::Closure(..) | Made::Call { callable: true, .. })));
        violation(owners, &self.of(&reached, false))
    }

    /// The rule from before #578: both locals are known to hold something allocated here.
    fn known(&self, dst: Local, src: Local) -> Option<bool> {
        violation(self.alloc.get(&dst)?, self.alloc.get(&src)?)
    }

    /// The pairs of a callee that write into the caller's objects, judged like direct stores. `want` filters them.
    #[allow(clippy::too_many_arguments)]
    fn pairs(&self, pairs: &BTreeSet<(Src, Dst)>, caps: &[Option<Place>], args: &[Operand], stack: &[RegionId], want: impl Fn(u32, u32) -> bool, out: &mut Vec<(Local, bool)>) {
        for &(s, d) in pairs {
            let (Src::Arg(i) | Src::Under(i)) = s else { continue };
            let (Dst::Arg(j) | Dst::Under(j) | Dst::Var(j)) = d else { continue };
            let (Some(src), Some(dst)) = (actual(i, caps, args), actual(j, caps, args)) else { continue };
            if !want(i, j) {
                continue;
            }
            if place_ty(self.cx.body, self.cx.tcx, src).is_some_and(|ty| self.cx.tcx.is_callable(ty)) {
                if let (false, Some(in_loop)) = (matches!(d, Dst::Var(_)), self.known(dst.local, src.local)) {
                    out.push((src.local, in_loop));
                }
                continue;
            }
            let owners = match d {
                Dst::Var(_) => Depths::from([(self.declared(dst.local, stack), false)]),
                Dst::Under(_) => {
                    let mut into = self.cx.val(&self.f, dst);
                    into.extend(self.f.contents(&into));
                    self.of(&into, true)
                }
                _ => self.of(&self.cx.val(&self.f, dst), true),
            };
            if let Some(in_loop) = self.outlived(&owners, &self.cx.source(&self.f, s, caps, args), &HashSet::new()) {
                out.push((src.local, in_loop));
            }
        }
    }

    /// Any argument of a call nothing is known about into any other, or into the callee's environment. The environment,
    /// and a destination that is a parameter, are judged as before #578 (only what was allocated here is an owner), so a
    /// local object can be handed to a callback. A callback that keeps it is #589's.
    fn unknown(&self, callee: Option<&Place>, args: &[Operand], out: &mut Vec<(Local, bool)>) {
        let places: Vec<&Place> = args.iter().filter_map(Operand::place).filter(|p| carrying(self.cx.body, self.cx.tcx, p)).collect();
        for (n, src) in places.iter().enumerate() {
            let value = self.cx.val(&self.f, src);
            for (_, dst) in places.iter().copied().enumerate().filter(|(m, _)| *m != n) {
                let into = self.cx.val(&self.f, dst);
                // A parameter: something of an argument is among what it may be, and nothing this body allocated.
                let parameter = into.iter().any(|o| matches!(o, Obj::Arg(_) | Obj::Under(_))) && into.iter().all(|o| matches!(o, Obj::Arg(_) | Obj::Under(_) | Obj::Res(_)));
                let found = if parameter { self.known(dst.local, src.local) } else { self.outlived(&self.of(&into, true), &value, &HashSet::new()) };
                if let Some(in_loop) = found {
                    out.push((src.local, in_loop));
                }
            }
            if let Some(in_loop) = callee.and_then(|c| self.known(c.local, src.local)) {
                out.push((src.local, in_loop));
            }
        }
    }
}

/// Whether a place can hold a handle. A type that cannot be resolved is assumed to (never silently dropped).
fn carrying(body: &Body, tcx: &TyCtx, p: &Place) -> bool {
    place_ty(body, tcx, p).is_none_or(|ty| carries(tcx, ty))
}

/// `(span of the storing statement, message)` in the wording of `escape.rs`.
pub fn check(body: &Body, stores: &Stores, tcx: &TyCtx) -> Vec<(Span, String)> {
    let mut found = Vec::new();
    // shortcut: one visit per block and one depth per local (no join of paths), enough for the corpus; redo as dataflow when #243 moves the remaining rules.
    // depth of the arena a local's object was allocated in (0 = outlives every region) and whether that is a loop.
    let mut alloc: HashMap<Local, BTreeSet<(usize, bool)>> = HashMap::new();
    // the source name a temporary carries, for the message of a store through a call.
    let mut named: HashMap<Local, String> = HashMap::new();
    let stored_msg = |name: &str, in_loop: bool| {
        if in_loop {
            format!("`{name}` is declared inside a loop, so it is freed on every iteration; {LOOP_HINT}")
        } else {
            format!("`{name}` is freed before the value that stores it, but that value would still point at it; build it directly in the constructor, or declare it at the top level of the function")
        }
    };
    let cx = Cx::new(body, stores, tcx);
    let mut judge = Judge { f: cx.facts(), cx: &cx, at: HashMap::new(), alloc: HashMap::new() };
    // Each statement and terminator once, with the regions open there.
    let mut order: Vec<(BlockId, usize, Vec<RegionId>)> = Vec::new();
    // A DFS visits a join before the other branch assigned its alternative: repeat until the may-maps stop growing.
    loop {
        let before = (alloc.values().map(BTreeSet::len).sum::<usize>(), named.len());
        let mut seen = HashSet::new();
        let mut work = vec![(BlockId(0), Vec::<RegionId>::new())];
        while let Some((id, mut stack)) = work.pop() {
            if !seen.insert(id) {
                continue;
            }
            let block = &body.blocks[id.0 as usize];
            for (si, s) in block.stmts.iter().enumerate() {
                match &s.kind {
                    StmtKind::RegionEnter(r) => stack.push(*r),
                    StmtKind::RegionExit(r) => stack.retain(|x| x != r),
                    StmtKind::Alloc { dst, kind: AllocKind::Object { .. } | AllocKind::EnumSlot { .. }, arena } if dst.is_bare() => {
                        let depth = match arena {
                            ArenaTarget::Current => stack.len(),
                            ArenaTarget::Region(r) => depth_of(&stack, *r),
                            _ => 0,
                        };
                        let in_loop = in_loop(body, &stack);
                        alloc.entry(dst.local).or_default().insert((depth, in_loop));
                    }
                    StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) | StmtKind::Move { dst, src } | StmtKind::CopyInto { dst, src, .. } if dst.is_bare() && src.is_bare() && retains(body, tcx, &s.kind, src) => {
                        if dst.local == body.ret {
                            // `return a` of an object declared in a loop body: freed on every iteration.
                            if let (true, Some(name)) = (alloc.get(&src.local).is_some_and(|a| a.iter().any(|(_, l)| *l)), body.local(src.local).and_then(|l| l.name.clone())) {
                                found.push((s.span, format!("`{name}` is declared inside a loop, so it is freed on every iteration; {LOOP_HINT}")));
                            }
                        } else {
                            // `val n = <temp>` keeps the allocation's depth.
                            if let Some(a) = alloc.get(&src.local).cloned() {
                                alloc.entry(dst.local).or_default().extend(a);
                            }
                            if let Some(n) = body.local(src.local).and_then(|l| l.name.clone()).or_else(|| named.get(&src.local).cloned()) {
                                named.insert(dst.local, n);
                            }
                        }
                    }
                    StmtKind::Assign(dst, Rvalue::Closure { captures, arena, .. }) => {
                        if dst.is_bare() && !captures.is_empty() {
                            let at = |r: &RegionId| depth_of(&stack, *r);
                            let depth = match arena {
                                ArenaTarget::Current => stack.len(),
                                ArenaTarget::Region(r) => at(r),
                                ArenaTarget::Home(h) => at(&body.locals[h.0 as usize].region),
                                _ => 0,
                            };
                            let in_loop = in_loop(body, &stack);
                            alloc.entry(dst.local).or_default().insert((depth, in_loop));
                        }
                    }
                    // `&rw h` is the object `h` itself.
                    StmtKind::Borrow { dst, src, .. } if dst.is_bare() && src.is_bare() => {
                        if let Some(a) = alloc.get(&src.local).cloned() {
                            alloc.entry(dst.local).or_default().extend(a);
                        }
                    }
                    _ => {}
                }
                if judge.at.insert(Obj::Site(id.0, si as u32), stack.clone()).is_none() {
                    order.push((id, si, stack.clone()));
                }
            }
            if let Some(t) = &block.term {
                if judge.at.insert(Obj::Res(id.0), stack.clone()).is_none() {
                    judge.at.insert(Obj::Content(id.0), stack.clone());
                    order.push((id, block.stmts.len(), stack.clone()));
                }
                // A callable returned by a call owns its environment from the region it lands in.
                if let TermKind::Call { dest, .. } | TermKind::CallClosure { dest, .. } = &t.kind {
                    if dest.is_bare() && body.local(dest.local).is_some_and(|d| tcx.is_callable(d.ty)) {
                        let in_loop = in_loop(body, &stack);
                        alloc.entry(dest.local).or_default().insert((stack.len(), in_loop));
                    }
                }
                for next in t.kind.successors() {
                    work.push((next, stack.clone()));
                }
            }
        }
        if before == (alloc.values().map(BTreeSet::len).sum::<usize>(), named.len()) {
            break;
        }
    }
    // Stores are judged once, on the settled facts.
    judge.alloc = alloc;
    let name_of = |l: Local| {
        body.local(l).and_then(|d| d.name.clone()).or_else(|| named.get(&l).cloned()).unwrap_or_else(|| body.local(l).map_or_else(String::new, |d| tcx.display(d.ty).to_string()))
    };
    let copies: HashSet<Local> = body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| if let StmtKind::CopyInto { dst, .. } = &s.kind { Some(dst.local) } else { None }).collect();
    // What is returned, or assigned to a variable: a `var` or a capture by address may outlive the region it is made in.
    let mut left: Set = judge.f.of(body.ret);
    for (i, d) in body.locals.iter().enumerate() {
        let by_address = cx.args.iter().position(|a| a.0 as usize == i).is_some_and(|k| body.env_modes.get(k) == Some(&CaptureMode::ByAddress));
        if d.kind == LocalKind::Var || by_address {
            left.extend(judge.f.of(Local(i as u32)));
        }
    }
    let returned = judge.f.walk(&left, false, &HashSet::new());
    for (id, si, stack) in order {
        let block = &body.blocks[id.0 as usize];
        let mut bad: Vec<(Local, bool)> = Vec::new();
        let mut span = None;
        if let Some(s) = block.stmts.get(si) {
            span = Some(s.span);
            match &s.kind {
                StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) | StmtKind::Move { dst, src } | StmtKind::CopyInto { dst, src, .. } if fields(dst) > 0 && retains(body, tcx, &s.kind, src) => {
                    // The environment of a callable is #589's: a direct store of one is judged as before #578, by what is
                    // known to have been allocated for the two locals.
                    if place_ty(body, tcx, src).is_some_and(|ty| tcx.is_callable(ty)) {
                        if let (true, Some(in_loop), Some(name)) = (src.is_bare(), judge.known(dst.local, src.local), body.local(src.local).and_then(|l| l.name.clone())) {
                            found.push((s.span, stored_msg(&name, in_loop)));
                        }
                        continue;
                    }
                    let mut into = judge.f.of(dst.local);
                    into.extend(cx.targets(&judge.f, dst));
                    // A constructor written right into `return`: what a call put into its result and this body returns
                    // is kept alive by the planner (`via_call`, mir/plan.rs). Only there.
                    let skip = if returned_construct(body, block, dst.local) {
                        cx.made.iter().filter(|(_, m)| matches!(m, Made::Call { direct: true, .. })).map(|(o, _)| *o).collect()
                    } else {
                        HashSet::new()
                    };
                    let mut value = cx.val(&judge.f, src);
                    // A copy the builder made (`CopyInto` has its own storage) is judged by what it holds, not by the slot
                    // it was copied from.
                    let temporary = src.is_bare() && body.local(src.local).is_some_and(|d| d.name.is_none() && copies.contains(&src.local));
                    if temporary {
                        value = value.iter().flat_map(|o| judge.f.holds.get(o).into_iter().flatten().copied()).collect();
                    }
                    // Initialising a new object that is not returned stores nothing into anything older: what it holds is
                    // judged where the object itself is stored.
                    let initialises = block.stmts[..si].iter().any(|a| matches!(&a.kind, StmtKind::Alloc { dst: d, .. } if d.local == dst.local));
                    if initialises && !returned.contains(&judge.at_site(id, block, dst.local)) {
                        if let (true, Some(in_loop), Some(name)) = (src.is_bare(), judge.known(dst.local, src.local), body.local(src.local).and_then(|l| l.name.clone())) {
                            found.push((s.span, stored_msg(&name, in_loop)));
                        }
                    } else if let Some(in_loop) = judge.outlived(&judge.of(&into, true), &value, &skip) {
                        bad.push((src.local, in_loop));
                    }
                }
                StmtKind::Assign(_, Rvalue::Closure { function, captures, .. }) => {
                    // A closure literal has no span of its own: point at the next statement that has one.
                    span = std::iter::once(s.span).chain(block.stmts[si + 1..].iter().map(|n| n.span)).chain(block.term.iter().map(|t| t.span)).find(|sp| sp.start != sp.end).or(Some(s.span));
                    let caps: Vec<Option<Place>> = captures.iter().map(|c| c.place().cloned()).collect();
                    if let Some(pairs) = stores.get(function) {
                        judge.pairs(pairs, &caps, &[], &stack, |_, _| true, &mut bad);
                    }
                }
                _ => {}
            }
        } else if let Some(t) = &block.term {
            span = Some(t.span);
            match &t.kind {
                TermKind::Call { callee, args, .. } => match stores.get(callee) {
                    Some(pairs) => judge.pairs(pairs, &[], args, &stack, |_, _| true, &mut bad),
                    None => judge.unknown(None, args, &mut bad),
                },
                TermKind::CallClosure { callee, args, .. } => {
                    for run in cx.run_by(id) {
                        match run {
                            // Two captures: judged where the closure was made.
                            Some((pairs, caps)) => {
                                let n = caps.len() as u32;
                                judge.pairs(pairs, &caps, args, &stack, |i, j| i >= n || j >= n, &mut bad);
                            }
                            None => judge.unknown(callee.place(), args, &mut bad),
                        }
                    }
                }
                _ => {}
            }
        }
        for (l, in_loop) in bad {
            // As before #578, a callable nobody named is not reported: a pair of its environment is #589's.
            let nameless = body.local(l).is_some_and(|d| d.name.is_none() && tcx.is_callable(d.ty)) && !named.contains_key(&l) && block.stmts.get(si).is_none();
            if let Some(span) = span.filter(|_| !nameless) {
                found.push((span, stored_msg(&name_of(l), in_loop)));
            }
        }
    }
    let mut once = HashSet::new();
    found.retain(|(sp, m)| once.insert((sp.start, sp.end, m.clone())));
    found
}

/// Whether `l` is an object built in the result sink that this very block returns.
fn returned_construct(body: &Body, block: &Block, l: Local) -> bool {
    block.stmts.iter().any(|s| matches!(&s.kind, StmtKind::Alloc { dst, arena: ArenaTarget::ResultSink, .. } if dst.is_bare() && dst.local == l))
        && block.stmts.iter().any(|s| matches!(&s.kind, StmtKind::Assign(d, Rvalue::Use(Operand::Copy(x) | Operand::Move(x))) if d.is_bare() && d.local == body.ret && x.is_bare() && x.local == l))
}

/// Whether some possible value is declared in a region that closes before some possible owner's; the value's loop flag.
fn violation(owners: &BTreeSet<(usize, bool)>, values: &BTreeSet<(usize, bool)>) -> Option<bool> {
    values.iter().filter(|(v, _)| owners.iter().any(|(o, _)| v > o)).map(|(_, l)| *l).max()
}

const LOOP_HINT: &str = "declare it before the loop and return it from inside, or build the returned value outside the loop";

#[cfg(test)]
mod tests {
    use super::*;

    fn bodies(source: &str) -> (Vec<Body>, TyCtx) {
        let result = crate::frontend::check_with(source, false);
        let mut tcx = result.tcx.clone();
        let mono = crate::mono::specialise_for_analysis(&result.hir.expect("checks"), &mut tcx, &result.report.expect("report")).expect("specialises");
        let built = crate::mir::build::build_function_results_neutral(&mono, &tcx).expect("builds");
        (built.into_iter().map(|b| b.expect("every body builds")).collect(), tcx)
    }

    /// `n` functions, each handing its argument to the next; the last one wraps it.
    fn chain(n: usize) -> String {
        let mut s = String::from("class Node { id: i32 }\nclass Inner { n: Node }\n");
        for i in 0..n {
            s += &format!("fun f{i}(n: Node): Inner {{ return f{}(move n) }}\n", i + 1);
        }
        s + &format!("fun f{n}(n: Node): Inner {{ return Inner(move n) }}\nfun main(): i32 {{ val x = f0(Node(1))\n return x.n.id }}\n")
    }

    #[test]
    fn a_body_without_a_summary_has_every_effect() {
        let (all, tcx) = bodies(&chain(1));
        let without: Vec<&Body> = all.iter().filter(|b| b.name != "f1").collect();
        let found = stores_of(&without, &tcx);
        for effect in [(Src::Arg(0), Dst::Ret), (Src::Arg(0), Dst::InRet), (Src::Local, Dst::Ret)] {
            assert!(found["f0"].contains(&effect), "{effect:?}: {:?}", found["f0"]);
        }
    }

    #[test]
    fn the_order_of_statements_does_not_matter() {
        let (all, tcx) = bodies(
            "class Node { id: i32 }\nclass Inner { n: Node }\nclass Holder { b: Inner }\nfun put(h: &rw Holder, n: Node) { var t = Holder(Inner(Node(0)))\n val i = t.b\n i.n = move n\n h.b = t.b }\nfun main(): i32 { var h = Holder(Inner(Node(0)))\n put(&rw h, Node(1))\n return h.b.n.id }\n",
        );
        let stores = stores_of(&all.iter().collect::<Vec<_>>(), &tcx);
        for body in &all {
            let cx = Cx::new(body, &stores, &tcx);
            let facts = |backwards: bool| {
                BACKWARDS.with(|b| b.set(backwards));
                let f = cx.facts();
                BACKWARDS.with(|b| b.set(false));
                (f.may, f.holds, f.env, f.flags)
            };
            assert_eq!(facts(false), facts(true), "{}", body.name);
        }
    }

    /// `n` functions that all hand their argument to one leaf.
    fn fan(n: usize) -> String {
        let mut s = String::from("class Node { id: i32 }\nclass Inner { n: Node }\nfun leaf(n: Node): Inner { return Inner(move n) }\n");
        let mut main = String::from("fun main(): i32 {\n var r = 0\n");
        for i in 0..n {
            s += &format!("fun f{i}(n: Node): Inner {{ return leaf(move n) }}\n");
            main += &format!(" val x{i} = f{i}(Node(1))\n r = r + x{i}.n.id\n");
        }
        s + &main + " return r }\n"
    }

    /// `n` functions in one cycle.
    fn ring(n: usize) -> String {
        let mut s = String::from("class Node { id: i32 }\nclass Inner { n: Node }\n");
        for i in 0..n {
            s += &format!("fun f{i}(n: Node, k: i32): Inner {{ if (k == 0) {{ return Inner(move n) }}\n return f{}(move n, k - 1) }}\n", (i + 1) % n);
        }
        s + "fun main(): i32 { val x = f0(Node(1), 3)\n return x.n.id }\n"
    }

    /// Analyses and edge steps, with callers looked at before what they call.
    fn cost(source: &str) -> (usize, usize, usize) {
        let (all, tcx) = bodies(source);
        let mut order: Vec<&Body> = all.iter().collect();
        order.sort_by_key(|b| b.name.trim_start_matches('f').parse::<usize>().unwrap_or(usize::MAX));
        STEPS.with(|s| s.set(0));
        let (found, analyses) = stores_counted(&order, &tcx);
        let steps = STEPS.with(std::cell::Cell::get);
        assert!(found["f0"].contains(&(Src::Arg(0), Dst::InRet)), "{:?}", found["f0"]);
        order.reverse();
        assert_eq!(stores_of(&order, &tcx), found);
        (analyses, steps, order.len())
    }

    #[test]
    fn the_order_of_bodies_does_not_matter_and_the_cost_grows_linearly() {
        for shape in [chain, fan, ring] {
            let (small, big) = (cost(&shape(100)), cost(&shape(200)));
            assert!(big.0 <= 3 * big.2, "{} analyses of {} bodies", big.0, big.2);
            assert!(big.0 * 10 <= small.0 * 22 && big.1 * 10 <= small.1 * 22, "{small:?} -> {big:?}");
        }
    }
}
