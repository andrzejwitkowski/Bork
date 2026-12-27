//! #565 (RFC 0009 §7): what a closure does through what it captured is replayed where the closure is made, as if it were
//! called there later. A body that writes a captured variable says what the variable may receive (`Rebind`) and who has
//! to outlive whom (`Lease`); what nobody can name is the one origin [`OUTSIDE`].

use std::collections::{HashMap, HashSet};

use super::objects::Held;
use super::{carries, Fact, Facts, LeaseOwner, Origins, Owner, Pass, State};
use crate::hir::{CaptureMode, NodeId};
use crate::mir::body::*;
use crate::mir::lease::class_handle_slot;
use crate::ty::{TyCtx, TyId};

/// "An object nobody here can name": program-lived, dynamic, and holding only itself. It is an element of origin sets and
/// never the key of a fact about an object (`Objects::hold`), and it is no evidence of where anything lives (`proves`).
pub(super) const OUTSIDE: NodeId = NodeId::synthetic(0);

/// What the text of the program alone says about captures, computed once before the fixed point.
#[derive(Default)]
pub(super) struct Captures {
    /// The mode of each captured parameter, by the synthetic origin standing for it.
    modes: HashMap<NodeId, CaptureMode>,
    /// Each captured parameter that carries a reference or an object: its synthetic origin.
    params: HashMap<(usize, Local), NodeId>,
    /// Captured parameters the body may overwrite, directly or through a closure it makes.
    pub(super) rewritten: HashSet<(usize, Local)>,
    /// Variables a closure holds by address and may overwrite.
    pub(super) rebound: HashSet<(usize, Local)>,
    /// Locals whose origins also take what is stored into them directly: rewritten and rebound ones, captured ones, and
    /// whatever is copied into those. Every other local keeps the origins it had before closures were followed.
    tracked: HashSet<(usize, Local)>,
}

/// The `j`-th captured parameter of `body`: its captures are its first arguments.
fn capture_param(body: &Body, j: usize) -> Option<Local> {
    body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).nth(j).map(|(i, _)| Local(i as u32))
}

/// `p` names the whole variable (or one element of it), not a field of the object it names.
fn replaces(body: &Body, tcx: &TyCtx, p: &Place) -> bool {
    p.proj.iter().all(|x| matches!(x, Proj::Index(_))) || class_handle_slot(body, tcx, p).is_some()
}

/// `(function, captures, modes)` of every closure literal of `body`.
fn literals(body: &Body) -> impl Iterator<Item = (&str, &[Operand], &[CaptureMode])> {
    body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| match &s.kind {
        StmtKind::Assign(_, Rvalue::Closure { function, captures, modes, .. }) => Some((function.as_str(), captures.as_slice(), modes.as_slice())),
        _ => None,
    })
}

impl Captures {
    /// `args[body][k]` is the synthetic origin of the body's `k`-th argument.
    pub(super) fn of(bodies: &[Body], tcx: &TyCtx, ids: &HashMap<String, Option<usize>>, args: &[Vec<Option<NodeId>>]) -> Captures {
        let mut c = Captures::default();
        let mut captured: HashSet<(usize, Local)> = HashSet::new();
        for (id, body) in bodies.iter().enumerate() {
            for (j, mode) in body.env_modes.iter().enumerate() {
                let Some(local) = capture_param(body, j) else { continue };
                captured.insert((id, local));
                if let Some(v) = args[id].get(j).copied().flatten() {
                    c.modes.insert(v, *mode);
                    c.params.insert((id, local), v);
                }
            }
        }
        // Direct writes of a captured parameter.
        for (id, body) in bodies.iter().enumerate() {
            let mut write = |u: Use<'_>| {
                let p = match u {
                    Use::Def(p) if replaces(body, tcx, p) => p.local,
                    Use::Consume(p) | Use::Op(Operand::Move(p)) if p.is_bare() => p.local,
                    Use::Local(l) => l,
                    _ => return,
                };
                if captured.contains(&(id, p)) {
                    c.rewritten.insert((id, p));
                }
            };
            for block in &body.blocks {
                block.stmts.iter().for_each(|s| s.kind.walk(&mut write));
                if let Some(t) = &block.term {
                    t.kind.walk(&mut write);
                }
            }
        }
        // Whether the closure `function` may overwrite its `j`-th capture. A body nobody can name may do anything.
        let writes = |rewritten: &HashSet<(usize, Local)>, function: &str, j: usize| match ids.get(function).copied().flatten() {
            Some(f) => capture_param(&bodies[f], j).is_some_and(|l| rewritten.contains(&(f, l))),
            None => true,
        };
        // A closure that hands a captured variable on to one that writes it writes it too: to the least fixed point, so
        // neither the order of the bodies nor a cycle among them matters.
        loop {
            let mut more = Vec::new();
            for (id, body) in bodies.iter().enumerate() {
                for (function, caps, modes) in literals(body) {
                    for (j, (op, mode)) in caps.iter().zip(modes).enumerate() {
                        let Some(p) = op.place().filter(|p| p.is_bare() && *mode == CaptureMode::ByAddress) else { continue };
                        if captured.contains(&(id, p.local)) && !c.rewritten.contains(&(id, p.local)) && writes(&c.rewritten, function, j) {
                            more.push((id, p.local));
                        }
                    }
                }
            }
            if more.is_empty() {
                break;
            }
            c.rewritten.extend(more);
        }
        for (id, body) in bodies.iter().enumerate() {
            for (function, caps, modes) in literals(body) {
                for (j, (op, mode)) in caps.iter().zip(modes).enumerate() {
                    let Some(p) = op.place() else { continue };
                    c.tracked.insert((id, p.local));
                    if *mode == CaptureMode::ByAddress && writes(&c.rewritten, function, j) {
                        c.rebound.insert((id, p.local));
                    }
                }
            }
        }
        c.tracked.extend(captured.iter().copied());
        for (id, body) in bodies.iter().enumerate() {
            let flows: Vec<(Local, Local)> = body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| copied(body, tcx, &s.kind)).collect();
            loop {
                let more: Vec<Local> = flows.iter().filter(|(s, d)| c.tracked.contains(&(id, *d)) && !c.tracked.contains(&(id, *s))).map(|(s, _)| *s).collect();
                if more.is_empty() {
                    break;
                }
                c.tracked.extend(more.into_iter().map(|l| (id, l)));
            }
        }
        c
    }

    /// The captured parameter `l` of `body`: its synthetic origin and how it is held.
    pub(super) fn param(&self, body: usize, l: Local) -> Option<(NodeId, CaptureMode)> {
        let v = *self.params.get(&(body, l))?;
        Some((v, *self.modes.get(&v)?))
    }

    pub(super) fn tracks(&self, body: usize, l: Local) -> bool {
        self.tracked.contains(&(body, l))
    }

    /// The captured parameters some body may overwrite, with the variable's own origin.
    pub(super) fn written(&self) -> impl Iterator<Item = (usize, Local, NodeId, CaptureMode)> + '_ {
        self.rewritten.iter().filter_map(|&(b, l)| self.param(b, l).map(|(v, m)| (b, l, v, m)))
    }
}

/// `(holder, what it takes)` of a fact that stores into an object.
fn into_holder(f: &Fact) -> Option<(NodeId, Vec<NodeId>)> {
    match f {
        Fact::Nested(a, b) | Fact::Edge(a, b) => Some((*a, vec![*b])),
        Fact::NestedAt(a, _, bs) | Fact::Field(a, _, bs) | Fact::FieldCaps(a, _, bs) => Some((*a, bs.iter().copied().collect())),
        Fact::Lease(t, LeaseOwner::Param(q)) => Some((*q, vec![*t])),
        _ => None,
    }
}

/// `(source, destination)` when the statement copies what a whole local holds into another whole local.
fn copied(body: &Body, tcx: &TyCtx, k: &StmtKind) -> Option<(Local, Local)> {
    let (dst, src) = match k {
        StmtKind::Assign(d, Rvalue::Use(o)) => (d, o.place()?),
        StmtKind::Move { dst, src } | StmtKind::Borrow { dst, src, .. } | StmtKind::CopyInto { dst, src, .. } | StmtKind::Promote { dst, src, .. } => (dst, src),
        StmtKind::Ref(RefOp::Clone { dst, src }) => (dst, src.place()?),
        StmtKind::Ref(RefOp::MoveOut { dst, src }) => (dst, src),
        StmtKind::Ref(RefOp::Rehome { dst, value, .. }) => (dst, value.place()?),
        StmtKind::Ref(RefOp::Store { slot, value, .. }) => (slot, value.place()?),
        _ => return None,
    };
    replaces(body, tcx, dst).then_some((src.local, dst.local))
}

/// Who holds what, as the last round left it: built once a round, so a walk costs what it reaches.
#[derive(Default)]
pub(super) struct Index {
    objects: HashMap<NodeId, Vec<NodeId>>,
    /// `Ref` targets stored in fields, and those the closures stored in fields captured.
    refs: HashMap<NodeId, Vec<NodeId>>,
}

impl Index {
    pub(super) fn of(st: &State) -> Index {
        let mut i = Index::default();
        for (a, b) in st.obj.nested() {
            i.objects.entry(*a).or_default().push(*b);
        }
        for ((a, _), t) in st.obj.field().iter().chain(st.obj.fcaps()) {
            i.refs.entry(*a).or_default().extend(t.iter().copied());
        }
        i
    }
}

impl State {
    /// Everything `seeds` reach: objects, references, and what closures in fields captured.
    fn reach_all(&self, seeds: &Origins) -> Origins {
        let mut out = Origins::new();
        let mut work: Vec<NodeId> = seeds.iter().copied().collect();
        while let Some(n) = work.pop() {
            let next = self.index.objects.get(&n).into_iter().chain(self.index.refs.get(&n)).flatten().copied().chain(self.contents_of(&n));
            for h in next {
                if out.insert(h) {
                    work.push(h);
                }
            }
        }
        out
    }

    /// The `Ref` targets held anywhere inside `seeds`, never the plain objects on the way; a parameter's object stands for
    /// what it holds by its contents origin.
    pub(super) fn held_refs(&self, seeds: &Origins) -> Origins {
        let mut out = Origins::new();
        let mut seen: HashSet<(NodeId, bool)> = HashSet::new();
        let mut work: Vec<(NodeId, bool)> = seeds.iter().map(|n| (*n, false)).collect();
        while let Some((n, is_ref)) = work.pop() {
            if !seen.insert((n, is_ref)) {
                continue;
            }
            if is_ref {
                out.insert(n);
            }
            if let Some(c) = self.inner_of.get(&n) {
                out.insert(*c);
            }
            work.extend(self.index.objects.get(&n).into_iter().flatten().map(|h| (*h, is_ref)));
            work.extend(self.index.refs.get(&n).into_iter().flatten().map(|h| (*h, true)));
        }
        out
    }

    /// `set` as targets of a reference of type `ty`: only objects of the class it points to, and what is symbolic.
    fn of_target_class(&self, tcx: &TyCtx, ty: TyId, set: Origins) -> Origins {
        let Some(class) = tcx.managed_ref_inner(tcx.deref_ty(ty)).and_then(|t| crate::mono::class_instance_name(tcx, t)) else { return set };
        set.into_iter().filter(|n| *n == OUTSIDE || self.virt.contains_key(n) || self.obj.class_of().get(n).is_none_or(|c| *c == class)).collect()
    }

    /// The references a value of type `ty` with origins `v` can hand on.
    fn value_refs(&self, tcx: &TyCtx, ty: TyId, v: &Origins) -> Origins {
        let mut out = self.held_refs(v);
        if tcx.is_managed_ref(tcx.deref_ty(ty)) || tcx.is_callable(ty) {
            out.extend(v.iter().copied());
        }
        out
    }

    /// The references in `set` reach code nobody can see: program-lived. What a parameter holds is said to the caller.
    pub(super) fn escape_refs(&mut self, set: &Origins) {
        let mut concrete = Origins::new();
        for n in set {
            match self.virt.get(n) {
                Some(_) if self.deep.contains(n) => {
                    if let Some(v) = self.inner_of.iter().find(|(_, c)| *c == n).map(|(v, _)| *v) {
                        self.refs_escape.insert(v);
                    }
                }
                _ => _ = concrete.insert(*n),
            }
        }
        self.mark_program(&concrete);
    }
}

impl Pass<'_> {
    /// A call through a closure value: the callee is unknown, so the references its arguments hand on escape, and its
    /// result may be any reference the closure or an argument can hand on, or one from outside.
    pub(super) fn call_closure(&mut self, callee: &Operand, args: &[Operand], dest: &Place) {
        self.escape_args(args);
        let mut given = self.closure_value_refs(callee);
        for a in args {
            let refs = self.closure_value_refs(a);
            self.st.escape_refs(&refs);
            given.extend(refs);
        }
        let ty = self.ty_of(dest.local);
        if !dest.is_bare() || !carries(self.tcx, ty) {
            return;
        }
        if self.tcx.is_managed_ref(ty) || self.tcx.is_callable(ty) {
            let mut value = self.st.of_target_class(self.tcx, ty, given);
            value.insert(OUTSIDE);
            self.add(dest.local, &value);
        } else {
            self.st.escape_refs(&given);
            self.add(dest.local, &Origins::from([OUTSIDE]));
        }
    }

    fn closure_value_refs(&self, op: &Operand) -> Origins {
        let Some(p) = op.place() else { return Origins::new() };
        let Some(ty) = crate::mir::lease::place_ty(self.body, self.tcx, p) else { return Origins::new() };
        if !carries(self.tcx, ty) {
            return Origins::new();
        }
        self.st.value_refs(self.tcx, ty, &self.resolve_place(p).0)
    }

    /// Whether a variable of type `ty` holds leases of its own: a reference, or a callable over its captures.
    pub(super) fn takes_lease(&self, ty: TyId) -> bool {
        self.tcx.is_managed_ref(ty) || self.tcx.is_callable(ty)
    }

    /// What a captured operand holds here; one the analysis cannot follow may also hold something from outside.
    fn captured_value(&self, op: &Operand) -> Origins {
        let mut v = self.origins(op);
        if op.place().is_some_and(|p| self.st.open.contains(&(self.id, p.local))) {
            v.insert(OUTSIDE);
        }
        v
    }

    /// Replays the body of the closure literal made here on what it captures. `site` numbers the literal.
    pub(super) fn closure_made(&mut self, function: &str, captures: &[Operand], dst: &Place, arena: &ArenaTarget, here: RegionId, site: usize, facts: &Facts) {
        let Some(c) = self.st.ids.get(function).copied().flatten() else {
            let all: Origins = captures.iter().flat_map(|op| self.captured_value(op)).collect();
            let refs = self.st.reach_all(&all);
            self.st.mark_program(&all);
            self.st.mark_program(&refs);
            return;
        };
        let Some(facts) = facts.get(&c) else { return };
        let actual: Vec<Origins> = captures.iter().map(|op| self.captured_value(op)).collect();
        let site = (self.id, self.body.blocks.len() + site);
        let mut fresh: HashMap<NodeId, NodeId> = HashMap::new();
        for f in facts {
            for n in f.nodes() {
                if !self.st.virt.contains_key(&n) && !fresh.contains_key(&n) && self.st.obj.scopes().get(&n).is_some_and(|ss| ss.iter().any(|(b, _)| *b == c)) {
                    let inst = self.st.clone_node(site, n, here);
                    fresh.insert(n, inst);
                }
            }
        }
        let map = |st: &State, n: NodeId| -> Origins {
            match st.virt.get(&n) {
                Some((b, k)) if *b == c => match actual.get(*k) {
                    Some(o) if st.deep.contains(&n) => st.reach_all(o),
                    Some(o) => o.clone(),
                    // A parameter of a call: whatever the caller passes was promoted where the call is made.
                    None => Origins::from([OUTSIDE]),
                },
                _ => Origins::from([fresh.get(&n).copied().unwrap_or(n)]),
            }
        };
        let union = |st: &State, ns: &Origins| -> Origins { ns.iter().flat_map(|n| map(st, *n)).collect() };
        // Which argument of the callee a synthetic origin stands for: a captured one, or one of the call.
        let argument = |st: &State, n: NodeId| st.virt.get(&n).filter(|(b, _)| *b == c).map(|(_, k)| *k < captures.len());
        // The captured variable a synthetic origin of the callee stands for.
        let variable = |st: &State, v: NodeId| -> Option<Local> {
            st.virt.get(&v).filter(|(b, _)| *b == c).and_then(|(_, k)| captures.get(*k)).and_then(Operand::place).filter(|p| p.is_bare()).map(|p| p.local)
        };
        for f in facts {
            // What the body stores into an argument of its call lives with that argument (the builder puts it there, and the
            // argument is judged where the call is made); only what comes from a capture leaves through it.
            if let Some((holder, stored)) = into_holder(f) {
                if argument(self.st, holder) == Some(false) {
                    let leaving: Origins = stored.into_iter().filter(|n| argument(self.st, *n) == Some(true)).flat_map(|n| map(self.st, n)).collect();
                    self.st.mark_program(&leaving);
                    continue;
                }
            }
            // A set still empty says nothing yet: the rules below would read it as "unknown" and promote for good.
            match f {
                Fact::Rebind(w, sources) => {
                    let Some(u) = variable(self.st, *w) else { continue };
                    let value = union(self.st, sources);
                    let ty = self.ty_of(u);
                    let value = self.st.of_target_class(self.tcx, ty, value);
                    if value.is_empty() {
                        continue;
                    }
                    self.add(u, &value);
                    // An object is built where its variable lives; only a handle is a lease that variable's arena takes.
                    if self.takes_lease(ty) {
                        let owner = self.resolve(&ArenaTarget::Home(u), here);
                        self.confine(owner, &value);
                    }
                }
                Fact::Lease(t, owner) => {
                    let targets = map(self.st, *t);
                    let (owner, root) = match owner {
                        LeaseOwner::Param(q) => {
                            let holders = map(self.st, *q);
                            if holders.is_empty() {
                                continue;
                            }
                            (Owner::Nodes(holders), false)
                        }
                        LeaseOwner::Var { var, root } => {
                            let Some(u) = variable(self.st, *var) else { continue };
                            (self.resolve(&ArenaTarget::Home(u), here), *root)
                        }
                        LeaseOwner::Env { root } => {
                            if dst.is_bare() {
                                self.add(dst.local, &targets);
                            }
                            (self.resolve(arena, here), *root)
                        }
                        LeaseOwner::Sink(_) | LeaseOwner::SinkRoot(_) => continue,
                    };
                    if root {
                        self.confine_root(owner, &targets);
                    } else {
                        self.confine(owner, &targets);
                    }
                }
                Fact::Edge(a, b) => {
                    let (s, t) = (map(self.st, *a), map(self.st, *b));
                    if !s.is_empty() && !t.is_empty() {
                        self.st.add_ref_edges(&s, &t);
                    }
                }
                Fact::Nested(a, b) => {
                    let (holders, inner) = (map(self.st, *a), map(self.st, *b));
                    self.st.via_call.extend(inner.iter().map(|n| (self.id, *n)));
                    if self.st.virt.contains_key(b) && !holders.is_empty() {
                        self.confine(Owner::Nodes(holders.clone()), &inner);
                    }
                    for x in &holders {
                        for y in &inner {
                            self.st.hold(*x, Held::Object(*y));
                        }
                    }
                }
                Fact::NestedAt(a, i, bs) => {
                    let (holders, inner) = (map(self.st, *a), union(self.st, bs));
                    self.st.via_call.extend(inner.iter().map(|n| (self.id, *n)));
                    if bs.iter().any(|b| self.st.virt.contains_key(b)) && !holders.is_empty() {
                        self.confine(Owner::Nodes(holders.clone()), &inner);
                    }
                    for x in holders {
                        self.st.hold(x, Held::ObjectsAt(*i, &inner));
                    }
                }
                Fact::Field(a, i, bs) => {
                    let t = union(self.st, bs);
                    for x in map(self.st, *a) {
                        self.st.hold(x, Held::Refs(*i, &t));
                    }
                }
                Fact::FieldCaps(a, i, bs) => {
                    let t = union(self.st, bs);
                    for x in map(self.st, *a) {
                        self.st.hold(x, Held::Caps(*i, &t));
                    }
                }
                Fact::Bad(a, i) => {
                    for x in map(self.st, *a) {
                        self.st.hold(x, Held::Unresolved(*i));
                    }
                }
                // Only what really escapes: a rule the callee's own verification needs says nothing about its captures.
                Fact::Program(n, true) => {
                    let o = map(self.st, *n);
                    self.st.mark_program(&o);
                }
                Fact::RefsEscape(v) => {
                    let o = self.st.held_refs(&map(self.st, *v));
                    self.st.escape_refs(&o);
                }
                // About the callee's frame or its result, which a call through the value handles.
                Fact::Program(_, false) | Fact::Dynamic(_) | Fact::Returned(_) => {}
            }
        }
    }
}
