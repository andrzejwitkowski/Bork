//! #630: the arena a dynamic holder gets anyway is made at its first member and takes the members too: the environments of
//! its closures and the objects they captured. Decided once, from the settled state; the fixed point reads nothing of this.
//!
//! A group is refused by anything not accounted for: no proof leaves every object where it was, never a new error.

use std::collections::{HashMap, HashSet};

use super::State;
use crate::defs::DefId;
use crate::hir::{CaptureMode, NodeId};
use crate::mir::body::*;
use crate::mir::event::{ArenaEvent, Callee, Event, LeaseOp, Of, ObserveEvent, Slot, Src, WriteKind};
use crate::region_walk::RegionSite;
use crate::ty::{TyCtx, TyId};

/// Where an instruction stands: block and statement; the terminator and its edges come after the statements.
type At = (usize, usize);

/// What one class allows.
#[derive(Default)]
struct Shape {
    /// Every field is a scalar, so an object of it may be a member.
    scalar: bool,
    /// Its closure fields, if it may be a holder: at least one, and no field takes an object by its handle.
    closures: HashSet<u32>,
}

enum Kind<'a> {
    /// A dynamic, program-lived object of `class`; `filled`: the closure fields a member or a constant closure went into.
    Holder { class: &'a str, def: DefId, filled: HashSet<u32> },
    Object,
    /// A literal that captures.
    Closure { function: &'a str, captures: &'a [Operand], modes: &'a [CaptureMode] },
    /// A literal without captures is a constant: a value a field may take, in no group.
    Free,
}

struct Record<'a> {
    node: NodeId,
    kind: Kind<'a>,
    at: At,
    region: RegionId,
    /// Where the neutral MIR allocates it.
    arena: &'a ArenaTarget,
    /// The members it takes, one entry per time: an object taken twice has two consumers.
    children: Vec<usize>,
    consumers: u32,
    consumer: usize,
    bad: bool,
    /// Settled by `judge`: whether the record and all it takes may be in a group, the first opening among them with the
    /// record made there, and whether an object is among them.
    ok: bool,
    first: (usize, usize),
    has_object: bool,
}

/// A local that names a record as a whole. `callee`: a temporary a call is made through, so nothing else may mention it.
#[derive(Clone, Copy)]
struct Name {
    record: usize,
    def: At,
    callee: bool,
}

/// What is known of one body.
struct Found<'a> {
    body: &'a Body,
    records: Vec<Record<'a>>,
    names: HashMap<Local, Name>,
    /// The temporary of each holder: what the construct writes its fields through.
    holders: HashMap<Local, usize>,
    /// The index in `openings` of each record's node; of a node chosen twice, none.
    opened: HashMap<NodeId, Option<usize>>,
}

impl<'a> Found<'a> {
    fn open(&self, node: NodeId) -> Option<(usize, &'a Opening)> {
        let at = self.opened.get(&node).copied().flatten()?;
        Some((at, &self.body.openings[at]))
    }
}

/// Which object or closure literal goes into which holder's arena; a holder that takes any maps to itself.
pub(super) fn together(bodies: &[Body], tcx: &TyCtx, st: &State) -> HashMap<NodeId, NodeId> {
    let mut group = HashMap::new();
    if st.closure_bodies.is_empty() {
        return group;
    }
    let mut shapes: HashMap<&str, Shape> = HashMap::new();
    let mut found = Vec::new();
    for body in bodies {
        if !body.openings.iter().any(|o| st.dynamic.contains(&o.node) && st.program.contains(&o.node)) {
            continue;
        }
        let mut f = define(body, tcx, st, &mut shapes);
        consumers(&mut f, &shapes);
        judge(&mut f, tcx, &shapes);
        found.push(f);
    }
    leaks(bodies, tcx, st, &mut found, &shapes);
    for f in &found {
        accept(f, st, &mut group);
    }
    group
}

/// The events of one statement or terminator, in `events`.
fn collect<'a>(events: &mut Vec<Event<'a>>, of: impl FnOnce(&mut dyn FnMut(Event<'a>))) {
    events.clear();
    of(&mut |e| events.push(e));
    count!(plan_together, events.len() + 1);
}

/// Every instruction of `body` with its events, the edges of a terminator each as one.
fn instructions<'a>(body: &'a Body, mut f: impl FnMut(At, RegionId, Option<NodeId>, &[Event<'a>])) {
    let mut events = Vec::new();
    for (b, block) in body.blocks.iter().enumerate() {
        for (i, s) in block.stmts.iter().enumerate() {
            collect(&mut events, |push| s.kind.events(&mut |e| push(e)));
            f((b, i), s.region, s.node, &events);
        }
        let Some(term) = &block.term else { continue };
        let after = block.stmts.len();
        collect(&mut events, |push| term.kind.events(&mut |e| push(e)));
        f((b, after), term.region, term.node, &events);
        for edge in 0..term.kind.edge_count() {
            collect(&mut events, |push| term.kind.edge_events(edge, &mut |e| push(e)));
            f((b, after + 1 + edge), term.region, term.node, &events);
        }
    }
}

/// The write of a value into a place that an instruction ends with.
fn write_of<'a>(events: &[Event<'a>]) -> Option<(&'a Place, Option<Src<'a>>, WriteKind<'a>)> {
    events.iter().rev().find_map(|e| match *e {
        Event::Write { to: Slot::Place(to), from, kind } => Some((to, from, kind)),
        _ => None,
    })
}

/// The bare place a plain `Copy` or `Move` reads: the one form that hands on a value as it is.
fn handed_on(from: Option<Src<'_>>) -> Option<&Place> {
    match from {
        Some(Src::Op(Operand::Copy(p) | Operand::Move(p))) if p.is_bare() => Some(p),
        _ => None,
    }
}

/// The whole mentions of tracked values in one instruction that its call does not account for go to `pending`; what nothing
/// can account for goes to `bad`. The caller settles the rest by the write of the instruction. `of_place` names the tracked
/// value a place names as a whole, `of_local` the one a local names.
fn scan<'a>(events: &[Event<'a>], of_place: impl Fn(&Place) -> Option<usize>, of_local: impl Fn(Local) -> Option<usize>, pending: &mut Vec<(usize, &'a Place)>, bad: &mut impl FnMut(usize)) {
    pending.clear();
    let mut lost = |l: Local| of_local(l).into_iter().for_each(&mut *bad);
    for e in events {
        match *e {
            Event::Read { from, depth: _ } | Event::Consume { from, depth: _ } => match from {
                Src::Op(o) => pending.extend(o.place().and_then(|p| of_place(p).map(|i| (i, p)))),
                Src::Place(p) => pending.extend(of_place(p).map(|i| (i, p))),
                Src::Cell(c) => [Some(c.buf), at_operand(c.at)].into_iter().flatten().filter_map(Operand::place).for_each(|p| lost(p.local)),
                Src::Ret => {}
            },
            Event::Write { to, from: _, kind: _ } => match to {
                Slot::Cell(c) => [Some(c.buf), at_operand(c.at)].into_iter().flatten().filter_map(Operand::place).for_each(|p| lost(p.local)),
                Slot::Contents(p) => lost(p.local),
                Slot::Place(_) | Slot::Local(_) | Slot::Env(_) => {}
            },
            // The address of a variable in an environment is no copy of the value.
            Event::Expose { capture, function: _, index: _, home: _ } => capture.place().into_iter().for_each(|p| lost(p.local)),
            Event::Arena(ArenaEvent::Name(ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l))) => lost(*l),
            Event::Arena(_) | Event::Nothing(_) => {}
            Event::Lease(op, _) => {
                let mut slot = |s: Slot<'_>| match s {
                    Slot::Place(p) | Slot::Contents(p) => lost(p.local),
                    Slot::Local(l) => lost(l),
                    Slot::Cell(_) | Slot::Env(_) => {}
                };
                match op {
                    LeaseOp::Link { to } => slot(to),
                    LeaseOp::Unlink { of, by: _ } => match of {
                        Of::Emptied(s) | Of::Previous(s) => slot(s),
                        Of::Value(v) => v.place().into_iter().for_each(|p| slot(Slot::Place(p))),
                    },
                    LeaseOp::Move { from, to } => {
                        match from {
                            Of::Emptied(s) | Of::Previous(s) => slot(s),
                            Of::Value(v) => v.place().into_iter().for_each(|p| slot(Slot::Place(p))),
                        }
                        slot(to);
                    }
                    LeaseOp::Register { slot: s, glue: _ } | LeaseOp::Root { slot: s } => slot(s),
                }
            }
            Event::Observe(ObserveEvent::Take(l) | ObserveEvent::Register(l) | ObserveEvent::Release(l)) => lost(l),
            // A call takes what it calls; its arguments have reads of their own.
            Event::Invoke { callee, args: _, hidden: _, dest: _ } => {
                if let Callee::Value(Operand::Copy(c) | Operand::Move(c)) = callee {
                    cancel(pending, c);
                }
            }
        }
    }
}

/// Takes one mention of `place` off `pending`.
fn cancel(pending: &mut Vec<(usize, &Place)>, place: &Place) {
    count!(plan_together, pending.len());
    if let Some(i) = pending.iter().rposition(|(_, p)| *p == place) {
        pending.swap_remove(i);
    }
}

fn at_operand<'a>(at: crate::mir::event::At<'a>) -> Option<&'a Operand> {
    use crate::mir::event::At;
    match at {
        At::Index(o) | At::Lend(o) => Some(o),
        At::All | At::Next => None,
    }
}

fn shape<'a, 's>(shapes: &'s mut HashMap<&'a str, Shape>, body: &Body, tcx: &TyCtx, class: &'a str) -> &'s Shape {
    shapes.entry(class).or_insert_with(|| {
        let Some(fields) = body.classes.get(class) else { return Shape::default() };
        count!(plan_together, fields.len() + 1);
        let takes_handle = |t: TyId| tcx.is_nullable(t) || tcx.class_def(t).is_some() || tcx.enum_args(t).is_some() || tcx.is_vec(t);
        let closures = if fields.iter().any(|t| takes_handle(*t)) { HashSet::new() } else { (0..).zip(fields).filter(|(_, t)| tcx.is_callable(**t)).map(|(i, _)| i).collect() };
        Shape { scalar: fields.iter().all(|t| tcx.is_trivially_copy(*t)), closures }
    })
}

/// First walk: the records and the locals that name them.
fn define<'a>(body: &'a Body, tcx: &TyCtx, st: &State, shapes: &mut HashMap<&'a str, Shape>) -> Found<'a> {
    let mut opened: HashMap<NodeId, Option<usize>> = HashMap::with_capacity(body.openings.len());
    for (i, o) in body.openings.iter().enumerate() {
        opened.entry(o.node).and_modify(|at| *at = None).or_insert(Some(i));
    }
    let mut f = Found { body, records: Vec::new(), names: HashMap::new(), holders: HashMap::new(), opened };
    instructions(body, |at, region, node, events| {
        let Some((to, from, kind)) = write_of(events).filter(|(to, ..)| to.is_bare()) else { return };
        let decl = &body.locals[to.local.0 as usize];
        let made = match (kind, node) {
            (WriteKind::Alloc { kind: AllocKind::Object { class }, arena }, Some(node)) => {
                let dynamic = (st.dynamic.contains(&node), st.program.contains(&node));
                let shape = shape(shapes, body, tcx, class);
                match tcx.class_def(decl.ty) {
                    Some(def) if dynamic == (true, true) && !shape.closures.is_empty() => {
                        f.holders.insert(to.local, f.records.len());
                        Some((Kind::Holder { class, def, filled: HashSet::new() }, node, arena))
                    }
                    Some(_) if dynamic == (false, false) && shape.scalar => Some((Kind::Object, node, arena)),
                    _ => None,
                }
            }
            (WriteKind::Env { function, captures, arena }, Some(node)) => {
                let modes = match &body.blocks[at.0].stmts[at.1].kind {
                    StmtKind::Assign(_, Rvalue::Closure { modes, .. }) => &modes[..],
                    _ => &[],
                };
                let kind = if captures.is_empty() { Kind::Free } else { Kind::Closure { function, captures, modes } };
                Some((kind, node, arena))
            }
            (WriteKind::Assign, _) => {
                let source = handed_on(from).and_then(|s| f.names.get(&s.local)).copied();
                // A `val` is another name; a temporary is one a call is made through.
                let callee = match (source, decl.kind) {
                    (Some(s), LocalKind::Val) if !s.callee => Some(false),
                    (Some(s), LocalKind::Temp) if !s.callee && matches!(f.records[s.record].kind, Kind::Closure { .. } | Kind::Free) => Some(true),
                    _ => None,
                };
                if let (Some(s), Some(callee)) = (source, callee) {
                    count!(plan_together, 1);
                    f.names.entry(to.local).or_insert(Name { record: s.record, def: at, callee });
                }
                None
            }
            _ => None,
        };
        if let Some((kind, node, arena)) = made {
            if !matches!(kind, Kind::Holder { .. }) {
                f.names.entry(to.local).or_insert(Name { record: f.records.len(), def: at, callee: false });
            }
            f.records.push(Record { node, kind, at, region, arena, children: Vec::new(), consumers: 0, consumer: 0, bad: false, ok: false, first: (usize::MAX, 0), has_object: false });
        }
    });
    f
}

/// Second walk: who takes each member, and every mention that nothing accounts for (plan §7.1).
fn consumers(f: &mut Found<'_>, shapes: &HashMap<&str, Shape>) {
    let (body, mut pending) = (f.body, Vec::new());
    let mut spoiled = Vec::new();
    instructions(body, |at, _, _, events| {
        let Found { records, names, holders, .. } = f;
        let named = |l: Local| names.get(&l).map(|n| n.record);
        scan(events, |p| if p.is_deref_only() { named(p.local) } else { None }, named, &mut pending, &mut |r| spoiled.push(r));
        for e in events {
            // A second write of a name, whatever it writes.
            let local = match *e {
                Event::Write { to: Slot::Place(p), .. } if p.is_deref_only() => p.local,
                Event::Write { to: Slot::Local(l), .. } => l,
                _ => continue,
            };
            if let Some(n) = names.get(&local).filter(|n| n.def != at) {
                spoiled.push(n.record);
            }
        }
        let write = write_of(events);
        match write {
            Some((to, _, WriteKind::Env { .. })) => {
                if let Some(maker) = names.get(&to.local).filter(|n| to.is_bare() && n.def == at).map(|n| n.record) {
                    // The environment reads what it captures and nothing else, so each mention is one capture.
                    pending.retain(|(r, p)| {
                        let via_callee = names.get(&p.local).is_some_and(|n| n.callee);
                        // A constant closure is no member.
                        if !via_callee && !matches!(records[*r].kind, Kind::Free) {
                            take(records, maker, *r);
                        }
                        via_callee
                    });
                }
            }
            Some((to, from, kind)) => {
                let source = matches!(kind, WriteKind::Assign).then(|| handed_on(from)).flatten().and_then(|s| names.get(&s.local).map(|n| (s, *n)));
                // A field of a holder, written by its construct.
                let field = holders.get(&to.local).and_then(|&h| match (&records[h].kind, &to.proj[..]) {
                    (Kind::Holder { class, .. }, [Proj::Field(i)]) if records[h].at.0 == at.0 && shapes[class].closures.contains(i) => Some((h, *i)),
                    _ => None,
                });
                let accounted = source.filter(|(_, n)| !n.callee).is_some_and(|(s, name)| {
                    // Another `val` name or the temporary a call is made through; else a closure field of a holder, once.
                    let alias = to.is_bare() && names.get(&to.local).is_some_and(|n| n.def == at && n.record == name.record);
                    let handed = alias || field.is_some_and(|(h, i)| fill(records, h, i, name.record));
                    if handed {
                        cancel(&mut pending, s);
                    }
                    handed
                });
                // A closure field given anything else is no holder's.
                if let Some((h, _)) = field.filter(|_| !accounted) {
                    spoiled.push(h);
                }
            }
            None => {}
        }
        spoiled.extend(pending.drain(..).map(|(r, _)| r));
        for r in spoiled.drain(..) {
            records[r].bad = true;
        }
    });
}

/// Puts `value` into closure field `field` of holder `holder`, which is the construct's write if the field is still empty.
fn fill(records: &mut [Record<'_>], holder: usize, field: u32, value: usize) -> bool {
    let Kind::Holder { filled, .. } = &mut records[holder].kind else { return false };
    if !filled.insert(field) {
        return false;
    }
    if !matches!(records[value].kind, Kind::Free) {
        take(records, holder, value);
    }
    true
}

fn take(records: &mut [Record<'_>], maker: usize, member: usize) {
    count!(plan_together, 1);
    records[member].consumers += 1;
    records[member].consumer = maker;
    records[maker].children.push(member);
}

/// Third phase: what each record allows, members before what takes them (plan §5, W1, W2, W4, W5).
fn judge(f: &mut Found<'_>, tcx: &TyCtx, shapes: &HashMap<&str, Shape>) {
    for i in 0..f.records.len() {
        let r = &f.records[i];
        count!(plan_together, 1);
        let opening = f.open(r.node);
        let holder = matches!(r.kind, Kind::Holder { .. });
        let mut ok = !r.bad && opening.is_some_and(|(_, o)| o.block.0 as usize == r.at.0 && (!holder || o.within.is_none()));
        let mut first = (opening.map_or(usize::MAX, |(at, _)| at), i);
        let mut has_object = matches!(r.kind, Kind::Object);
        for &c in &r.children {
            count!(plan_together, 1);
            let member = &f.records[c];
            // A member is made before what takes it; one out of that order is in another block.
            ok &= c < i && member.ok && member.consumers == 1 && member.at.0 == r.at.0 && member.region == r.region;
            // Only a literal written into a field of the holder is inside a construct.
            ok &= f.open(member.node).is_some_and(|(_, o)| o.within.is_none() || (holder && o.within == Some(r.node)));
            first = first.min(member.first);
            has_object |= member.has_object;
        }
        ok &= match &r.kind {
            Kind::Holder { class, filled, .. } => filled.len() == shapes[class].closures.len(),
            Kind::Closure { captures, modes, .. } => {
                let local = |c: &Operand| c.place().filter(|p| p.is_bare()).map(|p| f.body.locals[p.local.0 as usize].ty);
                let taken = captures.iter().filter(|c| !matches!(c, Operand::Const(_)) && !local(c).is_some_and(|t| tcx.is_trivially_copy(t))).count();
                modes.len() == captures.len() && modes.iter().all(|m| matches!(m, CaptureMode::ByValue | CaptureMode::InPlace)) && taken == r.children.len()
            }
            Kind::Object | Kind::Free => true,
        };
        let r = &mut f.records[i];
        (r.ok, r.first, r.has_object) = (ok, first, has_object);
    }
}

/// W7 (plan §7.2): an environment with an object in it must not be copied, since the copy keeps the object's arena from where
/// it goes. Refuses the holders whose closure field is read as a value anywhere in the program, by the definition of the class,
/// and those with a closure body that hands on what it captured.
fn leaks<'a>(bodies: &'a [Body], tcx: &TyCtx, st: &State, found: &mut [Found<'a>], shapes: &HashMap<&str, Shape>) {
    // By the definition of the class, so what any grouped instance of it has as a closure field; each instance is added once.
    let mut classes: HashMap<DefId, HashSet<u32>> = HashMap::new();
    let mut added: HashSet<&str> = HashSet::new();
    // For a closure body of a group: each parameter that took a member, whether that is a closure, and the holder.
    let mut watched: HashMap<usize, Vec<(Local, bool, (usize, usize))>> = HashMap::new();
    let mut refused: Vec<(usize, usize)> = Vec::new();
    for (k, f) in found.iter().enumerate() {
        for (h, r) in f.records.iter().enumerate() {
            let Kind::Holder { class, def, .. } = &r.kind else { continue };
            if !(r.ok && r.has_object) {
                continue;
            }
            if added.insert(class) {
                count!(plan_together, shapes[class].closures.len());
                classes.entry(*def).or_default().extend(&shapes[class].closures);
            }
            let mut work = r.children.clone();
            while let Some(m) = work.pop() {
                count!(plan_together, 1);
                work.extend(&f.records[m].children);
                let Kind::Closure { function, captures, .. } = &f.records[m].kind else { continue };
                let Some(body) = st.ids.get(*function).copied().flatten() else {
                    refused.push((k, h));
                    continue;
                };
                for (param, c) in (1u32..).map(Local).zip(captures.iter()) {
                    if let Some(taken) = c.place().and_then(|p| f.names.get(&p.local)) {
                        let closure = matches!(f.records[taken.record].kind, Kind::Closure { .. } | Kind::Free);
                        watched.entry(body).or_default().push((param, closure, (k, h)));
                    }
                }
            }
        }
    }
    if classes.is_empty() {
        return;
    }
    let order: Vec<DefId> = classes.keys().copied().collect();
    let closure_fields = ClosureFields {
        any: classes.values().flat_map(|c| c.iter().copied()).collect(),
        of: order.iter().enumerate().map(|(i, d)| (*d, (i, &classes[d]))).collect(),
    };
    // By the number of each class; the last one stands for a place of no known type, and so for every class.
    let mut leaked = vec![false; order.len() + 1];
    for (b, body) in bodies.iter().enumerate() {
        let params = watched.get(&b).map_or(&[][..], |w| &w[..]);
        refused.extend(leaked_by(body, tcx, &closure_fields, params, &mut leaked));
    }
    let leaked: HashSet<DefId> = order.iter().zip(&leaked).filter(|(_, l)| **l || leaked[order.len()]).map(|(d, _)| *d).collect();
    for r in found.iter_mut().flat_map(|f| &mut f.records) {
        if let Kind::Holder { def, .. } = &r.kind {
            r.ok &= !(r.has_object && leaked.contains(def));
        }
    }
    for (k, h) in refused {
        found[k].records[h].ok = false;
    }
}

/// The closure fields of the classes W7 watches: every field index that is one somewhere, and per class its number and its own.
struct ClosureFields<'a> {
    any: HashSet<u32>,
    of: HashMap<DefId, (usize, &'a HashSet<u32>)>,
}

/// The reads of one body that W7 refuses: closure fields go to `leaked`, and the holders of `params` this body does more
/// with than it may are returned.
fn leaked_by<'a>(body: &'a Body, tcx: &TyCtx, closure_fields: &ClosureFields<'_>, params: &[(Local, bool, (usize, usize))], leaked: &mut [bool]) -> Vec<(usize, usize)> {
    // Tracked values: the classes by their numbers, "a field of no known type" after them, then the parameters.
    let first_param = leaked.len();
    let param = |item: usize| item.checked_sub(first_param).map(|i| params[i]);
    let mut names: HashMap<Local, Name> = params.iter().enumerate().map(|(i, p)| (p.0, Name { record: first_param + i, def: (usize::MAX, 0), callee: false })).collect();
    let field_of = |p: &Place| -> Option<usize> {
        let (Some(Proj::Field(i)), base) = (p.proj.last(), &p.proj[..p.proj.len().saturating_sub(1)]) else { return None };
        if !closure_fields.any.contains(i) || matches!(base.last(), Some(Proj::Variant(_))) {
            return None;
        }
        match typed(body, tcx, p.local, base) {
            Some(t) => {
                let (number, own) = closure_fields.of.get(&tcx.class_def(tcx.deref_ty(t))?)?;
                // Another instance of the class may hold a scalar at this index, which is no read of a closure.
                let closure = own.contains(i) && typed(body, tcx, p.local, &p.proj).is_none_or(|f| tcx.is_callable(tcx.base(f)));
                closure.then_some(*number)
            }
            None => Some(first_param - 1),
        }
    };
    // A copy of a closure into a temporary is a way to call it.
    instructions(body, |at, _, _, events| {
        let Some((to, from, WriteKind::Assign)) = write_of(events) else { return };
        let Some(source) = from.and_then(Src::place).filter(|_| to.is_bare() && body.locals[to.local.0 as usize].kind == LocalKind::Temp) else { return };
        let item = match names.get(&source.local) {
            Some(n) if !n.callee && source.is_bare() && param(n.record).is_some_and(|p| p.1) => Some(n.record),
            _ => field_of(source),
        };
        if let Some(item) = item {
            names.insert(to.local, Name { record: item, def: at, callee: true });
        }
    });
    let mut refused = Vec::new();
    let (mut pending, mut bad) = (Vec::new(), Vec::new());
    instructions(body, |at, _, _, events| {
        // The mentions are of a parameter, of a callee temporary, or of a closure field.
        let mut of_field: Vec<(usize, &Place)> = Vec::new();
        for e in events {
            if let Event::Read { from, .. } | Event::Consume { from, .. } = *e {
                of_field.extend(from.place().and_then(|p| field_of(p).map(|i| (i, p))));
            }
        }
        let named = |l: Local| names.get(&l).map(|n| n.record);
        scan(events, |p| if p.is_deref_only() { named(p.local) } else { None }, named, &mut pending, &mut |r| bad.push(r));
        pending.extend(of_field);
        for e in events {
            match *e {
                // `scan` took the call of a whole mention; a field is called by its place.
                Event::Invoke { callee: Callee::Value(Operand::Copy(c) | Operand::Move(c)), .. } if !c.is_deref_only() => cancel(&mut pending, c),
                // A second write of a parameter or of a temporary.
                Event::Write { to: Slot::Place(p), .. } if p.is_deref_only() => bad.extend(names.get(&p.local).filter(|n| n.def != at).map(|n| n.record)),
                _ => {}
            }
        }
        if let Some((to, from, WriteKind::Assign)) = write_of(events) {
            if let Some(source) = from.and_then(Src::place).filter(|_| names.get(&to.local).is_some_and(|n| n.callee && n.def == at)) {
                cancel(&mut pending, source);
            }
        }
        for item in bad.drain(..).chain(pending.drain(..).map(|(i, _)| i)) {
            match param(item) {
                Some(p) => refused.push(p.2),
                None => leaked[item] = true,
            }
        }
    });
    refused
}

/// The type of `local` after `proj`, as far as it can be told. `lease::place_ty` also through a managed reference.
fn typed(body: &Body, tcx: &TyCtx, local: Local, proj: &[Proj]) -> Option<TyId> {
    let mut ty = body.local(local)?.ty;
    let mut variant = None;
    for pr in proj {
        count!(plan_together, 1);
        let c = tcx.deref_ty(ty);
        match pr {
            Proj::Deref => ty = tcx.managed_ref_inner(c).unwrap_or(ty),
            Proj::Field(i) => {
                let name = match variant.take() {
                    Some(v) => format!("{}@{v}", crate::mono::enum_instance_name(tcx, c)?),
                    None => crate::mono::class_instance_name(tcx, c)?,
                };
                ty = *body.classes.get(&name)?.get(*i as usize)?;
            }
            Proj::Variant(v) => variant = Some(*v),
            Proj::Some => ty = *tcx.enum_args(c)?.1.first()?,
            Proj::Index(_) => ty = tcx.array_elem(c).or_else(|| tcx.vec_elem(c)).or_else(|| tcx.buf_elem(c)).or_else(|| tcx.segbuf_elem(c))?,
        }
    }
    Some(ty)
}

/// Which blocks of `body` can run more than once: those on a cycle of its CFG (Tarjan, iterative).
fn on_cycle(body: &Body) -> Vec<bool> {
    let n = body.blocks.len();
    let next: Vec<Vec<BlockId>> = body.blocks.iter().map(|b| b.term.as_ref().map_or_else(Vec::new, |t| t.kind.successors())).collect();
    // `index`: 0 not seen, `usize::MAX` in a finished component.
    let (mut index, mut low, mut open, mut cycle) = (vec![0; n], vec![0; n], Vec::new(), vec![false; n]);
    let mut seen = 0;
    for root in 0..n {
        let mut path: Vec<(usize, usize)> = Vec::new();
        let mut enter = (index[root] == 0).then_some(root);
        loop {
            if let Some(v) = enter.take() {
                seen += 1;
                (index[v], low[v]) = (seen, seen);
                open.push(v);
                path.push((v, 0));
            }
            let Some((u, i)) = path.last_mut().map(|(u, i)| (*u, std::mem::replace(i, *i + 1))) else { break };
            count!(plan_together, 1);
            if let Some(v) = next[u].get(i).map(|b| b.0 as usize) {
                cycle[u] |= u == v;
                if index[v] == 0 {
                    enter = Some(v);
                } else if index[v] != usize::MAX {
                    low[u] = low[u].min(index[v]);
                }
                continue;
            }
            path.pop();
            if let Some(&(parent, _)) = path.last() {
                low[parent] = low[parent].min(low[u]);
            }
            if low[u] == index[u] {
                let from = open.iter().rposition(|&w| w == u).unwrap_or(0);
                count!(plan_together, open.len() - from);
                let many = open.len() - from > 1;
                for w in open.drain(from..) {
                    cycle[w] |= many;
                    index[w] = usize::MAX;
                }
            }
        }
    }
    cycle
}

/// Phases 4 and 5: the holders whose early arena keeps the order of all others (W3, W6), then their members.
fn accept(f: &Found<'_>, st: &State, group: &mut HashMap<NodeId, NodeId>) {
    let holder_at: HashMap<NodeId, usize> = f.records.iter().enumerate().filter(|(_, r)| matches!(r.kind, Kind::Holder { .. })).map(|(i, r)| (r.node, i)).collect();
    // Regions are numbered outside in.
    count!(plan_together, f.body.regions.len());
    let mut in_loop = Vec::with_capacity(f.body.regions.len());
    for r in &f.body.regions {
        let outer = r.parent.is_some_and(|p| in_loop.get(p.0 as usize).copied().unwrap_or(true));
        in_loop.push(outer || matches!(r.site, RegionSite::While | RegionSite::For));
    }
    // A `while` condition is lowered outside the region of its loop, so the regions alone do not say what repeats.
    let repeats = if f.body.abi.result_sink { on_cycle(f.body) } else { Vec::new() };
    let mut of: Vec<Option<NodeId>> = vec![None; f.records.len()];
    let (mut run, mut barrier) = (0, 0);
    for (i, o) in f.body.openings.iter().enumerate() {
        count!(plan_together, 1);
        if i > 0 && o.block != f.body.openings[i - 1].block {
            run = i;
        }
        let taken = holder_at.get(&o.node).copied().filter(|&h| {
            let r = &f.records[h];
            let (first, made_there) = r.first;
            let rooted = matches!(r.arena, ArenaTarget::Current | ArenaTarget::Region(_) | ArenaTarget::ResultSink);
            let stays = if f.body.abi.result_sink { !in_loop[r.region.0 as usize] && !repeats[r.at.0] } else { f.records[made_there].arena == r.arena };
            r.ok && rooted && stays && first >= run.max(barrier) && first < i
        });
        match taken {
            Some(h) => {
                of[h] = Some(o.node);
                barrier = f.records[h].first.0 + 1;
            }
            None if st.dynamic.contains(&o.node) => barrier = i + 1,
            None => {}
        }
    }
    // Members come before what takes them.
    for i in (0..f.records.len()).rev() {
        let r = &f.records[i];
        if of[i].is_none() && r.consumers == 1 && !matches!(r.kind, Kind::Free) {
            of[i] = of[r.consumer];
        }
        if let Some(holder) = of[i] {
            group.insert(r.node, holder);
        }
    }
}

#[cfg(test)]
mod tests;
