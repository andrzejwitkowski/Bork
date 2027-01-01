//! Object-lifetime rules on MIR (RFC 0006 M4a, #217): a handle to an object allocated in an inner region that is
//! stored into an object that outlives that region. Run by `check` on the MIR `bork build` lowers.
//!
//! Not here, and staying in `escape.rs`: `return_via_var`, an alias returned, and the rest of "returning a value whose
//! bytes live in an inner region". MIR sees those objects allocated in the result sink, which is correct for the
//! lifetime, so rejecting them is a language rule, not a lifetime fact.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use super::body::*;
use super::event::{Call, Callee, Event, Slot, Src as ValueAt, WriteKind};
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
    /// The callable argument may outlive the call, or be called with an object this body made. Absent from a listed
    /// body's settled summary only if neither happens.
    Kept,
}

/// For each body (by name) what it does with what it is given, directly or through its calls. The only escape contract of
/// a function; transitional (#575 takes it over). A name that is missing means every effect, never none.
pub type Stores = HashMap<String, BTreeSet<(Src, Dst)>>;

/// How a statement hands a value on.
#[derive(Clone, Copy, PartialEq, Debug)]
enum How {
    /// An `Assign` of a `Copy` or `Move` operand.
    Use,
    /// The `Move` statement.
    Move,
    /// An `Assign` of a `Reborrow`, or a `Cast`.
    Reread,
    Borrow,
    CopyInto,
}

impl How {
    /// Whether a store into a field or variable is judged by this.
    fn stores(self) -> bool {
        matches!(self, How::Use | How::Move | How::CopyInto)
    }
}

/// What a statement does that this pass follows, as its events say.
#[derive(Clone, Copy, Debug)]
enum Does<'a> {
    /// The value in `from` goes to `to`.
    Hands { to: &'a Place, from: &'a Place, how: How },
    Closes { to: &'a Place, function: &'a str, captures: &'a [Operand], arena: &'a ArenaTarget },
    Allocates { to: &'a Place, kind: &'a AllocKind, arena: &'a ArenaTarget },
    /// A slot of a buffer is read into `to`.
    Loads { to: &'a Place },
}

fn does(s: &StmtKind) -> Option<Does<'_>> {
    let mut found = None;
    s.events(&mut |e| {
        let Event::Write { to: Slot::Place(to), from, kind } = e else { return };
        let reborrow = matches!(from, Some(ValueAt::Op(Operand::Reborrow(_))));
        let place = from.and_then(ValueAt::place);
        let hands = |how| place.map(|from| Does::Hands { to, from, how });
        let did = match kind {
            WriteKind::Assign => hands(if reborrow { How::Reread } else { How::Use }),
            WriteKind::Cast => hands(How::Reread),
            WriteKind::Move => hands(How::Move),
            WriteKind::Borrow { .. } => hands(How::Borrow),
            WriteKind::CopyInto => hands(How::CopyInto),
            WriteKind::Env { function, captures, arena } => Some(Does::Closes { to, function, captures, arena }),
            WriteKind::Alloc { kind, arena } => Some(Does::Allocates { to, kind, arena }),
            // The result of an intrinsic is followed when it is read out of a slot.
            WriteKind::Intrinsic(_) => matches!(from, Some(ValueAt::Cell(_))).then_some(Does::Loads { to }),
            // A handle is no object: what references lead to is the lease pass's question. Nothing lowers `Promote`.
            WriteKind::Zero
            | WriteKind::Rvalue
            | WriteKind::Slice
            | WriteKind::Promote
            | WriteKind::Bind
            | WriteKind::Create
            | WriteKind::Clone
            | WriteKind::MoveOut
            | WriteKind::Rehome
            | WriteKind::Store
            | WriteKind::Computed
            | WriteKind::Observed
            | WriteKind::CallResult => None,
        };
        found = did.or(found);
    });
    found
}

/// Whether handing `src` on as `how` leaves the destination holding something of the source's lifetime. `CopyInto` makes new storage
/// (arrays, `Vec`s, text, enum slots): the copy keeps only the handles its *elements* hold, never the source's own storage.
fn retains(body: &Body, tcx: &TyCtx, how: How, src: &Place) -> bool {
    // A borrow is the object itself.
    if how == How::Borrow {
        return true;
    }
    let Some(ty) = place_ty(body, tcx, src) else { return true };
    if how != How::CopyInto {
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
/// A closure body a call may run, with its captures; `None` for something unseen.
type Run<'a> = Option<(&'a BTreeSet<(Src, Dst)>, Vec<Option<Place>>)>;
/// What an object holds, one link at a time.
type Edges = HashSet<(Obj, Obj)>;

#[cfg(test)]
thread_local! {
    /// Objects and edges visited by [`Facts::walk`] and [`Judge::of`], for the scaling tests.
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Makes [`Cx::facts`] read the statements backwards, for the order test.
    static BACKWARDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Calls to [`copied_payload_sites`], statements inspected, and cross-block watch ops, for the scaling tests.
    static PAYLOAD_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PAYLOAD_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PAYLOAD_WATCH_OPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn step_counted() {
    #[cfg(test)]
    STEPS.with(|s| s.set(s.get() + 1));
}

const FRESH: u8 = 1;
const LOCAL: u8 = 2;

/// Where an object may have been allocated.
enum Made<'a> {
    Alloc(&'a ArenaTarget),
    Closure(&'a ArenaTarget, bool),
    /// A closure read from a buffer: no depth is known (its environment is #573's).
    Load(Local),
    /// `sink` is `hidden[1]`: the builder pushes the caller parent first and the result sink only if there is one.
    Call { sink: Option<&'a ArenaTarget>, callable: bool },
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

    /// `from` and everything it holds. `env` also goes into closure environments; the links in `skip` are not followed.
    fn walk(&self, from: &Set, env: bool, skip: &Edges) -> Set {
        let mut seen = from.clone();
        let mut work: Vec<Obj> = from.iter().copied().collect();
        while let Some(o) = work.pop() {
            step_counted();
            let held = self.holds.get(&o).into_iter().flatten().filter(|n| !skip.contains(&(o, **n)));
            for n in held.chain(self.env.get(&o).into_iter().flatten().filter(|_| env)) {
                step_counted();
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
        self.walk(&inside, true, &Edges::new())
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
    /// `ObjectArena` closure sites provably copied (with copy glue) via an enum/`T?` `CopyInto` into the same owner arena.
    copied_payload: HashSet<(u32, u32)>,
}

impl<'a> Cx<'a> {
    fn new(body: &'a Body, stores: &'a Stores, tcx: &'a TyCtx) -> Cx<'a> {
        let args = body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).map(|(i, _)| Local(i as u32)).collect();
        let mut made = HashMap::new();
        let mut oa_blocks = Vec::new();
        for (bi, block) in body.blocks.iter().enumerate() {
            let mut has_oa = false;
            for (si, s) in block.stmts.iter().enumerate() {
                let at = Obj::Site(bi as u32, si as u32);
                match does(&s.kind) {
                    Some(Does::Allocates { to, kind: AllocKind::Object { .. } | AllocKind::EnumSlot { .. }, arena }) if to.is_bare() => {
                        made.insert(at, Made::Alloc(arena));
                    }
                    Some(Does::Closes { captures, arena, .. }) => {
                        has_oa |= matches!(arena, ArenaTarget::ObjectArena(_));
                        made.insert(at, Made::Closure(arena, !captures.is_empty()));
                    }
                    Some(Does::Loads { to }) => {
                        made.insert(at, Made::Load(to.local));
                    }
                    _ => {}
                }
            }
            if has_oa {
                oa_blocks.push(bi);
            }
            if let Some(Call { dest, hidden, .. }) = block.term.as_ref().and_then(|t| t.kind.invocation()) {
                let callable = body.local(dest.local).is_some_and(|d| tcx.is_callable(d.ty));
                for o in [Obj::Res(bi as u32), Obj::Content(bi as u32)] {
                    made.insert(o, Made::Call { sink: hidden.get(1), callable: callable && matches!(o, Obj::Res(_)) });
                }
            }
        }
        let copied_payload = if oa_blocks.is_empty() { HashSet::new() } else { copied_payload_sites(body, tcx, &oa_blocks) };
        Cx { body, tcx, stores, args, callees: callees_of(body), made, copied_payload }
    }

    /// What the argument `p` holds that a callee may write into: nothing through a read-only borrow. Not closure
    /// environments (#573). The links in `skip` are not followed.
    fn below(&self, f: &Facts, p: &Place, skip: &Edges) -> Set {
        if place_ty(self.body, self.tcx, p).is_some_and(|ty| self.tcx.is_ref(ty) && !self.tcx.is_rw_ref(ty)) {
            return Set::new();
        }
        let mut held = f.walk(&f.step(&self.val(f, p)), false, skip);
        held.retain(|o| !matches!(self.made.get(o), Some(Made::Closure(..))));
        held
    }

    /// The links `via_call` covers: for each result of a direct call that `value` is, what the callee put into it, which
    /// is what it made and what it was passed. A store this body makes into the result is not covered.
    fn via_call(&self, f: &Facts, value: &Set) -> Edges {
        let mut covered = Edges::new();
        for &result in value {
            let Obj::Res(b) = result else { continue };
            let Some(Call { callee: Callee::Named(_), args, .. }) = self.body.blocks[b as usize].term.as_ref().and_then(|t| t.kind.invocation()) else { continue };
            let passed: Set = args.iter().filter_map(Operand::place).flat_map(|p| self.val(f, p)).collect();
            let passed = f.walk(&passed, false, &Edges::new());
            let held = f.holds.get(&result).into_iter().flatten();
            covered.extend(held.filter(|o| **o == Obj::Content(b) || passed.contains(o)).map(|o| (result, *o)));
        }
        covered
    }

    /// What a closure call ending `block` may run.
    fn run_by(&self, block: BlockId) -> Vec<Run<'a>> {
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
                Dst::Kept => {}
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
        // Below an argument only what came from this body's own arguments is written here: a caller has to learn of it
        // from the summary, while this body judges what it allocated itself at the call.
        let into: Vec<Set> = args
            .iter()
            .zip(&values)
            .map(|(a, v)| {
                let below = a.place().map(|p| self.below(f, p, &Edges::new())).unwrap_or_default();
                v.iter().copied().chain(below.into_iter().filter(|o| matches!(o, Obj::Arg(_) | Obj::Under(_)))).collect()
            })
            .collect();
        for (a, v) in values.iter().enumerate() {
            let others = into.iter().enumerate().filter(|(b, _)| *b != a).flat_map(|(_, s)| s.iter().copied());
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
                    match does(&s.kind) {
                        Some(Does::Allocates { to, .. } | Does::Loads { to }) if self.made.contains_key(&Obj::Site(bi as u32, si as u32)) => f.may(to.local, &site),
                        Some(Does::Closes { to, function, captures, arena }) => {
                            f.may(to.local, &site);
                            let caps: Vec<Option<Place>> = captures.iter().map(|c| c.place().cloned()).collect();
                            let into_obj = match arena {
                                ArenaTarget::ObjectArena(l) if !self.copied_payload.contains(&(bi as u32, si as u32)) => Some(*l),
                                _ => None,
                            };
                            for p in caps.iter().flatten() {
                                let v = self.val(&f, p);
                                Facts::add(&mut f.env, Obj::Site(bi as u32, si as u32), &v, &mut f.grew);
                                if let Some(l) = into_obj {
                                    for o in f.of(l) {
                                        f.holds(o, &v);
                                    }
                                }
                            }
                            if let Some(pairs) = self.stores.get(function) {
                                self.apply(&mut f, pairs, &caps, &[], None);
                            }
                        }
                        Some(Does::Hands { to, from, how }) if retains(body, self.tcx, how, from) => {
                            let v = self.val(&f, from);
                            self.put(&mut f, to, &v);
                        }
                        _ => {}
                    }
                }
                let Some(t) = &block.term else { continue };
                let b = bi as u32;
                let result = |dest: &Place| body.local(dest.local).is_some_and(|d| obliges(self.tcx, d.ty)).then_some((b, dest.local));
                for i in 0..t.kind.edge_count() {
                    t.kind.edge_events(i, &mut |e| {
                        if let Event::Write { to: Slot::Local(bound), from: Some(ValueAt::Place(p)), kind: WriteKind::Bind } = e {
                            let v = self.val(&f, p);
                            f.may(bound, &v);
                        }
                    });
                }
                if let Some(Call { callee, args, dest, .. }) = t.kind.invocation() {
                    let result = result(dest);
                    if let Some((_, d)) = result {
                        f.may(d, &Set::from([Obj::Res(b)]));
                    }
                    match callee {
                        Callee::Named(callee) => match self.stores.get(callee) {
                            Some(pairs) => self.apply(&mut f, pairs, &[], args, result),
                            None => self.unknown(&mut f, None, args, result),
                        },
                        Callee::Value(callee) => {
                            for run in self.run_by(BlockId(b)) {
                                match run {
                                    Some((pairs, caps)) => self.apply(&mut f, pairs, &caps, args, result),
                                    None => self.unknown(&mut f, callee.place(), args, result),
                                }
                            }
                        }
                    }
                }
            }
            if !f.grew {
                return f;
            }
        }
    }

    /// Whether `o` is only a point of the analysis: a call's object the callee has not said it made. It stands for no
    /// allocation of its own, unlike something whose place is merely unknown (a buffer read).
    fn synthetic(&self, f: &Facts, o: Obj) -> bool {
        matches!(self.made.get(&o), Some(Made::Call { .. })) && !f.flags.contains_key(&o)
    }

    /// For each thing the variable `l` may be, whether it shows that the home of `l` is the result sink: only an
    /// allocation the builder put there does. A call's result is put in the sink wherever its variable lives.
    fn home_sunk(&self, f: &Facts, l: Local) -> Vec<bool> {
        let shows = |o: &Obj| match self.made.get(o) {
            _ if self.synthetic(f, *o) => None,
            // Made in the home itself: says nothing about where the home is.
            Some(Made::Alloc(ArenaTarget::Home(h))) if *h == l => None,
            Some(Made::Alloc(a)) => Some(matches!(a, ArenaTarget::ResultSink)),
            _ => Some(false),
        };
        f.may.get(&l).into_iter().flatten().filter_map(shows).collect()
    }

    /// Whether `o` is in the result sink. `Some(false)`: something shows that it may not be, and more facts never take that
    /// back. `None`: nothing shows either, yet. `proofs` holds the objects on the way here (`false`) and those proven.
    fn in_sink(&self, f: &Facts, o: Obj, proofs: &mut HashMap<Obj, bool>) -> Option<bool> {
        let target = match self.made.get(&o) {
            Some(Made::Alloc(a) | Made::Closure(a, _)) => *a,
            Some(Made::Call { sink: Some(a), .. }) if f.flags.get(&o).is_some_and(|b| b & LOCAL == 0) => *a,
            _ => return Some(false),
        };
        match target {
            ArenaTarget::ResultSink => Some(true),
            ArenaTarget::Home(l) => {
                let sunk = self.home_sunk(f, *l);
                if sunk.contains(&false) {
                    Some(false)
                } else {
                    (!sunk.is_empty()).then_some(true)
                }
            }
            // The arena of whatever `l` may be: all of it in the sink, at least one thing of it, and nothing unknown.
            ArenaTarget::ObjectArena(l) => {
                let (mut any, mut open) = (false, false);
                for h in f.of(*l) {
                    if matches!(h, Obj::Arg(_) | Obj::Under(_)) {
                        return Some(false);
                    }
                    if self.synthetic(f, h) {
                        continue;
                    }
                    match proofs.get(&h) {
                        Some(&proven) => any |= proven,
                        None => {
                            proofs.insert(h, false);
                            match self.in_sink(f, h, proofs) {
                                Some(true) => {
                                    proofs.insert(h, true);
                                    any = true;
                                }
                                Some(false) => return Some(false),
                                None => open = true,
                            }
                        }
                    }
                }
                (any && !open).then_some(true)
            }
            _ => Some(false),
        }
    }

    /// The summary, and whether a proof of the sink is still open. An open one counts against only once `settled`.
    fn summary(&self, settled: bool) -> (BTreeSet<(Src, Dst)>, bool) {
        let mut open = false;
        let f = self.facts();
        let mut out = BTreeSet::new();
        let none = Edges::new();
        let param = |o: Obj| match o {
            Obj::Arg(i) => Some((Src::Arg(i), i)),
            Obj::Under(i) => Some((Src::Under(i), i)),
            _ => None,
        };
        let held = |from: &Set| -> Set { f.walk(&from.iter().flat_map(|o| f.holds.get(o).into_iter().flatten().copied()).collect(), false, &none) };
        let left = leaves(self.body);
        for j in 0..self.args.len() as u32 {
            for (root, dst) in [(Obj::Arg(j), Dst::Arg(j)), (Obj::Under(j), Dst::Under(j))] {
                // Argument `j` into itself says nothing. What it holds, stored into something else it holds, does: that may be
                // the older one. (`j` itself cannot go into what it holds: a by-value layout has no cycle.)
                out.extend(held(&Set::from([root])).into_iter().filter_map(param).filter(|&(s, i)| i != j || (s, dst) == (Src::Under(j), Dst::Under(j))).map(|(s, _)| (s, dst)));
            }
            if self.body.local(self.args[j as usize]).is_some_and(|d| self.tcx.is_callable(d.ty)) {
                let is = |l: Local| f.of(l).contains(&Obj::Arg(j));
                let handed_on = left.iter().any(|&(_, l, to)| {
                    is(l) && to.is_none_or(|(c, k, _)| self.stores.get(c).is_none_or(|p| p.contains(&(Src::Arg(k), Dst::Kept))))
                });
                let given_own = self.body.blocks.iter().any(|b| matches!(b.term.as_ref().and_then(|t| t.kind.invocation()), Some(Call { callee: Callee::Value(callee), args, .. })
                    if callee.place().is_some_and(|c| is(c.local))
                        && args.iter().filter_map(Operand::place).any(|a| self.val(&f, a).iter().any(|&o| param(o).is_none() && !self.synthetic(&f, o)))));
                if handed_on || given_own {
                    out.insert((Src::Arg(j), Dst::Kept));
                }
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
                } else if !self.synthetic(&f, o) {
                    out.insert((Src::Fresh, dst));
                    let sunk = self.in_sink(&f, o, &mut HashMap::new());
                    open |= sunk.is_none();
                    if sunk == Some(false) || (settled && sunk.is_none()) {
                        out.insert((Src::Local, dst));
                    }
                }
            }
        }
        (out, open)
    }
}

/// `T` behind `T?`.
fn peeled(tcx: &TyCtx, ty: TyId) -> TyId {
    if tcx.is_nullable(ty) { tcx.enum_args(ty).and_then(|(_, a)| a.first().copied()).unwrap_or(ty) } else { ty }
}

/// A copy of `ty` duplicates it: a scalar, text, a reference (its lease is its own), or an array of those.
fn plain(tcx: &TyCtx, ty: TyId) -> bool {
    let ty = peeled(tcx, ty);
    tcx.is_managed_ref(ty) || !(tcx.holds_object(ty) || tcx.is_callable(ty) || tcx.array_elem(ty).is_some_and(|e| !plain(tcx, e)))
}

/// Every use of a local other than being called or copied into a plain local of this body; for an argument of a direct
/// call, the callee, the position and that call's arguments. Read off the exhaustive MIR walkers, so a use nobody listed
/// is a leak.
type Leaf<'b> = (Span, Local, Option<(&'b str, u32, &'b [Operand])>);

fn leaves(body: &Body) -> Vec<Leaf<'_>> {
    let captures: Vec<usize> = body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).map(|(i, _)| i).take(body.env_modes.len()).collect();
    let capture = |l: Local| captures.contains(&(l.0 as usize));
    let plain_local = |d: &Place| d.is_bare() && d.local != body.ret && !capture(d.local);
    let read = |u: Use<'_>| match u {
        Use::Op(o) => o.place().map(|p| p.local),
        Use::Read(p) | Use::Consume(p) => Some(p.local),
        _ => None,
    };
    let mut out = Vec::new();
    for block in &body.blocks {
        for (si, s) in block.stmts.iter().enumerate() {
            match does(&s.kind) {
                Some(Does::Hands { to, .. }) if plain_local(to) => {}
                Some(Does::Hands { .. } | Does::Closes { .. } | Does::Allocates { .. } | Does::Loads { .. }) | None => {
                    let at = located(block, si);
                    s.kind.walk(&mut |u| out.extend(read(u).map(|l| (at, l, None))));
                }
            }
        }
        let Some(t) = &block.term else { continue };
        match t.kind.invocation() {
            Some(Call { callee: Callee::Named(callee), args, .. }) => out.extend(args.iter().enumerate().filter_map(|(i, a)| a.place().map(|p| (t.span, p.local, Some((callee, i as u32, args)))))),
            Some(Call { callee: Callee::Value(_), args, .. }) => out.extend(args.iter().filter_map(Operand::place).map(|p| (t.span, p.local, None))),
            None => t.kind.walk(&mut |u| out.extend(read(u).map(|l| (t.span, l, None)))),
        }
    }
    out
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
                if let Some(Does::Closes { function, .. }) = does(&s.kind) {
                    readers.entry(function).or_default().insert(i);
                }
            }
            if let Some(Call { callee: Callee::Named(callee), .. }) = block.term.as_ref().and_then(|t| t.kind.invocation()) {
                readers.entry(callee).or_default().insert(i);
            }
        }
    }
    let mut queue: VecDeque<usize> = (0..bodies.len()).collect();
    let mut queued = vec![true; bodies.len()];
    let mut analyses = 0;
    // Bodies with a proof of the sink still open. Only once nothing grows does an open one count against, so that no
    // summary depends on which body was looked at first.
    let mut open = vec![false; bodies.len()];
    let mut settled = false;
    loop {
        while let Some(i) = queue.pop_front() {
            queued[i] = false;
            analyses += 1;
            let (found, still_open) = Cx::new(bodies[i], &out, tcx).summary(settled);
            open[i] = still_open;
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
        if settled {
            return (out, analyses);
        }
        settled = true;
        for i in (0..bodies.len()).filter(|&i| open[i]) {
            queued[i] = true;
            queue.push_back(i);
        }
    }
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
            let held = match does(&s.kind) {
                Some(Does::Closes { to, function, captures, .. }) if to.is_bare() => {
                    Some((to.local, Held { known: vec![(function.to_string(), captures.iter().map(|c| c.place().map(|p| p.local).filter(|_| c.place().is_some_and(|p| p.is_bare()))).collect())], unknown: false }))
                }
                Some(Does::Hands { to, from, how: How::Use | How::Move | How::Borrow | How::CopyInto }) if to.is_bare() && from.is_bare() => {
                    Some((to.local, st.get(&from.local).cloned().unwrap_or_else(Held::unseen)))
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
            if let Some(Call { callee: Callee::Value(callee), .. }) = t.kind.invocation() {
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
    /// The regions open at each statement (and terminator, at index `stmts.len()`) of every reachable block.
    at: HashMap<(u32, usize), Vec<RegionId>>,
    /// The objects a local is known to be: allocations, closure literals and callable call results, through whole-local
    /// copies and borrows. The rule from before #578 judges these only: it is kept for callables (the lifetime of their
    /// environments is #573's), for what a callback nothing is known about is handed, and for the loop
    /// rule of `return`.
    own: HashMap<Local, Set>,
}

/// Depths of the arena of a variable (`Home`): the region it is declared in, or the result sink if it was built there.
/// `sunk` says, for each thing the variable may be, whether that is known to be in the sink. A value is as short-lived as
/// the least it may be (the sink only if all are in it), an owner as long-lived as the most (the sink if any is).
fn home_depths(declared: usize, sunk: &[bool], owner: bool) -> Vec<usize> {
    let mut out = Vec::new();
    if if owner { sunk.contains(&true) } else { !sunk.is_empty() && !sunk.contains(&false) } {
        out.push(0);
    }
    if owner || out.is_empty() {
        out.push(declared);
    }
    out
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

    /// The depths of `objects` as values stored (`owner` false), or as objects stored into. Each object is visited once.
    fn of(&self, objects: &Set, owner: bool) -> Depths {
        let mut out = Depths::new();
        let mut seen = HashSet::new();
        let mut work: Vec<Obj> = objects.iter().copied().collect();
        while let Some(o) = work.pop() {
            step_counted();
            if seen.insert(o) {
                self.depths(o, owner, &mut work, &mut out);
            }
        }
        out
    }

    /// The depths `o` has itself; the objects whose arena it shares are queued on `work`.
    fn depths(&self, o: Obj, owner: bool, work: &mut Vec<Obj>, out: &mut Depths) {
        let at = match o {
            Obj::Arg(_) | Obj::Under(_) => {
                out.insert((0, false));
                return;
            }
            Obj::Site(b, s) => (b, s as usize),
            Obj::Res(b) | Obj::Content(b) => (b, self.cx.body.blocks[b as usize].stmts.len()),
        };
        let (Some(made), Some(stack)) = (self.cx.made.get(&o), self.at.get(&at)) else { return };
        let in_loop = in_loop(self.cx.body, stack);
        match made {
            Made::Alloc(a) => self.target(a, stack, in_loop, owner, work, out),
            // A captureless closure's environment is a constant (codegen/llvm/lower.rs): it outlives every region.
            Made::Closure(a, captures) => match a {
                _ if !captures => {}
                // #565: the home of a captured variable is judged here as the region of its local, also for a capture
                // (which is an argument of this body).
                ArenaTarget::Home(h) => {
                    out.insert((depth_of(stack, self.cx.body.locals[h.0 as usize].region), in_loop));
                }
                _ => self.target(a, stack, in_loop, owner, work, out),
            },
            Made::Load(d) => {
                out.insert((if owner { 0 } else { self.declared(*d, stack) }, in_loop));
            }
            Made::Call { sink, callable } => {
                let flags = self.f.flags.get(&o).copied().unwrap_or(0);
                if flags & FRESH != 0 {
                    match sink {
                        // The sink is where it is put, not how long the variable that names it lives.
                        Some(ArenaTarget::ResultSink) if owner => {
                            out.insert((stack.len(), in_loop));
                        }
                        Some(a) => self.target(a, stack, in_loop, owner, work, out),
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

    fn target(&self, a: &ArenaTarget, stack: &[RegionId], in_loop: bool, owner: bool, work: &mut Vec<Obj>, out: &mut Depths) {
        let depth = match a {
            ArenaTarget::Current => stack.len(),
            ArenaTarget::Region(r) => depth_of(stack, *r),
            ArenaTarget::ObjectArena(l) => {
                // The arena of whatever `l` may be, through further links of this kind. Without one member that has an
                // arena of its own, nothing is known: oldest as an owner, its variable's region as a value.
                let (mut links, mut seen, mut grounded) = (vec![*l], HashSet::new(), false);
                while let Some(link) = links.pop() {
                    if !seen.insert(link) {
                        continue;
                    }
                    for &m in self.f.may.get(&link).into_iter().flatten() {
                        step_counted();
                        let arg = matches!(m, Obj::Arg(_) | Obj::Under(_));
                        if !arg && self.cx.synthetic(&self.f, m) {
                            continue;
                        }
                        work.push(m);
                        match self.cx.made.get(&m) {
                            Some(Made::Alloc(ArenaTarget::ObjectArena(next))) => links.push(*next),
                            _ => grounded = true,
                        }
                    }
                }
                if grounded {
                    return;
                }
                if owner { 0 } else { self.declared(*l, stack) }
            }
            ArenaTarget::Home(l) => {
                let sunk = self.cx.home_sunk(&self.f, *l);
                out.extend(home_depths(self.declared(*l, stack), &sunk, owner).into_iter().map(|d| (d, in_loop)));
                return;
            }
            _ => 0,
        };
        out.insert((depth, in_loop));
    }

    /// The loop flag of the violation, if `value` or anything it holds dies before one of `owners`. A closure that is
    /// only held does not count here: what a captured variable's environment holds is checked in `check`.
    fn outlived(&self, owners: &Depths, value: &Set, skip: &Edges) -> Option<bool> {
        let mut reached = self.f.walk(value, false, skip);
        reached.retain(|o| value.contains(o) || !matches!(self.cx.made.get(o), Some(Made::Closure(..) | Made::Call { callable: true, .. })));
        violation(owners, &self.of(&reached, false))
    }

    /// The rule from before #578: both locals are known to be something made here.
    fn known(&self, dst: Local, src: Local) -> Option<bool> {
        violation(&self.of(self.own.get(&dst)?, true), &self.of(self.own.get(&src)?, false))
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
                let dies = violation(&self.of(&self.cx.val(&self.f, dst), true), &self.of(&self.cx.val(&self.f, src), false));
                if let (false, Some(in_loop)) = (matches!(d, Dst::Var(_)), dies) {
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
            if let Some(in_loop) = self.outlived(&owners, &self.cx.source(&self.f, s, caps, args), &Edges::new()) {
                out.push((src.local, in_loop));
            }
        }
    }

    /// Any argument of a call nothing is known about into any other, or into the callee's environment. The environment,
    /// and a destination that is a parameter, are judged as before #578 (only what was allocated here is an owner), so a
    /// local object can be handed to a callback. A callback that keeps it is refused in `check` (`Dst::Kept`, #575's).
    fn unknown(&self, callee: Option<&Place>, args: &[Operand], out: &mut Vec<(Local, bool)>) {
        let places: Vec<&Place> = args.iter().filter_map(Operand::place).filter(|p| place_ty(self.cx.body, self.cx.tcx, p).is_none_or(|ty| carries(self.cx.tcx, ty))).collect();
        for (n, src) in places.iter().enumerate() {
            let value = self.cx.val(&self.f, src);
            for (_, dst) in places.iter().copied().enumerate().filter(|(m, _)| *m != n) {
                let into = self.cx.val(&self.f, dst);
                // A parameter: something of an argument is among what it may be, and nothing this body allocated.
                let parameter = into.iter().any(|o| matches!(o, Obj::Arg(_) | Obj::Under(_))) && into.iter().all(|o| matches!(o, Obj::Arg(_) | Obj::Under(_) | Obj::Res(_)));
                let found = if parameter {
                    self.known(dst.local, src.local)
                } else {
                    // Also below the destination, but not through the value: the call itself may have linked it there.
                    let through: Edges = value.iter().flat_map(|v| self.f.holds.get(v).into_iter().flatten().map(|o| (*v, *o))).collect();
                    let mut owners = into;
                    owners.extend(self.cx.below(&self.f, dst, &through));
                    self.outlived(&self.of(&owners, true), &value, &Edges::new())
                };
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

/// The span of statement `si`, or of the next one that has any (a closure literal and a `return` move have none).
fn located(block: &Block, si: usize) -> Span {
    let own = block.stmts.get(si).map(|s| s.span);
    let later = block.stmts.iter().skip(si + 1).map(|s| s.span).chain(block.term.iter().map(|t| t.span));
    own.into_iter().chain(later).find(|sp| sp.start != sp.end).or(own).unwrap_or_default()
}

/// `(span of the storing statement, message)` in the wording of `escape.rs`.
pub(crate) fn captured_msg(name: &str) -> String {
    format!("`{name}` cannot be kept by a closure stored in a captured variable: it is not known to live as long as that variable")
}

pub fn check(body: &Body, stores: &Stores, tcx: &TyCtx) -> Vec<(Span, String)> {
    let mut found = Vec::new();
    let stored_msg = |name: &str, in_loop: bool| {
        if in_loop {
            format!("`{name}` is declared inside a loop, so it is freed on every iteration; {LOOP_HINT}")
        } else {
            format!("`{name}` is freed before the value that stores it, but that value would still point at it; build it directly in the constructor, or declare it at the top level of the function")
        }
    };
    let cx = Cx::new(body, stores, tcx);
    let mut judge = Judge { f: cx.facts(), cx: &cx, at: HashMap::new(), own: HashMap::new() };
    // shortcut: one visit per block, so one region stack per block (`tests.rs` checks that all paths agree).
    let mut work = vec![(BlockId(0), Vec::<RegionId>::new())];
    while let Some((id, mut stack)) = work.pop() {
        let block = &body.blocks[id.0 as usize];
        if judge.at.contains_key(&(id.0, block.stmts.len())) {
            continue;
        }
        for (si, s) in block.stmts.iter().enumerate() {
            match s.kind {
                StmtKind::RegionEnter(r) => stack.push(r),
                StmtKind::RegionExit(r) => stack.retain(|x| *x != r),
                _ => {}
            }
            judge.at.insert((id.0, si), stack.clone());
        }
        judge.at.insert((id.0, block.stmts.len()), stack.clone());
        for next in block.term.iter().flat_map(|t| t.kind.successors()) {
            work.push((next, stack.clone()));
        }
    }
    // What each local is known to be, and the source name a temporary carries (for the message of a store through a call).
    let mut named: HashMap<Local, String> = HashMap::new();
    loop {
        let before = (judge.own.values().map(Set::len).sum::<usize>(), named.len());
        for (bi, block) in body.blocks.iter().enumerate() {
            for (si, s) in block.stmts.iter().enumerate() {
                let site = Obj::Site(bi as u32, si as u32);
                match does(&s.kind) {
                    Some(Does::Allocates { to, .. }) if cx.made.contains_key(&site) => {
                        judge.own.entry(to.local).or_default().insert(site);
                    }
                    Some(Does::Closes { to, captures, .. }) if to.is_bare() && !captures.is_empty() => {
                        judge.own.entry(to.local).or_default().insert(site);
                    }
                    // `val n = <temp>` is what the temporary is; `&rw h` is the object `h` itself.
                    Some(Does::Hands { to: dst, from: src, how })
                        if how != How::Reread && dst.is_bare() && src.is_bare() && dst.local != body.ret && retains(body, tcx, how, src) =>
                    {
                        if let Some(a) = judge.own.get(&src.local).cloned() {
                            judge.own.entry(dst.local).or_default().extend(a);
                        }
                        if how != How::Borrow {
                            if let Some(n) = body.local(src.local).and_then(|l| l.name.clone()).or_else(|| named.get(&src.local).cloned()) {
                                named.insert(dst.local, n);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Some(Call { dest, .. }) = block.term.as_ref().and_then(|t| t.kind.invocation()) {
                if dest.is_bare() && body.local(dest.local).is_some_and(|d| tcx.is_callable(d.ty)) {
                    judge.own.entry(dest.local).or_default().insert(Obj::Res(bi as u32));
                }
            }
        }
        if before == (judge.own.values().map(Set::len).sum::<usize>(), named.len()) {
            break;
        }
    }
    // Stores are judged once, on the settled facts.
    let name_of = |l: Local| {
        body.local(l).and_then(|d| d.name.clone()).or_else(|| named.get(&l).cloned()).unwrap_or_else(|| body.local(l).map_or_else(String::new, |d| tcx.display(d.ty).to_string()))
    };
    // What is returned, or assigned to a variable: a `var` or a capture by address may outlive the region it is made in.
    let mut left: Set = judge.f.of(body.ret);
    for (i, d) in body.locals.iter().enumerate() {
        let by_address = cx.args.iter().position(|a| a.0 as usize == i).is_some_and(|k| body.env_modes.get(k) == Some(&CaptureMode::ByAddress));
        if d.kind == LocalKind::Var || by_address {
            left.extend(judge.f.of(Local(i as u32)));
        }
    }
    let returned = judge.f.walk(&left, false, &Edges::new());
    for (bi, block) in body.blocks.iter().enumerate() {
    let id = BlockId(bi as u32);
    for si in 0..=block.stmts.len() {
        let Some(stack) = judge.at.get(&(id.0, si)) else { continue };
        let mut bad: Vec<(Local, bool)> = Vec::new();
        let mut span = None;
        if let Some(s) = block.stmts.get(si) {
            span = Some(s.span);
            match does(&s.kind) {
                // `return a` of an object declared in a loop body: freed on every iteration.
                Some(Does::Hands { to: dst, from: src, how }) if how.stores() && dst.is_bare() && dst.local == body.ret && src.is_bare() && retains(body, tcx, how, src) => {
                    let looped = judge.own.get(&src.local).is_some_and(|a| judge.of(a, false).iter().any(|(_, l)| *l));
                    if let (true, Some(name)) = (looped, body.local(src.local).and_then(|l| l.name.clone())) {
                        found.push((s.span, stored_msg(&name, true)));
                    }
                }
                Some(Does::Hands { to: dst, from: src, how }) if how.stores() && fields(dst) > 0 && retains(body, tcx, how, src) => {
                    // A stored callable: its environment, allocated here, against whatever may own the field (#573).
                    if place_ty(body, tcx, src).is_some_and(|ty| tcx.is_callable(ty)) {
                        let mut owners = judge.f.of(dst.local);
                        owners.extend(cx.targets(&judge.f, dst));
                        let dies = judge.own.get(&src.local).and_then(|v| violation(&judge.of(&owners, true), &judge.of(v, false)));
                        if let (true, Some(in_loop), Some(name)) = (src.is_bare(), dies, body.local(src.local).and_then(|l| l.name.clone())) {
                            found.push((s.span, stored_msg(&name, in_loop)));
                        }
                        continue;
                    }
                    let mut into = judge.f.of(dst.local);
                    into.extend(cx.targets(&judge.f, dst));
                    let mut value = cx.val(&judge.f, src);
                    // A constructor written right into `return`: the planner keeps alive what reaches a returned value
                    // through a call's result (`via_call`, mir/plan.rs). Only the result being stored here.
                    let skip = if src.is_bare() && returned_construct(body, block, si, dst.local) { cx.via_call(&judge.f, &value) } else { Edges::new() };
                    // A copy the builder made (`CopyInto` has its own storage) is judged by what it holds, not by the slot
                    // it was copied from.
                    let nameless = src.is_bare() && body.local(src.local).is_some_and(|d| d.name.is_none());
                    if nameless && matches!(last_def(block, si, src.local).and_then(does), Some(Does::Hands { how: How::CopyInto, .. })) {
                        value = value.iter().flat_map(|o| judge.f.holds.get(o).into_iter().flatten().copied()).collect();
                    }
                    // Initialising a new object that is not returned stores nothing into anything older: what it holds is
                    // judged where the object itself is stored.
                    let fresh = initialises(body, block, si, dst.local);
                    if fresh.is_some_and(|a| !returned.contains(&Obj::Site(id.0, a as u32))) {
                        if let (true, Some(in_loop), Some(name)) = (src.is_bare(), judge.known(dst.local, src.local), body.local(src.local).and_then(|l| l.name.clone())) {
                            found.push((s.span, stored_msg(&name, in_loop)));
                        }
                    } else if let Some(in_loop) = judge.outlived(&judge.of(&into, true), &value, &skip) {
                        bad.push((src.local, in_loop));
                    }
                }
                Some(Does::Closes { function, captures, arena, .. }) => {
                    if matches!(arena, ArenaTarget::ObjectArena(_)) && !cx.copied_payload.contains(&(id.0, si as u32)) {
                        let env = judge.of(&Set::from([Obj::Site(id.0, si as u32)]), true);
                        for p in captures.iter().filter_map(Operand::place).filter(|p| place_ty(body, tcx, p).is_some_and(|t| tcx.is_callable(t))) {
                            if let Some(l) = violation(&env, &judge.of(&cx.val(&judge.f, p), false)) {
                                bad.push((p.local, l));
                            }
                        }
                    }
                    // A closure literal has no span of its own: point at the next statement that has one.
                    span = Some(located(block, si));
                    let caps: Vec<Option<Place>> = captures.iter().map(|c| c.place().cloned()).collect();
                    if let Some(pairs) = stores.get(function) {
                        judge.pairs(pairs, &caps, &[], stack, |_, _| true, &mut bad);
                    }
                }
                _ => {}
            }
        } else if let Some(t) = &block.term {
            span = Some(t.span);
            match t.kind.invocation() {
                Some(Call { callee: Callee::Named(callee), args, .. }) => match stores.get(callee) {
                    Some(pairs) => judge.pairs(pairs, &[], args, stack, |_, _| true, &mut bad),
                    None => judge.unknown(None, args, &mut bad),
                },
                Some(Call { callee: Callee::Value(callee), args, .. }) => {
                    for run in cx.run_by(id) {
                        match run {
                            // Two captures: judged where the closure was made.
                            Some((pairs, caps)) => {
                                let n = caps.len() as u32;
                                judge.pairs(pairs, &caps, args, stack, |i, j| i >= n || j >= n, &mut bad);
                            }
                            None => judge.unknown(callee.place(), args, &mut bad),
                        }
                    }
                }
                None => {}
            }
        }
        for (l, in_loop) in bad {
            // As before #578, a callable nobody named is not reported: a pair of its environment is #573's.
            let nameless = body.local(l).is_some_and(|d| d.name.is_none() && tcx.is_callable(d.ty)) && !named.contains_key(&l) && block.stmts.get(si).is_none();
            if let Some(span) = span.filter(|_| !nameless) {
                found.push((span, stored_msg(&name_of(l), in_loop)));
            }
        }
    }
    }
    // Why `src` may bring into a captured variable something no copy of an environment keeps alive.
    let unkept = |src: &Place, callable: bool| -> Vec<String> {
        let (mut work, mut seen): (Vec<Obj>, HashSet<Obj>) = (cx.val(&judge.f, src).into_iter().collect(), HashSet::new());
        // No summary looks into an environment, so what a call returned is unknown, not empty.
        if let Some(&o) = work.iter().find(|o| callable && matches!(cx.made.get(o), Some(Made::Call { .. } | Made::Load(_)))) {
            let callee = match o {
                Obj::Res(b) => match body.blocks[b as usize].term.as_ref().and_then(|t| t.kind.invocation()).map(|c| c.callee) {
                    Some(Callee::Named(callee)) => format!("`{callee}`"),
                    Some(Callee::Value(_)) | None => "a call".to_string(),
                },
                _ => "a buffer read".to_string(),
            };
            return vec![format!("the closure returned by {callee} cannot be stored in a captured variable: what it holds is not known")];
        }
        let mut out = Vec::new();
        while let Some(o) = work.pop() {
            if !seen.insert(o) {
                continue;
            }
            work.extend(judge.f.holds.get(&o).into_iter().flatten().copied());
            let Obj::Site(b, i) = o else { continue };
            let Some(Does::Closes { captures, .. }) = body.blocks[b as usize].stmts.get(i as usize).and_then(|s| does(&s.kind)) else { continue };
            for p in captures.iter().filter_map(Operand::place) {
                let Some(ty) = place_ty(body, tcx, p) else { continue };
                let kept = if tcx.is_callable(peeled(tcx, ty)) {
                    // Only a literal of this body shows what it holds.
                    let inner = cx.val(&judge.f, p);
                    work.extend(inner.iter().copied());
                    inner.iter().all(|o| matches!(cx.made.get(o), Some(Made::Closure(..))))
                } else {
                    let ty = peeled(tcx, ty);
                    plain(tcx, tcx.vec_elem(ty).unwrap_or(ty))
                };
                if !kept {
                    out.push(captured_msg(&name_of(p.local)));
                }
            }
        }
        out
    };
    let is_callable = |p: &Place| place_ty(body, tcx, p).is_some_and(|t| tcx.is_callable(peeled(tcx, t)));
    for block in &body.blocks {
        for (si, s) in block.stmts.iter().enumerate() {
            match does(&s.kind) {
                Some(Does::Hands { to: dst, from: src, how }) if how.stores() => {
                    let captured = cx.args.iter().position(|a| *a == dst.local).and_then(|k| body.env_modes.get(k)).is_some_and(|m| *m != CaptureMode::ByValue);
                    if dst.is_bare() && captured {
                        found.extend(unkept(src, is_callable(src)).into_iter().map(|m| (s.span, m)));
                    }
                }
                // What a writer moves from one captured variable to another is what this body put there.
                Some(Does::Closes { function, captures, .. }) => {
                    let span = located(block, si);
                    for &(from, to) in stores.get(function).into_iter().flatten() {
                        let (Src::Arg(i) | Src::Under(i), Dst::Var(j)) = (from, to) else { continue };
                        let at = |k: u32| captures.get(k as usize).and_then(Operand::place);
                        if let (Some(src), Some(_)) = (at(i), at(j).filter(|p| is_callable(p))) {
                            found.extend(unkept(src, true).into_iter().map(|m| (span, m)));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // A closure that keeps an argument it is called with: called here, or handed to a call that gives it nothing of its own.
    let mut keepers: Set = Set::new();
    for (bi, block) in body.blocks.iter().enumerate() {
        for (si, s) in block.stmts.iter().enumerate() {
            let Some(Does::Closes { function, captures, .. }) = does(&s.kind) else { continue };
            let n = captures.len() as u32;
            let keeps = stores.get(function).is_some_and(|pairs| pairs.iter().any(|&(s, d)| {
                matches!(s, Src::Arg(i) | Src::Under(i) if i >= n)
                    && matches!(d, Dst::Arg(j) | Dst::Under(j) | Dst::Var(j) if j < n && captures[j as usize].place().and_then(|p| place_ty(body, tcx, p)).is_some_and(|t| !tcx.is_callable(t)))
            }));
            if keeps {
                keepers.insert(Obj::Site(bi as u32, si as u32));
            }
        }
    }
    for (span, l, to) in leaves(body) {
        let sites: Vec<Obj> = judge.f.of(l).into_iter().filter(|o| keepers.contains(o)).collect();
        if sites.is_empty() {
            continue;
        }
        let callee = to.and_then(|(c, k, args)| stores.get(c).map(|p| (k, args, p))).filter(|(k, _, p)| !p.contains(&(Src::Arg(*k), Dst::Kept)));
        let Some((k, args, pairs)) = callee else {
            let name = body.local(l).and_then(|d| d.name.clone()).or_else(|| named.get(&l).cloned()).map_or("this closure".to_string(), |n| format!("`{n}`"));
            found.push((span, format!("{name} keeps an argument it is called with, so it may only be called here")));
            continue;
        };
        // What this call passes into it must live as long as what any closure it may be holds.
        let held: Set = sites.iter().filter_map(|site| judge.f.env.get(site)).flatten().copied().collect();
        for &(src, dst) in pairs {
            let (Src::Arg(i) | Src::Under(i)) = src else { continue };
            if !matches!(dst, Dst::Arg(j) | Dst::Under(j) if j == k) {
                continue;
            }
            let Some(a) = args.get(i as usize).and_then(Operand::place) else { continue };
            if let Some(in_loop) = judge.outlived(&judge.of(&held, true), &cx.val(&judge.f, a), &Edges::new()) {
                found.push((span, stored_msg(&name_of(a.local), in_loop)));
            }
        }
    }
    let mut once = HashSet::new();
    found.retain(|(sp, m)| once.insert((sp.start, sp.end, m.clone())));
    found
}

struct PayloadCand {
    site: (u32, u32),
    owner: Local,
    slot: Option<Local>,
    copied: bool,
    alive: bool,
    locals: Vec<Local>,
}

#[derive(Default)]
struct PayloadState {
    cands: Vec<PayloadCand>,
    aliases: HashMap<Local, usize>,
    slots: HashMap<Local, usize>,
    fresh_slots: HashMap<Local, u32>,
    owner_sites: HashMap<Local, Vec<usize>>,
    copyable: HashSet<Local>,
    active: Vec<usize>,
}

impl PayloadState {
    fn kill(&mut self, l: Local) {
        if let Some(id) = self.aliases.remove(&l) {
            self.cands[id].alive = false;
        }
        if let Some(id) = self.slots.remove(&l) {
            self.cands[id].alive = false;
        }
        self.fresh_slots.remove(&l);
    }

    fn def(&mut self, l: Local) {
        self.aliases.remove(&l);
        self.copyable.remove(&l);
        if let Some(id) = self.slots.remove(&l) {
            self.cands[id].alive = false;
        }
        self.fresh_slots.remove(&l);
        for id in self.owner_sites.remove(&l).into_iter().flatten() {
            if !self.cands[id].copied {
                self.cands[id].alive = false;
            }
        }
    }
}

fn use_local(u: Use<'_>) -> Option<Local> {
    match u {
        Use::Def(p) | Use::Read(p) | Use::Consume(p) => Some(p.local),
        Use::Op(o) => o.place().map(|p| p.local),
        Use::Local(l) => Some(l),
        Use::Arena(ArenaTarget::ObjectArena(l) | ArenaTarget::Home(l)) => Some(*l),
        Use::Arena(_) | Use::Region(_) => None,
    }
}

/// Closure sites in `oa_blocks` whose environment is proven to be copied (with copy glue, no `ByAddress` captures
/// directly or in captured callables) exclusively through a fresh `EnumSlot` payload via `CopyInto` into the same
/// `ObjectArena(owner)`, with no alias/slot escape or owner redefinition. Single forward pass per block, O(body).
fn copied_payload_sites(body: &Body, tcx: &TyCtx, oa_blocks: &[usize]) -> HashSet<(u32, u32)> {
    #[cfg(test)]
    PAYLOAD_CALLS.with(|c| c.set(c.get() + 1));
    let is_temp = |l: Local| body.local(l).is_some_and(|d| d.kind == LocalKind::Temp);
    let mut surviving: Vec<(usize, PayloadCand)> = Vec::new();
    for &bi in oa_blocks {
        let block = &body.blocks[bi];
        let mut st = PayloadState::default();
        for (si, s) in block.stmts.iter().enumerate() {
            #[cfg(test)]
            PAYLOAD_VISITS.with(|v| v.set(v.get() + 1));
            match &s.kind {
                StmtKind::StorageLive(_) | StmtKind::StorageDead(_) => continue,
                StmtKind::RegionExit(_) | StmtKind::RegionReset { .. } => {
                    for id in st.active.drain(..) {
                        if !st.cands[id].copied {
                            st.cands[id].alive = false;
                        }
                    }
                    continue;
                }
                _ => {}
            }
            let is_move = matches!(&s.kind, StmtKind::Move { .. } | StmtKind::Assign(_, Rvalue::Use(Operand::Move(_))));
            match does(&s.kind) {
                Some(Does::Hands { to: d, from: p, how: How::Use | How::Move }) if p.is_bare() && d.is_bare() && st.aliases.contains_key(&p.local) => {
                    let id = st.aliases[&p.local];
                    if d.local != p.local {
                        st.def(d.local);
                        if !is_temp(d.local) {
                            st.cands[id].alive = false;
                        } else if st.cands[id].alive {
                            if is_move {
                                st.aliases.remove(&p.local);
                            }
                            st.aliases.insert(d.local, id);
                            st.copyable.insert(d.local);
                            st.cands[id].locals.push(d.local);
                        }
                    }
                    continue;
                }
                Some(Does::Hands { to: d, from: p, how: How::Use | How::Move })
                    if p.is_bare() && st.aliases.contains_key(&p.local) && st.fresh_slots.contains_key(&d.local) =>
                {
                    let id = st.aliases[&p.local];
                    let tag = st.fresh_slots[&d.local];
                    let direct_payload = match d.proj.as_slice() {
                        [Proj::Some] => true,
                        [Proj::Variant(v)] | [Proj::Variant(v), Proj::Field(_)] => *v == tag,
                        _ => false,
                    };
                    if direct_payload {
                        if let Some(&other) = st.slots.get(&d.local) {
                            if other != id {
                                st.cands[other].alive = false;
                                st.cands[id].alive = false;
                                st.fresh_slots.remove(&d.local);
                                st.slots.remove(&d.local);
                            }
                        } else if st.cands[id].slot.is_some() {
                            st.cands[id].alive = false;
                        } else if st.cands[id].alive {
                            if is_move {
                                st.aliases.remove(&p.local);
                            }
                            st.cands[id].slot = Some(d.local);
                            st.cands[id].locals.push(d.local);
                            st.slots.insert(d.local, id);
                        }
                        continue;
                    }
                }
                Some(Does::Hands { to: d, from: p, how: How::CopyInto }) if d.is_bare() && p.is_bare() && st.slots.contains_key(&p.local) => {
                    if let StmtKind::CopyInto { arena: ArenaTarget::ObjectArena(owner), .. } = &s.kind {
                        let id = st.slots[&p.local];
                        if d.local == p.local || st.cands[id].owner != *owner {
                            st.cands[id].alive = false;
                        } else {
                            st.def(d.local);
                            if st.cands[id].alive {
                                st.cands[id].copied = true;
                            }
                        }
                        continue;
                    }
                }
                // In neutral MIR, non-nullable user enum payloads lack `CopyInto` until `mir::plan` runs;
                // defer clean non-`ByAddress` stores into `owner.field` to executable-MIR `Envs` (`#573` `ef_in_t`/`ef_wr_t`).
                Some(Does::Hands { to: d, from: p, how: How::Use | How::Move })
                    if !d.is_bare()
                        && p.is_bare()
                        && st.slots.contains_key(&p.local)
                        && !body.local(p.local).is_some_and(|l| tcx.is_nullable(l.ty)) =>
                {
                    let id = st.slots[&p.local];
                    if d.local == st.cands[id].owner && st.cands[id].alive {
                        st.cands[id].copied = true;
                    } else {
                        st.cands[id].alive = false;
                    }
                    continue;
                }
                _ => {}
            }
            // Capture copyability before `def` clears `d.local` (handles self-copy `x = copy x`).
            let copy_dst = match does(&s.kind) {
                Some(Does::Hands { to: d, from: p, how: How::Use | How::Move }) if d.is_bare() && p.is_bare() && st.copyable.contains(&p.local) => Some(d.local),
                _ => None,
            };
            let new_copyable = match &s.kind {
                StmtKind::Assign(to, Rvalue::Closure { captures, modes, arena, .. }) if to.is_bare() => {
                    let ok = !modes.contains(&CaptureMode::ByAddress)
                        && captures.iter().filter_map(Operand::place).all(|p| {
                            !place_ty(body, tcx, p).is_some_and(|t| tcx.is_callable(peeled(tcx, t)))
                                || (p.is_bare() && st.copyable.contains(&p.local))
                        });
                    ok.then_some((to.local, arena))
                }
                _ => None,
            };
            // Any other statement: any use or projected write of an alias/slot disqualifies its candidate.
            let mut defs = Vec::new();
            s.kind.walk(&mut |u| match u {
                Use::Def(p) if p.is_bare() => defs.push(p.local),
                other => {
                    if let Some(l) = use_local(other) {
                        st.kill(l);
                    }
                }
            });
            for l in defs {
                st.def(l);
            }
            if let StmtKind::Alloc { dst, kind: AllocKind::EnumSlot { variant, .. }, .. } = &s.kind {
                if dst.is_bare() && is_temp(dst.local) {
                    st.fresh_slots.insert(dst.local, *variant);
                }
            } else if let Some((dst, arena)) = new_copyable {
                st.copyable.insert(dst);
                if let (true, ArenaTarget::ObjectArena(owner)) = (is_temp(dst), arena) {
                    let id = st.cands.len();
                    st.cands.push(PayloadCand { site: (bi as u32, si as u32), owner: *owner, slot: None, copied: false, alive: true, locals: vec![dst] });
                    st.aliases.insert(dst, id);
                    st.owner_sites.entry(*owner).or_default().push(id);
                    st.active.push(id);
                }
            } else if let Some(dst) = copy_dst {
                st.copyable.insert(dst);
            }
        }
        if let Some(t) = &block.term {
            t.kind.walk(&mut |u| {
                if !matches!(u, Use::Def(p) if p.is_bare()) {
                    if let Some(l) = use_local(u) {
                        st.kill(l);
                    }
                }
            });
        }
        surviving.extend(st.cands.into_iter().filter(|c| c.alive && c.copied).map(|c| (bi, c)));
    }
    if surviving.is_empty() {
        return HashSet::new();
    }
    // Track the sole block owning/using each watched local (`None` = seen in 2+ blocks -> disqualify all owners).
    // One entry per local avoids rescanning a candidate list when multiple candidates in one block share a reused `Temp`.
    let mut used_in: HashMap<Local, Option<usize>> = HashMap::new();
    for (c_bi, c) in &surviving {
        for &l in &c.locals {
            used_in
                .entry(l)
                .and_modify(|slot| {
                    if *slot != Some(*c_bi) {
                        *slot = None;
                    }
                })
                .or_insert(Some(*c_bi));
        }
    }
    for (bi, block) in body.blocks.iter().enumerate() {
        let mut check = |u: Use<'_>| {
            if let Some(slot) = use_local(u).and_then(|l| used_in.get_mut(&l)) {
                #[cfg(test)]
                PAYLOAD_WATCH_OPS.with(|w| w.set(w.get() + 1));
                if let Some(only) = *slot {
                    if only != bi {
                        *slot = None;
                    }
                }
            }
        };
        for s in &block.stmts {
            #[cfg(test)]
            PAYLOAD_VISITS.with(|v| v.set(v.get() + 1));
            s.kind.walk(&mut check);
        }
        if let Some(t) = &block.term {
            t.kind.walk(&mut check);
        }
    }
    surviving.into_iter().filter(|(bi, c)| c.alive && c.locals.iter().all(|l| used_in.get(l) == Some(&Some(*bi)))).map(|(_, c)| c.site).collect()
}

/// The last statement before `si` of `block` that writes the whole of `l`.
fn last_def(block: &Block, si: usize, l: Local) -> Option<&StmtKind> {
    block.stmts[..si].iter().rev().map(|s| &s.kind).find(|k| {
        let mut writes = false;
        k.walk(&mut |u| writes |= matches!(u, Use::Def(p) if p.is_bare() && p.local == l));
        writes
    })
}

/// The allocation a store into a field of `l` at `si` initialises: the builder writes a new object's fields right after
/// allocating it into a temporary, before anything can read it. `None` once something has.
fn initialises(body: &Body, block: &Block, si: usize, l: Local) -> Option<usize> {
    body.local(l).filter(|d| d.kind == LocalKind::Temp)?;
    let alloc = block.stmts[..si].iter().rposition(|s| matches!(does(&s.kind), Some(Does::Allocates { to, .. }) if to.is_bare() && to.local == l))?;
    let read = block.stmts[alloc + 1..si].iter().any(|s| {
        let mut read = false;
        s.kind.walk(&mut |u| {
            read |= match u {
                Use::Read(p) | Use::Consume(p) => p.is_bare() && p.local == l,
                Use::Op(o) => o.place().is_some_and(|p| p.is_bare() && p.local == l),
                _ => false,
            }
        });
        read
    });
    (!read).then_some(alloc)
}

/// Whether `l` is an object built in the result sink that is returned after `si`, in this very block.
fn returned_construct(body: &Body, block: &Block, si: usize, l: Local) -> bool {
    initialises(body, block, si, l).is_some_and(|a| matches!(does(&block.stmts[a].kind), Some(Does::Allocates { arena: ArenaTarget::ResultSink, .. })))
        && block.stmts[si + 1..].iter().any(|s| matches!(does(&s.kind), Some(Does::Hands { to: d, from: x, how: How::Use }) if d.is_bare() && d.local == body.ret && x.is_bare() && x.local == l))
}

/// Whether some possible value is declared in a region that closes before some possible owner's; the value's loop flag.
fn violation(owners: &BTreeSet<(usize, bool)>, values: &BTreeSet<(usize, bool)>) -> Option<bool> {
    values.iter().filter(|(v, _)| owners.iter().any(|(o, _)| v > o)).map(|(_, l)| *l).max()
}

const LOOP_HINT: &str = "declare it before the loop and return it from inside, or build the returned value outside the loop";

#[cfg(test)]
mod tests {
    use super::*;

    /// `does` takes from the events what the patterns of before #572 took from the instruction.
    #[test]
    fn the_events_say_what_the_old_patterns_said() {
        use crate::mir::event::tests::{each_instance, some_ty, stmts};
        fn old(s: &StmtKind) -> Option<Does<'_>> {
            let hands = |to, from, how| Some(Does::Hands { to, from, how });
            match s {
                StmtKind::Assign(to, Rvalue::Closure { function, captures, arena, .. }) => Some(Does::Closes { to, function, captures, arena }),
                StmtKind::Alloc { dst, kind, arena } => Some(Does::Allocates { to: dst, kind, arena }),
                StmtKind::Intrinsic { dst: Some(to), op: IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake | IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw, .. } => Some(Does::Loads { to }),
                StmtKind::Assign(to, Rvalue::Use(Operand::Copy(from) | Operand::Move(from))) => hands(to, from, How::Use),
                StmtKind::Assign(to, Rvalue::Use(Operand::Reborrow(from))) => hands(to, from, How::Reread),
                StmtKind::Assign(to, Rvalue::Cast(o, _)) => o.place().and_then(|from| hands(to, from, How::Reread)),
                StmtKind::Move { dst, src } => hands(dst, src, How::Move),
                StmtKind::Borrow { dst, src, .. } => hands(dst, src, How::Borrow),
                StmtKind::CopyInto { dst, src, .. } => hands(dst, src, How::CopyInto),
                _ => None,
            }
        }
        let ty = some_ty();
        each_instance(|s, o, o2, d, a| {
            for k in stmts(s, o, o2, d, a, ty) {
                assert_eq!(format!("{:?}", does(&k)), format!("{:?}", old(&k)), "{k:?}");
            }
        });
    }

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

    fn summary_of(source: &str, name: &str) -> BTreeSet<(Src, Dst)> {
        let (all, tcx) = bodies(source);
        stores_of(&all.iter().collect::<Vec<_>>(), &tcx)[name].clone()
    }

    const CLASSES: &str = "class Node { id: i32 }\nclass Inner { n: Node }\nclass Holder { b: Inner }\n";

    #[test]
    fn a_callback_is_kept_unless_it_is_only_called_with_what_the_caller_gave() {
        let node = "class Node { id: i32 }\n";
        // `call` makes `main` reach `f`; only what is reached is specialised.
        let kept = |decls: &str, call: &str| summary_of(&format!("{node}{decls}\nfun main(): i32 {{ val r = {call}\n return 0 }}\n"), "f").contains(&(Src::Arg(0), Dst::Kept));
        let one = "f({ x -> x.id })";
        let two = "f({ x -> x.id }, Node(1))";
        assert!(!kept("fun f(c: (Node) -> i32, n: Node): i32 { val d = move c\n return d(move n) }", two));
        assert!(kept("fun f(c: (Node) -> i32): i32 { val n = Node(7)\n return c(move n) }", one));
        // Handed to a callee nothing is known about.
        assert!(kept("fun f(c: (Node) -> i32, run: ((Node) -> i32) -> i32): i32 { return run(move c) }", "f({ x -> x.id }, { d -> 1 })"));
        assert!(kept("fun g(c: (Node) -> i32): i32 { val n = Node(7)\n return c(move n) }\nfun f(c: (Node) -> i32): i32 { return g(move c) }", one));
        assert!(!kept("fun g(c: (Node) -> i32, n: Node): i32 { return c(move n) }\nfun f(c: (Node) -> i32, n: Node): i32 { return g(move c, move n) }", two));
        // Through a cycle: the least fixed point finds the one use that keeps it.
        assert!(kept("fun g(c: (Node) -> i32, k: i32): i32 { if (k > 0) { return f(move c, k - 1) }\n val n = Node(7)\n return c(move n) }\nfun f(c: (Node) -> i32, k: i32): i32 { return g(move c, k) }", "f({ x -> x.id }, 2)"));
    }

    #[test]
    fn a_reference_brings_no_obligation() {
        let source = "class Node { id: i32 }\nfun same(r: ArenaRef<Node>): ArenaRef<Node> { return r }\nfun main(): i32 { val a: ArenaRef<Node> = Node(1)\n val b = same(a)\n return 0 }\n";
        assert_eq!(summary_of(source, "same"), BTreeSet::new());
    }

    /// The one place that looks at the kind of a reference. No source program tells the two answers apart today: references
    /// are copied by `RefOp` only, which `flow` does not follow.
    #[test]
    fn a_proof_of_the_sink_does_not_depend_on_which_body_is_looked_at_first() {
        let mk = "fun mk(): Holder { return Holder(Inner(Node(0))) }\n";
        for f in [
            "fun f(): Holder { val x = mk()\n x.b = Inner(Node(1))\n return x }\n",
            // Two objects share the arena of `h`.
            "fun f(): Holder { var h = mk()\n h.b = Inner(Node(1))\n h.b = Inner(Node(2))\n val y = h.b\n y.n = Node(7)\n return h }\n",
        ] {
            let (all, tcx) = bodies(&format!("{CLASSES}{f}{mk}fun main(): i32 {{ return f().b.n.id }}\n"));
            let mut order: Vec<&Body> = all.iter().collect();
            for _ in 0..2 {
                let found = stores_of(&order, &tcx);
                assert!(!found["f"].iter().any(|&(s, _)| s == Src::Local), "{f}{:?}", found["f"]);
                order.reverse();
            }
        }
    }

    #[test]
    fn a_result_that_is_never_anchored_counts_against_once_settled() {
        let source = format!("{CLASSES}fun mk(): Holder {{ return mk() }}\nfun f(): Holder {{ val x = mk()\n x.b = Inner(Node(1))\n return x }}\nfun main(): i32 {{ return f().b.n.id }}\n");
        assert!(summary_of(&source, "f").contains(&(Src::Local, Dst::InRet)), "{:?}", summary_of(&source, "f"));
    }

    #[test]
    fn a_wrapper_passes_on_what_a_callback_may_write_below_its_arguments() {
        let source = format!("{CLASSES}class W {{ old: Inner\n young: Node }}\nfun run(f: (W, Node) -> i32, w: W, n: Node): i32 {{ return f(move w, move n) }}\nfun main(): i32 {{ return run({{ w, x -> 1 }}, W(Inner(Node(0)), Node(1)), Node(2)) }}\n");
        assert!(summary_of(&source, "run").contains(&(Src::Arg(2), Dst::Under(1))), "{:?}", summary_of(&source, "run"));
    }

    #[test]
    fn a_reference_itself_brings_no_obligation() {
        let (all, tcx) = bodies("class Node { id: i32 }\nfun f(r: ArenaRef<Node>, n: Node): i32 { return n.id }\nfun main(): i32 { return f(Node(1), Node(2)) }\n");
        let f = all.iter().find(|b| b.name == "f").expect("f");
        let types: Vec<bool> = f.locals.iter().filter(|l| l.kind == LocalKind::Arg).map(|l| obliges(&tcx, l.ty)).collect();
        assert_eq!(types, [false, true]);
    }

    #[test]
    fn what_a_result_holds_is_not_stored_into_the_argument_it_may_be() {
        let source = format!("{CLASSES}fun choose(a: Inner, n: Node, k: i32): Inner {{ if (k == 0) {{ return move a }}\n return Inner(move n) }}\nfun pass(a: Inner, n: Node): i32 {{ val x = choose(move a, move n, 0)\n return x.n.id }}\nfun main(): i32 {{ return pass(Inner(Node(1)), Node(2)) }}\n");
        assert!(summary_of(&source, "pass").iter().all(|&(_, d)| d != Dst::Arg(0)), "{:?}", summary_of(&source, "pass"));
    }

    #[test]
    fn a_callee_that_writes_below_an_argument_reaches_every_level() {
        let source = format!("{CLASSES}class W {{ h: Holder }}\nfun poke(w: &rw W, n: Node) {{ w.h.b.n = move n }}\nfun g(n: Node, top: Inner): i32 {{ var w = W(Holder(move top))\n poke(&rw w, move n)\n return 0 }}\nfun main(): i32 {{ return g(Node(1), Inner(Node(2))) }}\n");
        assert!(summary_of(&source, "g").contains(&(Src::Arg(0), Dst::Arg(1))), "{:?}", summary_of(&source, "g"));
    }

    #[test]
    fn the_home_of_a_variable_is_in_the_sink_only_if_all_it_may_be_is() {
        for (sunk, owner, depths) in [
            (&[true, true][..], false, &[0][..]),
            (&[true, false], false, &[2]),
            (&[], false, &[2]),
            (&[true, false], true, &[0, 2]),
            (&[false], true, &[2]),
            (&[], true, &[2]),
        ] {
            assert_eq!(home_depths(2, sunk, owner), depths, "{sunk:?}, owner {owner}");
        }
    }

    /// What proves that a `Home` or an `ObjectArena` is the result sink: every object that may be there, not one of them,
    /// and nothing that is unknown.
    #[test]
    fn missing_knowledge_is_no_proof_of_the_result_sink() {
        let (all, tcx) = bodies("fun main(): i32 { return 0 }\n");
        let stores = Stores::new();
        let l = Local(1);
        let (sink, home, object) = (ArenaTarget::ResultSink, ArenaTarget::Home(l), ArenaTarget::ObjectArena(l));
        let [proven, unknown, synthetic, homed, inside, called] = [0, 1, 2, 3, 4, 5].map(|i| Obj::Site(9, i));
        let synthetic = match synthetic { Obj::Site(b, _) => Obj::Res(b), o => o };
        let mut cx = Cx::new(&all[0], &stores, &tcx);
        cx.made = HashMap::from([
            (proven, Made::Alloc(&sink)),
            (unknown, Made::Load(l)),
            (synthetic, Made::Call { sink: Some(&sink), callable: false }),
            (homed, Made::Alloc(&home)),
            (inside, Made::Alloc(&object)),
            (called, Made::Call { sink: Some(&sink), callable: false }),
        ]);
        let shared = Obj::Site(9, 6);
        let second = Local(2);
        let elsewhere = ArenaTarget::ObjectArena(second);
        // Two objects in the arena of what one proven object is: the second finds the first proof done, not a cycle.
        let [left, right] = [Obj::Site(9, 7), Obj::Site(9, 8)];
        cx.made.extend([(shared, Made::Alloc(&elsewhere)), (left, Made::Alloc(&object)), (right, Made::Alloc(&object))]);
        let mut f = Facts::default();
        f.may.insert(l, Set::from([proven]));
        f.may.insert(second, Set::from([left, right]));
        assert_eq!(cx.in_sink(&f, shared, &mut HashMap::new()), Some(true));
        // Nothing anchors it yet: open, which counts against only once the summaries have settled.
        f.may.insert(second, Set::from([synthetic]));
        assert_eq!(cx.in_sink(&f, shared, &mut HashMap::new()), None);
        // A proven member beside an open one is open, and two arenas that only name each other are not proven.
        let (third, fourth) = (Local(3), Local(4));
        let (in_third, in_fourth) = (ArenaTarget::ObjectArena(third), ArenaTarget::ObjectArena(fourth));
        let [bare, first, other] = [Obj::Site(9, 9), Obj::Site(9, 10), Obj::Site(9, 11)];
        cx.made.extend([(bare, Made::Alloc(&in_third)), (first, Made::Alloc(&in_fourth)), (other, Made::Alloc(&in_third))]);
        f.may.insert(second, Set::from([left, bare]));
        assert_eq!(cx.in_sink(&f, shared, &mut HashMap::new()), None);
        f.may.insert(third, Set::from([first]));
        f.may.insert(fourth, Set::from([other]));
        assert_eq!(cx.in_sink(&f, bare, &mut HashMap::new()), None);
        for (may, home_is, object_is) in [
            (&[proven][..], true, true),
            (&[proven, unknown], false, false),
            (&[unknown], false, false),
            (&[proven, synthetic], true, true),
            (&[synthetic], false, false),
            (&[proven, Obj::Arg(0)], false, false),
            // A cycle with nothing that anchors it.
            (&[homed, inside], false, false),
            // Where a call put its result says where that object is, not where the home of a variable holding it is.
            (&[called], false, true),
        ] {
            let mut f = Facts::default();
            f.flags.insert(called, FRESH);
            f.may.insert(l, may.iter().copied().collect());
            // Only the point of a call that was not said to make anything stands for nothing.
            assert!(cx.synthetic(&f, synthetic) && !cx.synthetic(&f, unknown) && !cx.synthetic(&f, called));
            assert_eq!(cx.in_sink(&f, homed, &mut HashMap::new()) == Some(true), home_is, "home, {may:?}");
            assert_eq!(cx.in_sink(&f, inside, &mut HashMap::new()) == Some(true), object_is, "object arena, {may:?}");
        }
    }

    /// The statements of `name` that store into a field, as (block, statement, the object's local).
    fn field_stores<'a>(all: &'a [Body], name: &str) -> (&'a Body, Vec<(usize, usize, Local)>) {
        let body = all.iter().find(|b| b.name == name).expect("body");
        let stores = body.blocks.iter().enumerate().flat_map(|(b, block)| block.stmts.iter().enumerate().filter_map(move |(i, s)| match &s.kind {
            StmtKind::Assign(d, _) if fields(d) > 0 => Some((b, i, d.local)),
            _ => None,
        }));
        (body, stores.collect())
    }

    #[test]
    fn via_call_covers_the_stored_result_and_initialisation_ends_at_the_first_read() {
        let (mut all, tcx) = bodies(&format!("{CLASSES}fun mk(n: Node): Inner {{ return Inner(move n) }}\nfun f(): Holder {{ val a = Node(1)\n val other = mk(move a)\n val n = Node(2)\n return Holder(mk(move n)) }}\nfun main(): i32 {{ return f().b.n.id }}\n"));
        let stores = stores_of(&all.iter().collect::<Vec<_>>(), &tcx);
        let (b, si, local) = {
            let (body, found) = field_stores(&all, "f");
            let &(b, si, local) = found.last().expect("the store into the returned Holder");
            let block = &body.blocks[b];
            assert!(returned_construct(body, block, si, local));
            let cx = Cx::new(body, &stores, &tcx);
            let mut facts = cx.facts();
            let StmtKind::Assign(_, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) = &block.stmts[si].kind else { panic!("a copy") };
            let mut value = cx.val(&facts, src);
            let &result = value.iter().find(|o| matches!(o, Obj::Res(_))).expect("the stored value is a call result");
            // Something this body put into the result, and something else that the value may be and that holds things.
            let (stored, other) = (Obj::Site(9, 0), Obj::Site(9, 1));
            facts.holds.entry(result).or_default().insert(stored);
            facts.holds.entry(other).or_default().insert(Obj::Site(9, 2));
            value.insert(other);
            let covered = cx.via_call(&facts, &value);
            assert!(!covered.is_empty() && covered.iter().all(|&(from, to)| from == result && to != stored), "{covered:?}");
            (b, si, local)
        };
        // Once something has read the object, a later store is no initialisation of it.
        let body = all.iter_mut().find(|b| b.name == "f").expect("body");
        let mut read = body.blocks[b].stmts[si].clone();
        read.kind = StmtKind::Assign(Place::local(body.ret), Rvalue::Use(Operand::Copy(Place::local(local))));
        body.blocks[b].stmts.insert(si, read);
        assert_eq!(initialises(body, &body.blocks[b], si + 1, local), None);
    }

    /// The cost of judging, in objects and edges visited: many stores of one graph, and arenas that share and cycle.
    #[test]
    fn judging_shared_and_cyclic_graphs_stays_polynomial() {
        let fan = |n: usize| {
            let mut s = format!("{CLASSES}fun main(): i32 {{ var h = Holder(Inner(Node(0)))\n val top = Node(1)\n val a = Inner(move top)\n");
            for i in 0..n {
                s += &format!(" var x{i} = Holder(Inner(Node({i})))\n x{i}.b = Inner(Node(1))\n");
            }
            s + " return h.b.n.id }\n"
        };
        let shared = |n: usize| {
            let mut s = format!("{CLASSES}fun main(): i32 {{ var h = Holder(Inner(Node(0)))\n var i = 0\n");
            for _ in 0..n {
                s += " h.b.n = Node(1)\n h.b = Inner(Node(2))\n";
            }
            s + " return h.b.n.id }\n"
        };
        let cyclic = |n: usize| {
            let mut s = format!("{CLASSES}fun main(): i32 {{ var h = Holder(Inner(Node(0)))\n var k = Holder(Inner(Node(0)))\n");
            for _ in 0..n {
                s += " h.b = k.b\n k.b = h.b\n";
            }
            s + " return h.b.n.id }\n"
        };
        for (name, shape) in [("fan", &fan as &dyn Fn(usize) -> String), ("shared", &shared), ("cyclic", &cyclic)] {
            let steps = |n: usize| {
                let (all, tcx) = bodies(&shape(n));
                let stores = stores_of(&all.iter().collect::<Vec<_>>(), &tcx);
                STEPS.with(|s| s.set(0));
                check(all.iter().find(|b| b.name == "main").expect("main"), &stores, &tcx);
                STEPS.with(std::cell::Cell::get)
            };
            let (small, big) = (steps(10), steps(20));
            println!("{name}: {small} -> {big}");
            // Stores times the graph they see: at most cubic here, never exponential.
            assert!(big <= 9 * small.max(1), "{name}: {small} -> {big}");
        }
    }

    fn payload_fixture(unit_ty: TyId, fn_ty: TyId, opt_ty: TyId, obj_ty: TyId, stmts: Vec<StmtKind>, extra_blocks: Vec<Block>) -> Body {
        let mk_decl = |ty, kind| LocalDecl { name: None, ty, kind, region: RegionId(0) };
        let locals = vec![
            mk_decl(unit_ty, LocalKind::Return), // _0
            mk_decl(obj_ty, LocalKind::Arg),           // _1 (owner)
            mk_decl(fn_ty, LocalKind::Temp),           // _2 (closure)
            mk_decl(opt_ty, LocalKind::Temp),          // _3 (EnumSlot)
            mk_decl(opt_ty, LocalKind::Temp),          // _4 (copied EnumSlot)
            mk_decl(obj_ty, LocalKind::Temp),          // _5 (capture / other owner)
            mk_decl(fn_ty, LocalKind::Temp),           // _6 (temp closure alias)
            mk_decl(opt_ty, LocalKind::Temp),          // _7 (holder / projection target)
        ];
        let st = |kind| Statement { span: Span::default(), node: None, kind, debug: None, region: RegionId(0) };
        let mut blocks = vec![Block {
            stmts: stmts.into_iter().map(st).collect(),
            term: Some(Terminator { span: Span::default(), node: None, kind: TermKind::Return, region: RegionId(0) }),
        }];
        blocks.extend(extra_blocks);
        Body {
            name: "f".into(),
            locals,
            blocks,
            regions: vec![RegionInfo { parent: None, site: RegionSite::Block, arena: 0 }],
            abi: CallAbi::default(),
            ret: Local(0),
            classes: std::rc::Rc::new(HashMap::new()),
            env_modes: Vec::new(),
            openings: Vec::new(),
        }
    }

    /// Invariant: a closure in `ObjectArena(owner)` is skipped only when it is copyable (no `ByAddress` directly or
    /// in captured callables), goes exclusively through a fresh `EnumSlot` payload, is `CopyInto`'d into the exact
    /// same `ObjectArena(owner)`, and neither alias/slot nor owner escapes or is overwritten before the copy.
    #[test]
    fn copied_payload_requires_copy_into_same_owner_and_clean_lifetime() {
        let (all, tcx) = bodies(
            "class N { id: i32 }\nclass H { cb: () -> i32 }\nclass Q { cb: (() -> i32)? }\nfun put(q: &rw Q, o: N) { q.cb = Some(move (o) { -> o.id }) }\nfun main(): i32 { var q = Q(None)\n put(&rw q, N(1))\n return 0 }\n",
        );
        let put = all.iter().find(|b| b.name == "put").expect("put");
        let (unit_ty, obj_ty, fn_ty, opt_ty) = (put.locals[0].ty, put.locals[2].ty, put.locals[4].ty, put.locals[5].ty);
        let st = |kind| Statement { span: Span::default(), node: None, kind, debug: None, region: RegionId(0) };
        let clos = |dst, modes: Vec<CaptureMode>, caps: Vec<Operand>, owner| {
            StmtKind::Assign(Place::local(dst), Rvalue::Closure { function: "put$closure0".into(), captures: caps, modes, owned_refs: vec![], arena: ArenaTarget::ObjectArena(owner) })
        };
        let alloc_opt = |dst| StmtKind::Alloc { dst: Place::local(dst), kind: AllocKind::EnumSlot { enum_name: "Option<()->i32>".into(), variant: 0 }, arena: ArenaTarget::ObjectArena(Local(1)) };
        let store_opt = |slot, src| StmtKind::Assign(Place { local: slot, proj: vec![Proj::Variant(0), Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place::local(src))));
        let copy_opt = |dst, src, arena| StmtKind::CopyInto { dst: Place::local(dst), src: Place::local(src), arena };
        let run = |stmts: Vec<StmtKind>, extra_blocks: Vec<Block>, site: (u32, u32)| {
            copied_payload_sites(&payload_fixture(unit_ty, fn_ty, opt_ty, obj_ty, stmts, extra_blocks), &tcx, &[0]).contains(&site)
        };
        let base_cap = vec![Operand::Move(Place::local(Local(5)))];
        // 1. Valid `null_fn`-shaped block: accepted.
        let ok = vec![clos(Local(2), vec![CaptureMode::InPlace], base_cap.clone(), Local(1)), alloc_opt(Local(3)), store_opt(Local(3), Local(2)), copy_opt(Local(4), Local(3), ArenaTarget::ObjectArena(Local(1)))];
        assert!(run(ok, vec![], (0, 0)), "valid copied payload");
        // 2. Alias overwritten before payload store: NOT accepted.
        let overwrite = vec![
            clos(Local(2), vec![CaptureMode::InPlace], base_cap.clone(), Local(1)),
            StmtKind::Assign(Place::local(Local(6)), Rvalue::Use(Operand::Copy(Place::local(Local(2))))),
            clos(Local(6), vec![], vec![], Local(1)),
            alloc_opt(Local(3)),
            store_opt(Local(3), Local(6)),
            copy_opt(Local(4), Local(3), ArenaTarget::ObjectArena(Local(1))),
        ];
        assert!(!run(overwrite, vec![], (0, 0)), "overwritten alias");
        // 3. Projection write (field, not payload) into holder then payload: NOT accepted.
        let proj_write = vec![
            clos(Local(2), vec![CaptureMode::InPlace], base_cap.clone(), Local(1)),
            StmtKind::Assign(Place { local: Local(7), proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place::local(Local(2))))),
            alloc_opt(Local(3)),
            store_opt(Local(3), Local(7)),
            copy_opt(Local(4), Local(3), ArenaTarget::ObjectArena(Local(1))),
        ];
        assert!(!run(proj_write, vec![], (0, 0)), "projection write");
        // 4. Dual use of closure after CopyInto: NOT accepted.
        let dual_use = vec![
            clos(Local(2), vec![CaptureMode::InPlace], base_cap.clone(), Local(1)),
            alloc_opt(Local(3)),
            store_opt(Local(3), Local(2)),
            copy_opt(Local(4), Local(3), ArenaTarget::ObjectArena(Local(1))),
            StmtKind::Assign(Place { local: Local(1), proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place::local(Local(2))))),
        ];
        assert!(!run(dual_use, vec![], (0, 0)), "dual use");
        // 5. Missing CopyInto (ef_wr_t shape): NOT accepted.
        let no_copy = vec![
            clos(Local(2), vec![CaptureMode::InPlace], base_cap.clone(), Local(1)),
            alloc_opt(Local(3)),
            store_opt(Local(3), Local(2)),
            StmtKind::Assign(Place { local: Local(1), proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place::local(Local(3))))),
        ];
        assert!(!run(no_copy, vec![], (0, 0)), "missing copy_into");
        // 6. Wrong CopyInto arena (Current and another owner): NOT accepted.
        let wrong_cur = vec![clos(Local(2), vec![CaptureMode::InPlace], base_cap.clone(), Local(1)), alloc_opt(Local(3)), store_opt(Local(3), Local(2)), copy_opt(Local(4), Local(3), ArenaTarget::Current)];
        assert!(!run(wrong_cur, vec![], (0, 0)), "copy_into Current");
        let wrong_owner = vec![clos(Local(2), vec![CaptureMode::InPlace], base_cap.clone(), Local(1)), alloc_opt(Local(3)), store_opt(Local(3), Local(2)), copy_opt(Local(4), Local(3), ArenaTarget::ObjectArena(Local(5)))];
        assert!(!run(wrong_owner, vec![], (0, 0)), "copy_into other owner");
        // 7. ByAddress closure in payload: NOT accepted.
        let by_addr = vec![clos(Local(2), vec![CaptureMode::ByAddress], base_cap.clone(), Local(1)), alloc_opt(Local(3)), store_opt(Local(3), Local(2)), copy_opt(Local(4), Local(3), ArenaTarget::ObjectArena(Local(1)))];
        assert!(!run(by_addr, vec![], (0, 0)), "ByAddress closure");
        // 8. ByAddress closure captured by payload closure: NOT accepted.
        let cap_by_addr = vec![
            StmtKind::Assign(Place::local(Local(6)), Rvalue::Closure { function: "put$closure0".into(), captures: base_cap.clone(), modes: vec![CaptureMode::ByAddress], owned_refs: vec![], arena: ArenaTarget::Current }),
            clos(Local(2), vec![CaptureMode::InPlace], vec![Operand::Move(Place::local(Local(6)))], Local(1)),
            alloc_opt(Local(3)),
            store_opt(Local(3), Local(2)),
            copy_opt(Local(4), Local(3), ArenaTarget::ObjectArena(Local(1))),
        ];
        assert!(!run(cap_by_addr, vec![], (0, 1)), "captured ByAddress closure");
        // 9. Owner overwritten before CopyInto: NOT accepted.
        let owner_redef = vec![
            clos(Local(2), vec![CaptureMode::InPlace], base_cap.clone(), Local(1)),
            alloc_opt(Local(3)),
            store_opt(Local(3), Local(2)),
            StmtKind::Assign(Place::local(Local(1)), Rvalue::Use(Operand::Copy(Place::local(Local(5))))),
            copy_opt(Local(4), Local(3), ArenaTarget::ObjectArena(Local(1))),
        ];
        assert!(!run(owner_redef, vec![], (0, 0)), "owner redefined");
        // 10. Cross-block reference to alias: NOT accepted.
        let cross_use = vec![clos(Local(2), vec![CaptureMode::InPlace], base_cap, Local(1)), alloc_opt(Local(3)), store_opt(Local(3), Local(2)), copy_opt(Local(4), Local(3), ArenaTarget::ObjectArena(Local(1)))];
        let bb1 = Block { stmts: vec![st(StmtKind::Assign(Place::local(Local(6)), Rvalue::Use(Operand::Copy(Place::local(Local(2))))))], term: Some(Terminator { span: Span::default(), node: None, kind: TermKind::Return, region: RegionId(0) }) };
        assert!(!run(cross_use, vec![bb1], (0, 0)), "cross-block alias use");
        // 11. Non-nullable user enum stored directly into a DIFFERENT owner's field: NOT accepted.
        let wrong_owner_body = payload_fixture(
            unit_ty,
            fn_ty,
            obj_ty, // non-nullable placeholder slot type for `!tcx.is_nullable`
            obj_ty,
            vec![
                clos(Local(2), vec![CaptureMode::InPlace], vec![Operand::Move(Place::local(Local(5)))], Local(1)),
                StmtKind::Alloc { dst: Place::local(Local(3)), kind: AllocKind::EnumSlot { enum_name: "E".into(), variant: 0 }, arena: ArenaTarget::ObjectArena(Local(1)) },
                store_opt(Local(3), Local(2)),
                StmtKind::Assign(Place { local: Local(5), proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place::local(Local(3))))),
            ],
            vec![],
        );
        assert!(!copied_payload_sites(&wrong_owner_body, &tcx, &[0]).contains(&(0, 0)), "wrong owner direct enum store");
    }

    /// Invariant: removing the blanket `CopyInto` skip in Rule 3 refuses both a `ByAddress` closure (whose
    /// `copy_closure_into` copies only the handle) and a closure copied into a shorter-lived arena (`Current`).
    #[test]
    fn copy_into_does_not_excuse_unproven_callable_capture() {
        let (all, tcx) = bodies("class N { id: i32 }\nclass H { cb: () -> i32 }\nfun f(h: H, o: N, c: () -> i32): i32 { return 0 }\nfun main(): i32 { return f(H({ -> 1 }), N(1), { -> 1 }) }\n");
        let f = all.iter().find(|b| b.name == "f").expect("f");
        let (unit_ty, h_ty, n_ty, fn_ty) = (f.locals[0].ty, f.locals[1].ty, f.locals[2].ty, f.locals[3].ty);
        let mk_decl = |name: Option<&str>, ty, kind, region| LocalDecl { name: name.map(str::to_string), ty, kind, region };
        let st = |kind, region| Statement { span: Span::new(1, 2), node: None, kind, debug: None, region };
        let build = |mode: CaptureMode, copy_arena: ArenaTarget| Body {
            name: "t".into(),
            locals: vec![
                mk_decl(None, unit_ty, LocalKind::Return, RegionId(0)), // _0
                mk_decl(Some("h"), h_ty, LocalKind::Arg, RegionId(0)),        // _1
                mk_decl(Some("n"), n_ty, LocalKind::Val, RegionId(1)),        // _2
                mk_decl(Some("t"), fn_ty, LocalKind::Temp, RegionId(1)),      // _3
                mk_decl(Some("u"), fn_ty, LocalKind::Temp, RegionId(1)),      // _4
                mk_decl(None, fn_ty, LocalKind::Temp, RegionId(1)),           // _5
            ],
            blocks: vec![Block {
                stmts: vec![
                    st(StmtKind::RegionEnter(RegionId(0)), RegionId(0)),
                    st(StmtKind::RegionEnter(RegionId(1)), RegionId(1)),
                    st(StmtKind::Alloc { dst: Place::local(Local(2)), kind: AllocKind::Object { class: "N".into() }, arena: ArenaTarget::Current }, RegionId(1)),
                    st(StmtKind::Assign(Place::local(Local(3)), Rvalue::Closure { function: "g".into(), captures: vec![Operand::Copy(Place::local(Local(2)))], modes: vec![mode], owned_refs: vec![], arena: ArenaTarget::Current }), RegionId(1)),
                    st(StmtKind::CopyInto { dst: Place::local(Local(4)), src: Place::local(Local(3)), arena: copy_arena }, RegionId(1)),
                    st(StmtKind::Assign(Place::local(Local(5)), Rvalue::Closure { function: "wrap".into(), captures: vec![Operand::Copy(Place::local(Local(4)))], modes: vec![CaptureMode::InPlace], owned_refs: vec![], arena: ArenaTarget::ObjectArena(Local(1)) }), RegionId(1)),
                    st(StmtKind::RegionExit(RegionId(1)), RegionId(1)),
                    st(StmtKind::RegionExit(RegionId(0)), RegionId(0)),
                ],
                term: Some(Terminator { span: Span::new(1, 2), node: None, kind: TermKind::Return, region: RegionId(0) }),
            }],
            regions: vec![
                RegionInfo { parent: None, site: RegionSite::Block, arena: 0 },
                RegionInfo { parent: Some(RegionId(0)), site: RegionSite::IfThen, arena: 1 },
            ],
            abi: CallAbi::default(),
            ret: Local(0),
            classes: std::rc::Rc::new(HashMap::new()),
            env_modes: Vec::new(),
            openings: Vec::new(),
        };
        let stores = Stores::new();
        for (label, mode, arena) in [
            ("ByAddress into r0", CaptureMode::ByAddress, ArenaTarget::Region(RegionId(0))),
            ("InPlace into Current", CaptureMode::InPlace, ArenaTarget::Current),
        ] {
            let errs = check(&build(mode, arena), &stores, &tcx);
            assert!(errs.iter().any(|(_, m)| m.contains("is freed before the value that stores it")), "{label}: {errs:?}");
        }
    }

    /// Scaling check for `copied_payload_sites` at N = 100, 1000, 10000 across unique temps,
    /// reused `Temp` in one block (previously quadratic in `ids.retain`), and N-block CFG.
    #[test]
    fn copied_payload_scales_linearly() {
        let (all, tcx) = bodies("class N { id: i32 }\nclass Q { cb: (() -> i32)? }\nfun put(q: &rw Q, o: N) { q.cb = Some(move (o) { -> o.id }) }\nfun main(): i32 { var q = Q(None)\n put(&rw q, N(1))\n return 0 }\n");
        let put = all.iter().find(|b| b.name == "put").expect("put");
        let (unit_ty, obj_ty, fn_ty, opt_ty) = (put.locals[0].ty, put.locals[2].ty, put.locals[4].ty, put.locals[5].ty);
        let mk_decl = |ty, kind| LocalDecl { name: None, ty, kind, region: RegionId(0) };
        let st = |kind| Statement { span: Span::default(), node: None, kind, debug: None, region: RegionId(0) };
        let push_group = |stmts: &mut Vec<Statement>, c: Local, s: Local, cp: Local| {
            stmts.push(st(StmtKind::Assign(Place::local(c), Rvalue::Closure { function: "put$closure0".into(), captures: vec![Operand::Copy(Place::local(Local(2)))], modes: vec![CaptureMode::InPlace], owned_refs: vec![], arena: ArenaTarget::ObjectArena(Local(1)) })));
            stmts.push(st(StmtKind::Alloc { dst: Place::local(s), kind: AllocKind::EnumSlot { enum_name: "Option<()->i32>".into(), variant: 0 }, arena: ArenaTarget::ObjectArena(Local(1)) }));
            stmts.push(st(StmtKind::Assign(Place { local: s, proj: vec![Proj::Variant(0), Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place::local(c))))));
            stmts.push(st(StmtKind::CopyInto { dst: Place::local(cp), src: Place::local(s), arena: ArenaTarget::ObjectArena(Local(1)) }));
        };
        let make_body = |scenario: &str, n: usize| {
            let mut locals = vec![mk_decl(unit_ty, LocalKind::Return), mk_decl(obj_ty, LocalKind::Arg), mk_decl(obj_ty, LocalKind::Temp)];
            let (blocks, oa_blocks): (Vec<Block>, Vec<usize>) = if scenario == "multi_block" {
                let mut blocks = Vec::with_capacity(n);
                for bi in 0..n {
                    let (c, s, cp) = (Local(locals.len() as u32), Local(locals.len() as u32 + 1), Local(locals.len() as u32 + 2));
                    locals.extend([mk_decl(fn_ty, LocalKind::Temp), mk_decl(opt_ty, LocalKind::Temp), mk_decl(opt_ty, LocalKind::Temp)]);
                    let mut stmts = Vec::with_capacity(4);
                    push_group(&mut stmts, c, s, cp);
                    let kind = if bi + 1 < n { TermKind::Goto(BlockId((bi + 1) as u32)) } else { TermKind::Return };
                    blocks.push(Block { stmts, term: Some(Terminator { span: Span::default(), node: None, kind, region: RegionId(0) }) });
                }
                (blocks, (0..n).collect())
            } else {
                let mut stmts = Vec::with_capacity(4 * n);
                let shared_c = (scenario == "shared_local").then(|| {
                    let c = Local(locals.len() as u32);
                    locals.push(mk_decl(fn_ty, LocalKind::Temp));
                    c
                });
                for _ in 0..n {
                    let c = shared_c.unwrap_or_else(|| {
                        let c = Local(locals.len() as u32);
                        locals.push(mk_decl(fn_ty, LocalKind::Temp));
                        c
                    });
                    let (s, cp) = (Local(locals.len() as u32), Local(locals.len() as u32 + 1));
                    locals.extend([mk_decl(opt_ty, LocalKind::Temp), mk_decl(opt_ty, LocalKind::Temp)]);
                    push_group(&mut stmts, c, s, cp);
                }
                (vec![Block { stmts, term: Some(Terminator { span: Span::default(), node: None, kind: TermKind::Return, region: RegionId(0) }) }], vec![0])
            };
            let body = Body {
                name: "scale".into(),
                locals,
                blocks,
                regions: vec![RegionInfo { parent: None, site: RegionSite::Block, arena: 0 }],
                abi: CallAbi::default(),
                ret: Local(0),
                classes: std::rc::Rc::new(HashMap::new()),
                env_modes: Vec::new(),
                openings: Vec::new(),
            };
            (body, oa_blocks)
        };
        for scenario in ["unique_temps", "shared_local", "multi_block"] {
            let mut results = Vec::new();
            for n in [100usize, 1_000, 10_000] {
                let (body, oa_blocks) = make_body(scenario, n);
                PAYLOAD_CALLS.with(|c| c.set(0));
                PAYLOAD_VISITS.with(|v| v.set(0));
                PAYLOAD_WATCH_OPS.with(|w| w.set(0));
                let t0 = std::time::Instant::now();
                let got = copied_payload_sites(&body, &tcx, &oa_blocks);
                let us = t0.elapsed().as_micros();
                let calls = PAYLOAD_CALLS.with(std::cell::Cell::get);
                let visits = PAYLOAD_VISITS.with(std::cell::Cell::get);
                let watch_ops = PAYLOAD_WATCH_OPS.with(std::cell::Cell::get);
                assert_eq!(got.len(), n, "{scenario} N={n}");
                assert_eq!(calls, 1, "{scenario} N={n}");
                println!("payload_scale {scenario} N={n}: calls={calls} visits={visits} watch_ops={watch_ops} time_us={us}");
                results.push((n, visits, watch_ops, us));
            }
            assert!(results[1].1 <= 12 * results[0].1 && results[2].1 <= 12 * results[1].1, "{scenario} visits: {results:?}");
            assert!(results[1].2 <= 12 * results[0].2 && results[2].2 <= 12 * results[1].2, "{scenario} watch_ops: {results:?}");
        }
    }
}
