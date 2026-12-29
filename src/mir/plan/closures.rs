//! #565 (RFC 0009 §7): what a closure does through what it captured is replayed where the closure is made, as if it were
//! called there later. A body that writes a captured variable says what the variable may receive (`Rebind`) and who has
//! to outlive whom (`Lease`); what nobody can name is the one origin [`OUTSIDE`].

use std::collections::{HashMap, HashSet};

use super::objects::Held;
use super::{carries, Fact, Facts, LeaseOwner, Origins, Owner, Pass, State};
use crate::hir::{CaptureMode, NodeId};
use crate::mir::body::*;
use crate::mir::event::{Event, Slot, Src, WriteKind};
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

/// `(body, function, captures, modes)` of a closure literal.
type Literal<'a> = (usize, &'a str, &'a [Operand], &'a [CaptureMode]);

/// The `j`-th captured parameter of `body`: its captures are its first arguments.
fn capture_param(body: &Body, j: usize) -> Option<Local> {
    body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).nth(j).map(|(i, _)| Local(i as u32))
}

/// `p` names the whole variable (or one element of it), not a field of the object it names.
fn replaces(body: &Body, tcx: &TyCtx, p: &Place) -> bool {
    p.proj.iter().all(|x| matches!(x, Proj::Index(_))) || (p.is_deref_only() && class_handle_slot(body, tcx, p).is_some())
}

/// `(function, captures, modes)` of every closure literal of `body`.
fn literals(body: &Body) -> impl Iterator<Item = (&str, &[Operand], &[CaptureMode])> {
    body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| match &s.kind {
        StmtKind::Assign(_, Rvalue::Closure { function, captures, modes, .. }) => Some((function.as_str(), captures.as_slice(), modes.as_slice())),
        _ => None,
    })
}

impl Captures {
    /// `args[body][k]` is the synthetic origin of the body's `k`-th argument. A program without closures costs nothing.
    pub(super) fn of(bodies: &[Body], tcx: &TyCtx, ids: &HashMap<String, Option<usize>>, args: &[Vec<Option<NodeId>>]) -> Captures {
        let mut c = Captures::default();
        let literals: Vec<Literal> = bodies.iter().enumerate().flat_map(|(id, b)| literals(b).map(move |(f, caps, modes)| (id, f, caps, modes))).collect();
        if literals.is_empty() && bodies.iter().all(|b| b.env_modes.is_empty()) {
            return c;
        }
        // Only a capture that carries a reference or an object matters: a written counter says nothing about memory.
        for (id, body) in bodies.iter().enumerate() {
            for (j, mode) in body.env_modes.iter().enumerate() {
                let (Some(local), Some(v)) = (capture_param(body, j), args[id].get(j).copied().flatten()) else { continue };
                c.modes.insert(v, *mode);
                c.params.insert((id, local), v);
            }
        }
        // Direct writes of a captured parameter.
        for (id, body) in bodies.iter().enumerate().filter(|(_, b)| !b.env_modes.is_empty()) {
            let params = &c.params;
            let rewritten = &mut c.rewritten;
            let mut write = |u: Use<'_>| {
                let p = match u {
                    Use::Def(p) if replaces(body, tcx, p) => p.local,
                    Use::Consume(p) | Use::Op(Operand::Move(p)) if p.is_bare() => p.local,
                    Use::Local(l) => l,
                    _ => return,
                };
                if params.contains_key(&(id, p)) {
                    rewritten.insert((id, p));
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
        // `(body, captured operand, function, position, mode)` of every captured local that carries something.
        let captured: Vec<(usize, Local, &str, usize, CaptureMode)> = literals
            .iter()
            .flat_map(|&(id, function, caps, modes)| caps.iter().zip(modes).enumerate().map(move |(j, (op, mode))| (id, op, function, j, *mode)))
            .filter_map(|(id, op, function, j, mode)| op.place().filter(|p| carries(tcx, bodies[id].locals[p.local.0 as usize].ty)).map(|p| (id, p.local, function, j, mode)))
            .collect();
        // A closure that hands a captured variable on to one that writes it writes it too: to the least fixed point, so
        // neither the order of the bodies nor a cycle among them matters.
        loop {
            let more: Vec<(usize, Local)> = captured
                .iter()
                .filter(|&&(id, l, function, j, mode)| mode == CaptureMode::ByAddress && c.params.contains_key(&(id, l)) && !c.rewritten.contains(&(id, l)) && writes(&c.rewritten, function, j))
                .map(|&(id, l, ..)| (id, l))
                .collect();
            if more.is_empty() {
                break;
            }
            c.rewritten.extend(more);
        }
        for &(id, l, function, j, mode) in &captured {
            c.tracked.insert((id, l));
            if mode == CaptureMode::ByAddress && writes(&c.rewritten, function, j) {
                c.rebound.insert((id, l));
            }
        }
        c.tracked.extend(c.params.keys().copied());
        let mut by_body: HashMap<usize, Vec<Local>> = HashMap::new();
        for &(id, l) in &c.tracked {
            by_body.entry(id).or_default().push(l);
        }
        for (id, mut work) in by_body {
            let body = &bodies[id];
            let mut sources: HashMap<Local, Vec<Local>> = HashMap::new();
            for (s, d) in body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| copied(body, tcx, &s.kind)) {
                sources.entry(d).or_default().push(s);
            }
            while let Some(d) = work.pop() {
                for &s in sources.get(&d).into_iter().flatten() {
                    if c.tracked.insert((id, s)) {
                        work.push(s);
                    }
                }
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
    let mut found = None;
    k.events(&mut |e| {
        let Event::Write { to: Slot::Place(dst), from: Some(from), kind } = e else { return };
        let src = match from {
            Src::Place(p) => Some(p),
            Src::Op(o) => o.place(),
            Src::Cell(_) | Src::Ret => None,
        };
        let copies = match kind {
            WriteKind::Assign
            | WriteKind::Move
            | WriteKind::Borrow { .. }
            | WriteKind::CopyInto
            | WriteKind::Promote
            | WriteKind::Clone
            | WriteKind::MoveOut
            | WriteKind::Rehome
            | WriteKind::Store => true,
            WriteKind::Zero
            | WriteKind::Cast
            | WriteKind::Rvalue
            | WriteKind::Slice
            | WriteKind::Bind
            | WriteKind::Alloc { .. }
            | WriteKind::Env { .. }
            | WriteKind::Create
            | WriteKind::Intrinsic(_)
            | WriteKind::Computed
            | WriteKind::Observed
            | WriteKind::CallResult => false,
        };
        if let Some(src) = src.filter(|_| copies && replaces(body, tcx, dst)) {
            found = Some((src.local, dst.local));
        }
    });
    found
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
    pub(super) fn reach_all(&self, seeds: &Origins) -> Origins {
        let mut out = Origins::new();
        let mut work: Vec<NodeId> = seeds.iter().copied().collect();
        while let Some(n) = work.pop() {
            count!(plan_walked, 1);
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
            count!(plan_walked, 1);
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
                    if let Some(v) = self.contents_owner.get(n) {
                        self.refs_escape.insert(*v);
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
        let mut given = Origins::new();
        for a in args {
            let refs = self.closure_value_refs(a);
            self.st.escape_refs(&refs);
            given.extend(refs);
        }
        let ty = self.ty_of(dest.local);
        if !dest.is_bare() || !carries(self.tcx, ty) {
            return;
        }
        given.extend(self.closure_value_refs(callee));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mir::plan::objects::Identity;
    use crate::mir::plan::{derive_memory_plan, proves, settle, ArenaClass, LifetimeDomain};

    /// The copy classifier of before #572: the events must give the same pairs.
    fn old_copied(body: &Body, tcx: &TyCtx, k: &StmtKind) -> Option<(Local, Local)> {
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

    #[test]
    fn what_a_statement_copies_is_what_it_was() {
        let mut copies = 0;
        crate::mir::event::tests::typed(|tcx, _, body| {
            crate::mir::event::tests::typed_product(
                |k| {
                    let now = copied(body, tcx, k);
                    copies += usize::from(now.is_some());
                    assert_eq!(now, old_copied(body, tcx, k), "{k:?}");
                },
                |_| {},
            );
        });
        assert!(copies > 0);
    }

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/closure_writes/{name}.bork", env!("CARGO_MANIFEST_DIR"))).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn lower(src: &str) -> (Vec<Body>, TyCtx) {
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize_unchecked(&hir, &mut checked.tcx, &report).unwrap();
        (crate::mir::build::build_program_for_planner(&mono, &checked.tcx).unwrap(), checked.tcx)
    }

    fn set(n: &[u32]) -> Origins {
        n.iter().map(|k| NodeId::synthetic(*k)).collect()
    }

    #[test]
    fn a_write_through_outside_promotes_what_is_written_and_keys_nothing() {
        let mut st = State::default();
        st.hold(OUTSIDE, Held::Refs(3, &set(&[5])));
        st.hold(OUTSIDE, Held::Edge(NodeId::synthetic(6)));
        assert!(st.program.contains(&NodeId::synthetic(5)) && st.program.contains(&NodeId::synthetic(6)));
        assert!(st.obj.bad_all().contains(&3));
        assert!(st.obj.field().keys().all(|(o, _)| *o != OUTSIDE) && st.obj.edges().iter().all(|(a, _)| *a != OUTSIDE));
    }

    #[test]
    #[should_panic(expected = "OUTSIDE is no allocation")]
    fn outside_has_no_identity() {
        State::default().obj.identify(OUTSIDE, Identity::EnumSlot);
    }

    #[test]
    fn a_set_with_outside_is_no_proof() {
        assert!(proves(&set(&[1])));
        assert!(!proves(&Origins::new()) && !proves(&Origins::from([NodeId::synthetic(1), OUTSIDE])));
    }

    #[test]
    fn every_new_monotone_set_is_part_of_the_fixed_point_size() {
        let mut st = State::default();
        let mut size = st.size();
        let mut grew = |st: &State| {
            assert!(st.size() > size);
            size = st.size();
        };
        st.escapes.insert(NodeId::synthetic(1));
        grew(&st);
        st.refs_escape.insert(NodeId::synthetic(2));
        grew(&st);
        st.open.insert((0, Local(0)));
        grew(&st);
    }

    const NESTED: &str = "class N { id: i32 }\nfun main(): i32 {\n    var w: ArenaRef<N> = None\n    if (true) {\n        val n: ArenaRef<N> = N(7)\n        val g = { ->\n            val h = { ->\n                val k = { -> w = n }\n                k()\n            }\n            h()\n        }\n        g()\n    }\n    return if val x = w { x.id } else { 0 }\n}\n";

    /// Body names of the rewritten captures and of the rebound variables.
    fn writes(bodies: &[Body], tcx: &TyCtx) -> (Vec<String>, Vec<String>) {
        let mut st = State::default();
        crate::mir::plan::seed_params(bodies, tcx, &mut st);
        let names = |s: &HashSet<(usize, Local)>| {
            let mut out: Vec<String> = s.iter().map(|(b, _)| bodies[*b].name.clone()).collect();
            out.sort();
            out
        };
        (names(&st.caps.rewritten), names(&st.caps.rebound))
    }

    #[test]
    fn a_nested_write_is_found_whatever_order_the_bodies_come_in() {
        let (mut bodies, tcx) = lower(NESTED);
        let forward = writes(&bodies, &tcx);
        assert_eq!(forward.0.len(), 3, "the three closures between `w` and the write: {forward:?}");
        assert_eq!(forward.1.len(), 3, "`w` in main and the two captures that hand it on: {forward:?}");
        bodies.reverse();
        assert_eq!(writes(&bodies, &tcx), forward);
    }

    #[test]
    fn a_cycle_of_closures_reaches_its_fixed_point() {
        let (mut bodies, tcx) = lower(NESTED);
        // Close a cycle: the innermost body makes the outermost closure again, holding its own captured `w` by address.
        let inner = bodies.iter().position(|b| b.name.matches("closure").count() > 0 && b.blocks.iter().flat_map(|k| &k.stmts).all(|s| !matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. })))).unwrap();
        let first = bodies
            .iter()
            .flat_map(|b| &b.blocks)
            .flat_map(|k| &k.stmts)
            .find_map(|s| match &s.kind {
                StmtKind::Assign(_, Rvalue::Closure { function, captures, modes, .. }) if modes.first() == Some(&CaptureMode::ByAddress) || modes.contains(&CaptureMode::ByAddress) => Some((function.clone(), captures.len(), modes.clone(), s.clone())),
                _ => None,
            })
            .unwrap();
        let (_, len, modes, mut again) = first;
        let w = capture_param(&bodies[inner], modes.iter().position(|m| *m == CaptureMode::ByAddress).unwrap()).unwrap_or(Local(1));
        if let StmtKind::Assign(_, Rvalue::Closure { captures, .. }) = &mut again.kind {
            *captures = vec![Operand::Copy(Place::local(w)); len];
        }
        bodies[inner].blocks[0].stmts.push(again);
        let found = writes(&bodies, &tcx);
        assert!(found.0.len() >= 3, "{found:?}");
    }

    #[test]
    fn the_plan_of_closure_writes_does_not_depend_on_the_order_of_bodies_or_hashing() {
        for name in ["two_level", "callback_two_levels", "mixed_known_unknown", "nested", "fcaps_ret"] {
            let (mut bodies, tcx) = lower(&fixture(name));
            let base = derive_memory_plan(&bodies, &tcx);
            // Every new map draws its own hash seed, so repeating also shuffles the order facts are replayed in.
            for _ in 0..12 {
                assert_eq!(derive_memory_plan(&bodies, &tcx), base, "{name}: the same input gave another plan");
            }
            bodies.reverse();
            assert_eq!(derive_memory_plan(&bodies, &tcx), base, "{name}: reversed bodies");
        }
    }

    /// Spreading lifetimes along edges ends also where a returned object is the only source (the loop a version of #565 had).
    #[test]
    fn a_returned_holder_in_a_program_without_closures_reaches_a_fixed_point() {
        let (bodies, tcx) = lower("class P { n: i32 }\nclass RA { x: ArenaRef<P> }\nfun mk(): RA { return RA(P(1)) }\nfun main(): i32 {\n    val a = mk()\n    return if val v = a.x { v.n } else { 0 }\n}\n");
        let (st, _) = settle(&bodies, &tcx);
        assert!(st.obj.class_of().iter().any(|(n, c)| c == "P" && st.program.contains(n)), "what the returned object holds outlives `mk`");
    }

    /// A closure stored into (or read out of) `h.f` when the owners of `h` are the ones given: what `analyse_caps` then knows.
    struct FieldStore {
        st: State,
        n: NodeId,
        h: Option<NodeId>,
    }

    fn field_store(known: bool, outside: bool, read: bool) -> FieldStore {
        let body = if read {
            "    val g = h.f\n    return run(g)\n"
        } else {
            "    h.f = move (n) { -> if val x = n { x.id } else { 0 } }\n    return 0\n"
        };
        let src = format!("class N {{ id: i32 }}\nclass H {{ f: () -> i32 }}\nfun run(f: () -> i32): i32 {{ return f() }}\nfun main(): i32 {{\n    var h = H({{ -> 1 }})\n    val n: ArenaRef<N> = N(7)\n{body}}}\n");
        let (mut bodies, tcx) = lower(&src);
        let id = bodies.iter().position(|b| b.name == "main").unwrap();
        let node = |class: &str, b: &Body| {
            b.blocks.iter().flat_map(|k| &k.stmts).find_map(|s| match &s.kind {
                StmtKind::Alloc { kind: AllocKind::Object { class: c }, .. } if c == class => s.node,
                _ => None,
            })
        };
        let (n, h) = (node("N", &bodies[id]).unwrap(), node("H", &bodies[id]));
        if !known {
            for block in &mut bodies[id].blocks {
                block.stmts.retain(|s| !matches!(&s.kind, StmtKind::Alloc { kind: AllocKind::Object { class }, .. } if class == "H"));
            }
        }
        let mut st = State::default();
        crate::mir::plan::seed_params(&bodies, &tcx, &mut st);
        let local = |name: &str| Local(bodies[id].locals.iter().position(|d| d.name.as_deref() == Some(name)).unwrap() as u32);
        if outside {
            st.caps.rebound.insert((id, local("h")));
            st.org.entry((id, local("h"))).or_default().insert(OUTSIDE);
        }
        if read {
            // Stored by somebody else; only the read is looked at here.
            st.hold(h.unwrap(), Held::Caps(0, &Origins::from([n])));
        }
        let mut sites = HashMap::new();
        crate::mir::plan::analyse(&bodies[id], id, &tcx, &mut st, &mut sites, &Facts::new());
        assert!(st.obj.fcaps().keys().all(|(o, _)| *o != OUTSIDE), "OUTSIDE owns no fact");
        FieldStore { st, n, h: h.filter(|_| known) }
    }

    impl FieldStore {
        fn known_owner_holds(&self) -> bool {
            self.st.obj.fcaps().get(&(self.h.unwrap(), 0)).is_some_and(|t| t.contains(&self.n))
        }
    }

    #[test]
    fn a_closure_stored_through_an_owner_nobody_can_name_outlives_everything() {
        let only = field_store(false, true, false);
        assert!(only.st.program.contains(&only.n), "OUTSIDE alone promotes what is stored");
        assert!(only.st.obj.bad_all().contains(&0), "and the field is unresolved in every object");
    }

    #[test]
    fn a_known_owner_beside_outside_keeps_its_facts() {
        let mixed = field_store(true, true, false);
        assert!(mixed.known_owner_holds(), "the owner that is named still holds what the closure captured");
        assert!(mixed.st.program.contains(&mixed.n));
    }

    /// An empty set of owners is not `OUTSIDE`: the store taints no field. (`n` itself is still promoted here by the older
    /// `confine_as` rule on the closure's environment, #585.)
    #[test]
    fn an_owner_not_known_yet_is_not_outside() {
        let empty = field_store(false, false, false);
        assert!(!empty.st.obj.bad_all().contains(&0) && empty.st.obj.fcaps().is_empty(), "{:?}", empty.st.obj.fcaps());
    }

    #[test]
    fn a_closure_read_through_a_known_owner_beside_outside_keeps_what_it_captured() {
        for outside in [false, true] {
            let read = field_store(true, outside, true);
            assert!(read.st.program.contains(&read.n), "outside {outside}: what the closure passed to `run` captured escapes");
        }
    }

    /// `Fresh` says the result holds only what the callee built: a field a closure filled from outside says otherwise.
    #[test]
    fn a_result_that_holds_something_from_outside_is_not_fresh() {
        let src = "class N { id: i32 }\nclass H { link: ArenaRef<N> }\nfun mk(n: i32): H {\n    var h = H(None)\n    val g: FnMut(ArenaRef<N>) -> unit = { q -> h.link = q }\n    g(N(n))\n    return h\n}\nfun main(): i32 {\n    val a = mk(7)\n    return if val x = a.link { x.id } else { 0 }\n}\n";
        let (bodies, tcx) = lower(src);
        let plan = derive_memory_plan(&bodies, &tcx);
        assert_eq!(plan.result_origins.get("mk"), None, "{:?}", plan.result_origins);
    }

    #[test]
    fn a_result_whose_field_closure_captured_something_from_outside_is_not_fresh() {
        let src = "class H { f: () -> i32 }\nfun mk(): H { return H({ -> 1 }) }\nfun main(): i32 {\n    val a = mk()\n    return a.f()\n}\n";
        let (bodies, tcx) = lower(src);
        let fresh = |outside: bool| {
            let (mut st, sites) = settle(&bodies, &tcx);
            if outside {
                let h = *sites.iter().find(|(_, a)| a.class_name == "H").unwrap().0;
                st.hold(h, Held::Caps(0, &Origins::from([OUTSIDE])));
                st.index = Index::of(&st);
            }
            crate::mir::plan::plan_of(&bodies, &tcx, st, sites).result_origins.contains_key("mk")
        };
        assert!(fresh(false), "the control: `mk` builds all it returns");
        assert!(!fresh(true));
    }

    /// The closure body of `block` with its store into the captured `w` replaced by `edit`: the planner must still see `n` written.
    fn planned_after(edit: impl Fn(Local, Local) -> StmtKind) -> bool {
        let (mut bodies, tcx) = lower(&fixture("block"));
        let body = bodies.iter_mut().find(|b| b.name.contains("closure")).unwrap();
        let (slot, value) = body
            .blocks
            .iter_mut()
            .flat_map(|k| &mut k.stmts)
            .find_map(|s| match &s.kind {
                StmtKind::Ref(RefOp::Store { slot, value, .. }) => Some((slot.local, value.place().unwrap().local)),
                _ => None,
            })
            .unwrap();
        for s in body.blocks.iter_mut().flat_map(|k| &mut k.stmts) {
            if matches!(s.kind, StmtKind::Ref(RefOp::Store { .. })) {
                s.kind = edit(slot, value);
            }
        }
        let plan = derive_memory_plan(&bodies, &tcx);
        plan.allocations.iter().any(|a| a.class_name == "N" && a.class == ArenaClass::Dynamic && a.lifetime_domain == LifetimeDomain::Program)
    }

    /// INV-1: a variable that may receive what a call passes or a closure returns says so, whatever else promotes it.
    #[test]
    fn a_value_from_a_call_parameter_or_a_closure_result_is_marked_unknown() {
        for name in ["big_param_some", "closure_returns_fresh"] {
            let (bodies, tcx) = lower(&fixture(name));
            let (st, _) = settle(&bodies, &tcx);
            let id = bodies.iter().position(|b| b.name == "main").unwrap();
            let w = bodies[id].locals.iter().position(|d| d.name.as_deref() == Some("w")).unwrap();
            assert!(st.org[&(id, Local(w as u32))].contains(&OUTSIDE), "{name}: {:?}", st.org[&(id, Local(w as u32))]);
        }
    }

    /// Four times the writing closures: about four times the facts and the nodes walked, and not one round more.
    #[test]
    fn closure_writes_scale_linearly() {
        let program = |nest: bool, n: usize| {
            let mut s = String::from("class N { id: i32 }\nfun use(a: ArenaRef<N>): i32 { return if val x = a { x.id } else { 0 } }\n");
            for i in 0..n {
                let write = if nest { "val a = { -> w = n }\n        val b = { -> a() }\n        b()" } else { "val g = { -> w = n }\n        g()" };
                s += &format!("fun f{i}(k: i32): i32 {{\n    var w: ArenaRef<N> = None\n    if (k > 0) {{\n        val n: ArenaRef<N> = N(k)\n        {write}\n    }}\n    return use(w)\n}}\n");
            }
            s += "fun main(): i32 {\n    var s = 0\n";
            for i in 0..n {
                s += &format!("    s = s + f{i}(1)\n");
            }
            s + "    return s\n}\n"
        };
        for nest in [false, true] {
            let work = |n| {
                let (bodies, tcx) = lower(&program(nest, n));
                crate::mir::reset_work();
                derive_memory_plan(&bodies, &tcx);
                crate::mir::work()
            };
            let (small, big) = (work(20), work(80));
            assert_eq!(big.plan_rounds, small.plan_rounds, "nest {nest}: {small:?} {big:?}");
            assert!(big.plan_facts * 10 <= small.plan_facts * 44 && big.plan_walked * 10 <= small.plan_walked * 44, "nest {nest}: {small:?} {big:?}");
            assert!(small.plan_facts > 0 && small.plan_walked < 2000, "{small:?}");
            eprintln!("SCALE nest={nest} rounds={} facts={}/{} walked={}/{}", big.plan_rounds, small.plan_facts, big.plan_facts, small.plan_walked, big.plan_walked);
        }
    }

    #[test]
    fn a_write_of_nothing_is_still_a_write() {
        let (bodies, tcx) = lower(&fixture("overwritten_with_none"));
        let (rewritten, rebound) = writes(&bodies, &tcx);
        // The store of `None` adds no origin, yet it is a write; the counter `c` carries nothing and is not followed.
        assert_eq!((rewritten.len(), rebound), (1, vec!["main".to_string()]), "{rewritten:?}");
    }

    #[test]
    fn what_a_function_returns_from_outside_is_said_to_its_callers() {
        let mut st = State::default();
        st.ret_in.insert((0, OUTSIDE));
        assert!(st.facts().get(&0).is_some_and(|f| f.iter().any(|f| matches!(f, Fact::Returned(n) if *n == OUTSIDE))));
    }

    #[test]
    fn a_write_by_move_copy_or_promote_reaches_the_variable_too() {
        assert!(planned_after(|slot, value| StmtKind::Move { dst: Place::local(slot), src: Place::local(value) }), "move");
        assert!(planned_after(|slot, value| StmtKind::CopyInto { dst: Place::local(slot), src: Place::local(value), arena: ArenaTarget::Home(slot) }), "copy_into");
        assert!(planned_after(|slot, value| StmtKind::Promote { dst: Place::local(slot), src: Place::local(value), arena: ArenaTarget::Home(slot) }), "promote");
    }

    #[test]
    fn a_call_writing_the_captured_variable_takes_what_flows_into_the_call() {
        let (mut bodies, tcx) = lower(&fixture("block"));
        let body = bodies.iter_mut().find(|b| b.name.contains("closure")).unwrap();
        let (bi, si, slot, value) = body
            .blocks
            .iter()
            .enumerate()
            .flat_map(|(bi, k)| k.stmts.iter().enumerate().map(move |(si, s)| (bi, si, s)))
            .find_map(|(bi, si, s)| match &s.kind {
                StmtKind::Ref(RefOp::Store { slot, value, .. }) => Some((bi, si, slot.local, value.place().unwrap().local)),
                _ => None,
            })
            .unwrap();
        // The rest of the block moves to a new one, and the store becomes `w = unknown(n)`.
        let next = BlockId(body.blocks.len() as u32);
        let stmts = body.blocks[bi].stmts.split_off(si);
        let term = body.blocks[bi].term.clone().unwrap();
        body.blocks.push(Block { stmts: stmts[1..].to_vec(), term: Some(term.clone()) });
        body.blocks[bi].term = Some(Terminator {
            kind: TermKind::Call {
                callee: "unknown".into(),
                args: vec![Operand::Copy(Place::local(value))],
                hidden: Vec::new(),
                dest: Place::local(slot),
                target: Some(next),
                ret_borrows: Vec::new(),
                vec_method: None,
                ret_origin: RetOrigin::Unknown,
            },
            ..term
        });
        let (st, _) = settle(&bodies, &tcx);
        let body = bodies.iter().position(|b| b.name.contains("closure")).unwrap();
        assert!(st.caps.rewritten.contains(&(body, slot)));
        assert!(st.org[&(body, slot)].contains(&OUTSIDE), "{:?}", st.org[&(body, slot)]);
    }
}
