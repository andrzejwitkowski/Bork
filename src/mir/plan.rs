//! Allocation planning on MIR (RFC 0006 section 3.3, M4b #218): which object / enum allocations need a dynamic
//! arena and which of those live for the whole program. Port of the provenance rules of `memory.rs`, as
//! flow-insensitive dataflow over `Alloc` results, local assignments and `RefOp::Store`.
//! Call conservatism is kept (no escape summaries), as in the old pass.

use std::collections::{HashMap, HashSet};

mod closures;
mod objects;
mod together;
use closures::{Captures, Index, OUTSIDE};
use objects::{Held, Identity, Objects};

use super::body::*;
use super::lease::{carries_caps, class_handle_slot, holders_of, may_hold, place_ty};
use crate::hir::NodeId;
use crate::sema::ArenaNode;
use crate::span::Span;
use crate::ty::{TyCtx, TyId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArenaClass {
    Lexical,
    Dynamic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifetimeDomain {
    Program,
    LexicalScope(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArenaPlan {
    /// The allocating expression; the key every lookup uses.
    pub node: NodeId,
    /// Where it is in the source; for display and ordering only.
    pub allocation_site: Span,
    pub class_name: String,
    pub class: ArenaClass,
    pub lifetime_domain: LifetimeDomain,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryPlan {
    pub allocations: Vec<ArenaPlan>,
    /// What the result of each callee (by mono instance name) may alias; a name that is absent is `Unknown`.
    pub result_origins: HashMap<String, RetOrigin>,
    /// Object and closure literals that go into the arena of a holder, each by the holder's node; the holder by its own
    /// (#630). Read by the builder only.
    pub together: HashMap<NodeId, NodeId>,
}

impl MemoryPlan {
    pub fn allocation_at(&self, node: NodeId) -> Option<&ArenaPlan> {
        self.allocations.iter().find(|allocation| allocation.node == node)
    }
}

type Origins = HashSet<NodeId>;

#[derive(Default)]
struct State {
    org: HashMap<(usize, Local), Origins>,
    /// What is known about particular objects: what each holds and where each is allocated.
    obj: Objects,
    /// What the text says about closures' captures.
    caps: Captures,
    /// The lifted closures.
    closure_bodies: HashSet<usize>,
    /// Who holds what, as the round began.
    index: Index,
    /// The nodes of `program` that really left the body: a closure says those to whoever makes it. The others are program-lived
    /// only because this body's own verification needs it (a `Ref` handed to a call, or returned).
    escapes: HashSet<NodeId>,
    /// Parameters whose held references reach code nobody can see.
    refs_escape: HashSet<NodeId>,
    /// Captured variables, and values captured, that may hold something nobody can name: judged on a settled state only.
    open: HashSet<(usize, Local)>,
    dynamic: HashSet<NodeId>,
    program: HashSet<NodeId>,
    returned: HashSet<NodeId>,
    /// `returned`, per body: what each body hands to its caller (the builder hoists only what it returns syntactically).
    ret_in: HashSet<(usize, NodeId)>,
    /// Bodies whose returned value has provenance the analysis could not resolve (it may alias an argument or anything
    /// unfollowable): set by the last `promote_unknown` round, i.e. on the settled state.
    ret_unresolved: HashSet<usize>,
    /// Hidden-argument ABI of every body, to map a callee's sinks to the arenas a call passes.
    abis: Vec<CallAbi>,
    /// Origins that reached a caller through a callee's result or stores: the builder never hoisted them for the caller.
    via_call: HashSet<(usize, NodeId)>,
    /// Lease-owner constraints of callees: parameter origin `0` is leased by `1` (replayed with the actual arguments).
    leases: HashSet<(NodeId, LeaseOwner)>,
    /// Callee summaries are the facts about synthetic parameter origins (`virt`), substituted at each call site.
    /// Mono instance name -> body index (`None` when two bodies share it: treated as unknown).
    ids: HashMap<String, Option<usize>>,
    /// Synthetic origin of each carrying argument of a body, by argument position.
    args: Vec<Vec<Option<NodeId>>>,
    /// Synthetic origin -> (body, argument position).
    virt: HashMap<NodeId, (usize, usize)>,
    /// A parameter's synthetic origin -> the origin standing for everything its object holds (its contents).
    inner_of: HashMap<NodeId, NodeId>,
    /// The synthetic contents origins.
    deep: HashSet<NodeId>,
    /// `inner_of` the other way round.
    contents_owner: HashMap<NodeId, NodeId>,
    /// Next free synthetic origin.
    next_syn: u32,
}

/// Who holds a counted lease on a parameter's object, as far as a callee can say.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum LeaseOwner {
    /// The callee's result sink or caller parent arena, i.e. whatever arena the call passes for it.
    Sink(Sink),
    /// As `Sink`, but a hidden strong root: a lease only if the actual target's arena is dynamic *in the caller*.
    SinkRoot(Sink),
    /// The arena of another parameter's object.
    Param(NodeId),
    /// The arena of the variable a closure holds by address (its synthetic origin). `root` as for `SinkRoot`.
    Var { var: NodeId, root: bool },
    /// The arena of every environment that runs this body.
    Env { root: bool },
}

/// One fact of a callee about its parameters' origins, replayed at a call with the actual arguments.
#[derive(Clone)]
enum Fact {
    /// Program-lived, and whether it really escapes (`State::escapes`).
    Program(NodeId, bool),
    /// The variable captured by address (its synthetic origin) may receive these.
    Rebind(NodeId, Origins),
    FieldCaps(NodeId, u32, Origins),
    RefsEscape(NodeId),
    Dynamic(NodeId),
    Returned(NodeId),
    Nested(NodeId, NodeId),
    NestedAt(NodeId, u32, Origins),
    Edge(NodeId, NodeId),
    Field(NodeId, u32, Origins),
    Bad(NodeId, u32),
    Lease(NodeId, LeaseOwner),
}

impl Fact {
    /// The nodes the fact mentions.
    fn nodes(&self) -> Vec<NodeId> {
        match self {
            Fact::Program(n, _) | Fact::Dynamic(n) | Fact::Returned(n) | Fact::Bad(n, _) | Fact::RefsEscape(n) => vec![*n],
            Fact::Nested(a, b) | Fact::Edge(a, b) => vec![*a, *b],
            Fact::NestedAt(a, _, bs) | Fact::Field(a, _, bs) | Fact::FieldCaps(a, _, bs) | Fact::Rebind(a, bs) => std::iter::once(*a).chain(bs.iter().copied()).collect(),
            Fact::Lease(t, o) => std::iter::once(*t).chain(match o { LeaseOwner::Param(q) => Some(*q), LeaseOwner::Var { var, .. } => Some(*var), _ => None }).collect(),
        }
    }
}

type Facts = HashMap<usize, Vec<Fact>>;

impl State {
    /// The origin a read out of `o` yields when `o` is a parameter's object (or already its contents).
    fn contents_of(&self, o: &NodeId) -> Option<NodeId> {
        if self.deep.contains(o) { Some(*o) } else { self.inner_of.get(o).copied() }
    }

    /// Everything the objects in `seeds` hold, transitively (nested objects and stored references).
    fn reach(&self, seeds: &Origins) -> Origins {
        let mut out = Origins::new();
        let mut work: Vec<NodeId> = seeds.iter().copied().collect();
        while let Some(n) = work.pop() {
            // A parameter's object holds, symbolically, whatever the caller's argument holds (`contents_of`): an edge like the others,
            // so a copy of a parameter keeps it, also for a node reached from another parameter's contents (#420).
            let held = self.obj.nested().iter().filter(|(a, _)| *a == n).map(|(_, b)| *b).chain(self.obj.field().iter().filter(|((a, _), _)| *a == n).flat_map(|(_, t)| t.iter().copied())).chain(self.contents_of(&n));
            for h in held.collect::<Vec<_>>() {
                if out.insert(h) {
                    work.push(h);
                }
            }
        }
        out
    }

    /// The bodies a node belongs to: a parameter's body, or every body that allocates (or received a clone of) it.
    fn owners_of(&self, n: &NodeId) -> Vec<usize> {
        match self.virt.get(n) {
            Some((b, _)) => vec![*b],
            None => self.obj.scopes().get(n).into_iter().flatten().map(|(b, _)| *b).collect::<HashSet<_>>().into_iter().collect(),
        }
    }

    /// Every fact about a body's parameters or fresh allocations, bucketed by the body it belongs to.
    fn facts(&self) -> Facts {
        let mut out = Facts::new();
        let mut put = |bodies: Vec<usize>, f: Fact| {
            let bodies: HashSet<usize> = bodies.into_iter().collect();
            for b in bodies {
                out.entry(b).or_default().push(f.clone());
            }
        };
        let virt_body = |n: &NodeId| self.virt.get(n).map(|v| vec![v.0]).unwrap_or_default();
        for n in self.program.iter().filter(|n| self.virt.contains_key(n)) {
            put(virt_body(n), Fact::Program(*n, self.escapes.contains(n)));
        }
        for n in &self.refs_escape {
            put(virt_body(n), Fact::RefsEscape(*n));
        }
        for (body, local, var, mode) in self.caps.written() {
            let sources: Origins = self.org.get(&(body, local)).into_iter().flatten().copied().filter(|n| *n != var).collect();
            if mode == crate::hir::CaptureMode::ByAddress && !sources.is_empty() {
                put(vec![body], Fact::Rebind(var, sources));
            }
        }
        // Only a closure's own field stores of closures are said where it is made; named calls are followed as before.
        for ((a, f), bs) in self.obj.fcaps() {
            let bodies: Vec<usize> = self.virt.get(a).filter(|(b, _)| self.closure_bodies.contains(b)).map(|(b, _)| *b).into_iter().collect();
            put(bodies, Fact::FieldCaps(*a, *f, bs.clone()));
        }
        for (b, n) in &self.ret_in {
            if *n == OUTSIDE {
                put(vec![*b], Fact::Returned(*n));
            }
        }
        for n in self.dynamic.iter().filter(|n| self.virt.contains_key(n)) {
            put(virt_body(n), Fact::Dynamic(*n));
        }
        for n in &self.returned {
            put(self.owners_of(n), Fact::Returned(*n));
        }
        for (t, o) in &self.leases {
            put(virt_body(t), Fact::Lease(*t, *o));
        }
        let both = |a: &NodeId, b: &NodeId| [self.owners_of(a), self.owners_of(b)].concat();
        for (a, b) in self.obj.nested() {
            put(both(a, b), Fact::Nested(*a, *b));
        }
        for ((a, f), bs) in self.obj.nested_at() {
            put(bs.iter().flat_map(|b| both(a, b)).collect(), Fact::NestedAt(*a, *f, bs.clone()));
        }
        for (a, b) in self.obj.edges() {
            put(both(a, b), Fact::Edge(*a, *b));
        }
        for ((a, f), bs) in self.obj.field() {
            put(bs.iter().flat_map(|b| both(a, b)).collect(), Fact::Field(*a, *f, bs.clone()));
        }
        for (a, f) in self.obj.bad() {
            put(self.owners_of(a), Fact::Bad(*a, *f));
        }
        out
    }

    /// The instance of `n` (allocated in a callee) that the call at `site` creates. Depth is capped: past it every
    /// instance shares the node, which only merges constraints (sound, less precise).
    fn clone_node(&mut self, site: (usize, usize), n: NodeId, here: RegionId) -> NodeId {
        if let Some(c) = self.obj.clone_at(site, n) {
            return c;
        }
        let (root, depth) = self.obj.clones().get(&n).copied().unwrap_or((n, 0));
        if depth >= 2 {
            return n;
        }
        let id = NodeId::synthetic(self.next_syn);
        self.next_syn += 1;
        self.obj.identify(id, Identity::Clone { site, original: n, root, depth: depth + 1 });
        if let Some(c) = self.obj.class_of().get(&n).cloned() {
            self.obj.identify(id, Identity::Class(&c));
        }
        if self.obj.enum_slots().contains(&n) {
            self.obj.identify(id, Identity::EnumSlot);
        }
        self.obj.identify(id, Identity::Scope(site.0, here));
        id
    }

}

impl State {
    /// The allocations `base` reaches after `proj`: a field step goes to the objects stored in *that* field of every
    /// possible owner; other steps keep the set. The flag is false unless every owner has a known, non-empty
    /// content for the requested field that was never overwritten with an unresolved value. Otherwise the result is the
    /// owner's own set (legacy fallback) and the read is *unresolved*.
    fn walk_nested(&self, base: Origins, proj: &[Proj]) -> (Origins, bool) {
        let (mut cur, mut complete) = (base, true);
        for p in proj {
            let Proj::Field(i) = p else { continue };
            let mut next = Origins::new();
            let mut known = proves(&cur) && !self.obj.bad_all().contains(i);
            for o in &cur {
                let stored = self.obj.nested_at().get(&(*o, *i));
                known &= stored.is_some_and(proves) && !self.obj.bad().contains(&(*o, *i));
                next.extend(stored.into_iter().flatten().copied());
                // A parameter's object also reaches whatever it held before the call.
                if let Some(i) = self.contents_of(o) {
                    next.insert(i);
                    known = false;
                }
            }
            complete &= known;
            if !next.is_empty() {
                cur = next;
            }
        }
        (cur, complete)
    }

    /// What a by-value copy of a value of type `ty` (origins `v`) holds. `copy_value_into` makes a new text, array or
    /// `Vec` in the destination: the copy refers to what the source referred to, never to the source itself.
    fn copied_origins(&self, tcx: &TyCtx, ty: Option<TyId>, v: Origins) -> Origins {
        match ty {
            Some(t) if tcx.is_vec(t) || tcx.is_text(t) || tcx.is_array(t) => self.reach(&v),
            // An enum slot is copied into a new slot; a node-less `Some(..)` wrapper is its payload, which is kept.
            Some(t) if tcx.enum_args(t).is_some() => {
                let (slots, mut rest): (Origins, Origins) = v.into_iter().partition(|n| self.obj.enum_slots().contains(n));
                rest.extend(self.reach(&slots));
                // A parameter's own slot stands for the caller's: the copy keeps what the parameter holds (its contents).
                let held: Vec<NodeId> = rest.iter().filter_map(|n| self.inner_of.get(n).copied()).collect();
                rest.extend(held);
                rest
            }
            _ => v,
        }
    }

    fn size(&self) -> usize {
        self.org.values().map(HashSet::len).sum::<usize>()
            + self.obj.size()
            + self.dynamic.len()
            + self.program.len()
            + self.returned.len()
            + self.ret_in.len()
            + self.via_call.len()
            + self.leases.len()
            + self.escapes.len()
            + self.refs_escape.len()
            + self.open.len()
    }

    fn mark_dynamic(&mut self, o: &Origins) {
        self.dynamic.extend(o.iter().copied());
    }

    /// Program-lived because it really leaves the body.
    fn mark_program(&mut self, o: &Origins) {
        self.mark_program_quiet(o);
        self.escapes.extend(o.iter().copied());
    }

    /// Program-lived because this body's verification needs it; a closure does not say so to whoever makes it.
    fn mark_program_quiet(&mut self, o: &Origins) {
        self.mark_dynamic(o);
        self.program.extend(o.iter().copied());
    }

    /// `owner` holds something. A write through an owner nobody can name does not vanish: what is written lives for the
    /// whole program, and the field is unresolved in every object.
    fn hold(&mut self, owner: NodeId, held: Held<'_>) {
        if owner != OUTSIDE {
            return self.obj.hold(owner, held);
        }
        match held {
            Held::Edge(t) => self.mark_program(&Origins::from([t])),
            Held::Object(inner) => {
                let mut o = self.held_refs(&Origins::from([inner]));
                o.insert(inner);
                self.mark_program(&o);
            }
            Held::ObjectsAt(i, t) => {
                let mut o = self.held_refs(t);
                o.extend(t.iter().copied());
                self.mark_program(&o);
                self.obj.taint_any(i);
            }
            Held::Refs(i, t) | Held::Caps(i, t) => {
                self.mark_program(t);
                self.obj.taint_any(i);
            }
            Held::Unresolved(i) => self.obj.taint_any(i),
        }
    }

    fn add_ref_edges(&mut self, sources: &Origins, targets: &Origins) {
        self.mark_dynamic(targets);
        if sources.is_empty() {
            self.mark_program(targets);
            return;
        }
        for s in sources {
            for t in targets {
                self.hold(*s, Held::Edge(*t));
            }
        }
    }
}

/// Whether a set of origins is evidence about where something lives. An empty one is no evidence.
fn proves(owners: &Origins) -> bool {
    !owners.is_empty() && !owners.contains(&OUTSIDE)
}

/// `inner` is `outer` or nested in it.
fn within(body: &Body, outer: RegionId, inner: RegionId) -> bool {
    outer == inner || encloses(body, outer, inner)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Sink {
    Result,
    Parent,
}

/// The owner of a counted lease (RFC 0008 5.4 `Scope(L)`): a region's arena, the arenas of some objects, or something
/// the planner cannot place (result sink, caller, root, fresh arena, an object it knows nothing about).
enum Owner {
    Region(RegionId),
    Nodes(Origins),
    External,
    /// The caller's result sink or parent arena: it outlives every scoped arena of this body, so a lease from it is
    /// confined only to a target allocated in that very arena (`State.placed`), never to a body-local scoped one.
    Returned(Sink),
    /// The variable a closure holds by address: it outlives this body.
    Var(NodeId),
    /// The environment of the closure this body is: it outlives every call.
    Env,
}

fn encloses(body: &Body, ancestor: RegionId, region: RegionId) -> bool {
    let mut cur = body.regions[region.0 as usize].parent;
    while let Some(r) = cur {
        if r == ancestor {
            return true;
        }
        cur = body.regions[r.0 as usize].parent;
    }
    false
}

/// Accumulates the origins and lifetime facts of one body into `st` (`id` keeps bodies' locals apart).
struct Pass<'a> {
    body: &'a Body,
    id: usize,
    tcx: &'a TyCtx,
    st: &'a mut State,
    sites: &'a mut HashMap<NodeId, ArenaPlan>,
}

fn analyse(body: &Body, id: usize, tcx: &TyCtx, st: &mut State, sites: &mut HashMap<NodeId, ArenaPlan>, facts: &Facts) {
    let mut pass = Pass { body, id, tcx, st, sites };
    let mut literal = 0;
    for (bi, block) in body.blocks.iter().enumerate() {
        for s in &block.stmts {
            pass.stmt(s);
            if let StmtKind::Assign(dst, Rvalue::Closure { function, captures, arena, .. }) = &s.kind {
                pass.closure_made(function, captures, dst, arena, s.region, literal, facts);
                literal += 1;
            }
        }
        match &block.term {
            // A callee with a body is summarised by its own facts; anything else keeps the conservative rule.
            Some(Terminator { kind: TermKind::Call { callee, args, hidden, dest, .. }, region, .. }) => match pass.st.ids.get(callee).copied().flatten() {
                Some(c) => {
                    // A `Ref` leaving by a call may not point into a scoped arena: the verifier (`leaves_body`) takes no
                    // callee summary, so that holds whatever the callee does with it (as `escape_args` always did).
                    for a in args {
                        if let Some(t) = pass.operand_ty(a).filter(|t| pass.tcx.is_managed_ref(*t)) {
                            // What must stay out of scoped arenas is the `Ref`'s target, not a nullable's own slot.
                            let v = pass.copied(Some(t), pass.origins(a));
                            pass.st.mark_program_quiet(&v);
                        }
                    }
                    pass.replay(c, bi, args, hidden, dest, *region, facts.get(&c).map_or(&[][..], Vec::as_slice))
                }
                None => pass.escape_args(args),
            },
            Some(Terminator { kind: TermKind::CallClosure { callee, args, dest, .. }, .. }) => pass.call_closure(callee, args, dest),
            _ => {}
        }
        // `Vec.push` / `.set` store their value arguments in a vector that outlives the call.
        if let Some(Terminator { kind: TermKind::Call { args, vec_method, .. }, .. }) = &block.term {
            if matches!(vec_method.as_deref(), Some("push" | "set")) {
                pass.vec_store(args);
            }
        }
    }
    analyse_caps(body, id, tcx, st);
}

/// #482 (D): flow-sensitive forward fixpoint for closure/holder `caps` and holder origins within one body, paired with
/// per-`(owner, field)` `State::fcaps`. Direct redefinition of a bare local kills its old `caps` and holder origins (D.2);
/// field stores update only the target allocation's field (D.1, D.3); untracked field bases fall back to `holders_of`.
fn analyse_caps(body: &Body, id: usize, tcx: &TyCtx, st: &mut State) {
    // A closure may write a rebound variable at any later call, so no write here replaces what it may hold.
    let org_of = |cur_org: &HashMap<Local, Origins>, st: &State, l: Local| -> Origins {
        let all = || st.org.get(&(id, l)).cloned().unwrap_or_default();
        let mut o = cur_org.get(&l).cloned().unwrap_or_else(all);
        if st.caps.rebound.contains(&(id, l)) {
            o.extend(all());
        }
        o
    };
    let owners_caps = |cur: &HashMap<Local, Origins>, st: &State, l: Local, initial: Origins| -> Origins {
        let mut out = cur.get(&l).cloned().unwrap_or_default();
        let mut seen = Origins::new();
        let mut work: Vec<NodeId> = initial.into_iter().collect();
        while let Some(n) = work.pop() {
            if !seen.insert(n) {
                continue;
            }
            for ((o, _), tg) in st.obj.fcaps() {
                if *o == n {
                    out.extend(tg.iter().copied());
                }
            }
            for ((o, _), next) in st.obj.nested_at() {
                if *o == n {
                    work.extend(next.iter().copied().filter(|ns| !seen.contains(ns)));
                }
            }
        }
        out
    };
    let holder_caps = |cur: &HashMap<Local, Origins>, cur_org: &HashMap<Local, Origins>, st: &State, l: Local| -> Origins {
        let org = org_of(cur_org, st, l);
        if st.caps.rebound.contains(&(id, l)) && tcx.is_callable(body.locals[l.0 as usize].ty) {
            let mut out = owners_caps(cur, st, l, org.clone());
            out.extend(org);
            return out;
        }
        owners_caps(cur, st, l, org)
    };
    // Transitively collects all `Ref` origins stored in `st.field` reachable from `seeds` via `st.nested_at` (for opaque object captures).
    let holder_ref_origins = |st: &State, seeds: Origins| -> Origins {
        let mut out = Origins::new();
        let mut seen = Origins::new();
        let mut work: Vec<NodeId> = seeds.into_iter().collect();
        while let Some(n) = work.pop() {
            if !seen.insert(n) {
                continue;
            }
            for ((o, _), tg) in st.obj.field() {
                if *o == n {
                    out.extend(tg.iter().copied());
                }
            }
            for ((o, _), next) in st.obj.nested_at() {
                if *o == n {
                    work.extend(next.iter().copied().filter(|ns| !seen.contains(ns)));
                }
            }
        }
        out
    };
    let place_caps = |cur: &HashMap<Local, Origins>, cur_org: &HashMap<Local, Origins>, st: &State, p: &Place| -> Origins {
        if p.is_bare() {
            return holder_caps(cur, cur_org, st, p.local);
        }
        let ty = place_ty(body, tcx, p);
        let is_callable_place = ty.is_none_or(|t| tcx.is_callable(t));
        let is_obj_place = !is_callable_place && ty.is_some_and(|t| tcx.holds_object(t) && !tcx.is_managed_ref(t));
        if !is_callable_place && !is_obj_place {
            return Origins::new();
        }
        let Some(k) = p.proj.iter().rposition(|pr| matches!(pr, Proj::Field(_))) else {
            return cur.get(&p.local).cloned().unwrap_or_default();
        };
        let Proj::Field(i) = p.proj[k] else { unreachable!() };
        let (owners, complete) = st.walk_nested(org_of(cur_org, st, p.local), &p.proj[..k]);
        if owners.is_empty() || !complete {
            return cur.get(&p.local).cloned().unwrap_or_default();
        }
        if is_obj_place {
            let mut next = Origins::new();
            for o in owners {
                if let Some(tg) = st.obj.nested_at().get(&(o, i)) {
                    next.extend(tg.iter().copied());
                }
            }
            return owners_caps(cur, st, p.local, next);
        }
        // Beside an owner nobody can name, what the named ones hold is still read, and so is what this local was given.
        let mut out = if owners.contains(&OUTSIDE) { cur.get(&p.local).cloned().unwrap_or_default() } else { Origins::new() };
        out.extend(owners.into_iter().filter_map(|o| st.obj.fcaps().get(&(o, i))).flatten().copied());
        out
    };
    let store_caps = |cur: &mut HashMap<Local, Origins>, cur_org: &HashMap<Local, Origins>, st: &mut State, dst: &Place, c: &Origins| {
        if dst.is_bare() || class_handle_slot(body, tcx, dst).is_some() {
            if c.is_empty() {
                cur.remove(&dst.local);
            } else {
                cur.insert(dst.local, c.clone());
            }
            return;
        }
        if c.is_empty() {
            return;
        }
        if let Some(k) = dst.proj.iter().rposition(|pr| matches!(pr, Proj::Field(_))) {
            let Proj::Field(i) = dst.proj[k] else { unreachable!() };
            let (owners, complete) = st.walk_nested(org_of(cur_org, st, dst.local), &dst.proj[..k]);
            // Through an owner nobody can name, what is stored lives for the whole program; the named owners hold it as before.
            let unnamed = owners.contains(&OUTSIDE);
            if unnamed {
                st.hold(OUTSIDE, Held::Caps(i, c));
            }
            if !owners.is_empty() && complete {
                for &o in owners.iter().filter(|o| **o != OUTSIDE) {
                    st.hold(o, Held::Caps(i, c));
                }
                if !unnamed {
                    return;
                }
            }
        }
        for l in holders_of(body, dst.local) {
            cur.entry(l).or_default().extend(c.iter().copied());
        }
    };
    let copy_step = |cur: &mut HashMap<Local, Origins>, cur_org: &mut HashMap<Local, Origins>, cur_ct: &mut HashMap<Local, Origins>, cur_ct_inc: &mut HashSet<Local>, st: &mut State, dst: &Place, src: Option<&Place>| {
        let direct = dst.is_bare() || class_handle_slot(body, tcx, dst).is_some();
        let follows = src.is_some_and(|p| if direct { carries_caps(body, tcx, p) } else { true });
        let c = match src.filter(|_| follows) {
            // Keep only direct `caps` when aliasing a tracked local so `fcaps` are not flattened across fields (D.3).
            Some(p) if direct && p.is_bare() && !org_of(cur_org, st, p.local).is_empty() => cur.get(&p.local).cloned().unwrap_or_default(),
            Some(p) => place_caps(cur, cur_org, st, p),
            None => Origins::new(),
        };
        if direct {
            if let Some(p) = src {
                let (o, _) = st.walk_nested(org_of(cur_org, st, p.local), &p.proj);
                // Plain data carries no provenance (as `Pass::add`): an `i32` read out of an object is not the object.
                if o.is_empty() || (dst.is_bare() && !carries(tcx, body.locals[dst.local.0 as usize].ty)) {
                    cur_org.remove(&dst.local);
                } else {
                    cur_org.insert(dst.local, o);
                }
                if p.is_bare() {
                    if let Some(ct) = cur_ct.get(&p.local).cloned() {
                        cur_ct.insert(dst.local, ct);
                    } else {
                        cur_ct.remove(&dst.local);
                    }
                    if cur_ct_inc.contains(&p.local) {
                        cur_ct_inc.insert(dst.local);
                    } else {
                        cur_ct_inc.remove(&dst.local);
                    }
                } else {
                    cur_ct.remove(&dst.local);
                    cur_ct_inc.remove(&dst.local);
                }
            } else {
                cur_org.remove(&dst.local);
                cur_ct.remove(&dst.local);
                cur_ct_inc.remove(&dst.local);
            }
        }
        if direct || !c.is_empty() {
            store_caps(cur, cur_org, st, dst, &c);
        }
    };

    #[derive(Clone, Default)]
    struct BlockCaps {
        caps: HashMap<Local, Origins>,
        org: HashMap<Local, Origins>,
        ct: HashMap<Local, Origins>,
        ct_inc: HashSet<Local>,
    }

    let mut block_in: Vec<BlockCaps> = vec![BlockCaps::default(); body.blocks.len()];
    let mut visited: Vec<bool> = vec![false; body.blocks.len()];
    if !visited.is_empty() {
        visited[0] = true;
    }
    let mut changed = true;
    while changed {
        changed = false;
        for (bi, block) in body.blocks.iter().enumerate() {
            if !visited[bi] {
                continue;
            }
            let mut cur = block_in[bi].caps.clone();
            let mut cur_org = block_in[bi].org.clone();
            let mut cur_ct = block_in[bi].ct.clone();
            let mut cur_ct_inc = block_in[bi].ct_inc.clone();
            for s in &block.stmts {
                match &s.kind {
                    StmtKind::Alloc { dst, .. } if dst.is_bare() => {
                        cur.remove(&dst.local);
                        cur_ct.remove(&dst.local);
                        cur_ct_inc.remove(&dst.local);
                        if let Some(node) = s.node {
                            cur_org.insert(dst.local, Origins::from([node]));
                        } else {
                            cur_org.remove(&dst.local);
                        }
                    }
                    StmtKind::Assign(dst, Rvalue::Use(op)) => copy_step(&mut cur, &mut cur_org, &mut cur_ct, &mut cur_ct_inc, st, dst, op.place()),
                    StmtKind::Move { dst, src } | StmtKind::Borrow { dst, src, .. } => copy_step(&mut cur, &mut cur_org, &mut cur_ct, &mut cur_ct_inc, st, dst, Some(src)),
                    StmtKind::CopyInto { dst, src, .. } | StmtKind::Promote { dst, src, .. } => copy_step(&mut cur, &mut cur_org, &mut cur_ct, &mut cur_ct_inc, st, dst, Some(src)),
                    StmtKind::Assign(dst, Rvalue::Closure { captures, .. }) => {
                        let mut c = Origins::new();
                        let mut targets = Origins::new();
                        let mut ct_inc = false;
                        for p in captures.iter().filter_map(Operand::place).filter(|p| p.is_bare()) {
                            let ty = body.locals[p.local.0 as usize].ty;
                            let p_org = org_of(&cur_org, st, p.local);
                            if tcx.is_managed_ref(ty) {
                                c.extend(st.copied_origins(tcx, Some(ty), p_org));
                            } else {
                                c.extend(owners_caps(&cur, st, p.local, p_org.clone()));
                                if tcx.is_callable(ty) {
                                    if st.caps.rebound.contains(&(id, p.local)) {
                                        ct_inc = true;
                                    }
                                    if let Some(ct) = cur_ct.get(&p.local) {
                                        targets.extend(ct.iter().copied());
                                        ct_inc |= cur_ct_inc.contains(&p.local);
                                    } else {
                                        ct_inc = true;
                                    }
                                } else {
                                    if (p_org.is_empty() && tcx.holds_object(ty)) || p_org.contains(&OUTSIDE) {
                                        ct_inc = true;
                                    }
                                    targets.extend(p_org.iter().copied());
                                    c.extend(holder_ref_origins(st, p_org));
                                }
                            }
                        }
                        if dst.is_bare() {
                            cur_ct.insert(dst.local, targets);
                            if ct_inc {
                                cur_ct_inc.insert(dst.local);
                            } else {
                                cur_ct_inc.remove(&dst.local);
                            }
                            cur_org.remove(&dst.local);
                        }
                        if dst.is_bare() || !c.is_empty() {
                            store_caps(&mut cur, &cur_org, st, dst, &c);
                        }
                    }
                    StmtKind::Assign(dst, _) if dst.is_bare() => {
                        cur.remove(&dst.local);
                        cur_org.remove(&dst.local);
                        cur_ct.remove(&dst.local);
                        cur_ct_inc.remove(&dst.local);
                    }
                    _ => {}
                }
            }
            if let Some(t) = &block.term {
                match &t.kind {
                    TermKind::Call { args, dest, .. } | TermKind::CallClosure { args, dest, .. } => {
                        for p in args.iter().filter_map(Operand::place) {
                            let c = place_caps(&cur, &cur_org, st, p);
                            st.mark_program(&c);
                        }
                        if let TermKind::CallClosure { callee, .. } = &t.kind {
                            if let Some(cp) = callee.place() {
                                let cc = place_caps(&cur, &cur_org, st, cp);
                                if !cc.is_empty() {
                                    let is_complete = cp.is_bare() && cur_ct.contains_key(&cp.local) && !cur_ct_inc.contains(&cp.local) && !st.caps.rebound.contains(&(id, cp.local));
                                    let mut writable = Origins::new();
                                    let mut work: Vec<NodeId> = Vec::new();
                                    for a in args.iter().filter_map(Operand::place) {
                                        let (o, _) = st.walk_nested(org_of(&cur_org, st, a.local), &a.proj);
                                        work.extend(o.into_iter());
                                    }
                                    if let Some(targets) = cp.is_bare().then(|| cur_ct.get(&cp.local)).flatten() {
                                        work.extend(targets.iter().copied());
                                    }
                                    while let Some(o) = work.pop() {
                                        if !writable.insert(o) {
                                            continue;
                                        }
                                        for ((no, _), next) in st.obj.nested_at() {
                                            if *no == o {
                                                work.extend(next.iter().copied().filter(|ns| !writable.contains(ns)));
                                            }
                                        }
                                    }
                                    let mut poisons_ref_or_obj = false;
                                    for &o in &writable {
                                        let fields = st.obj.class_of().get(&o).and_then(|c| body.classes.get(c));
                                        let nfields = fields.map_or(1, Vec::len);
                                        for fi in 0..nfields {
                                            st.hold(o, Held::Caps(fi as u32, &cc));
                                        }
                                        if fields.is_some_and(|fs| fs.iter().any(|&t| tcx.is_managed_ref(t) || (tcx.holds_object(t) && !tcx.is_callable(t)))) {
                                            poisons_ref_or_obj = true;
                                        }
                                    }
                                    if !is_complete || poisons_ref_or_obj {
                                        st.mark_program(&cc);
                                    }
                                }
                            }
                        }
                        if dest.is_bare() {
                            cur.remove(&dest.local);
                            cur_org.remove(&dest.local);
                            cur_ct.remove(&dest.local);
                            cur_ct_inc.remove(&dest.local);
                        }
                    }
                    TermKind::Return => {
                        let c = holder_caps(&cur, &cur_org, st, body.ret);
                        st.mark_program_quiet(&c);
                    }
                    _ => {}
                }
                for succ in t.kind.successors() {
                    let first = !visited[succ.0 as usize];
                    visited[succ.0 as usize] = true;
                    if first {
                        changed = true;
                    }
                    let entry = &mut block_in[succ.0 as usize];
                    for (dst_map, src_map) in [(&mut entry.caps, &cur), (&mut entry.org, &cur_org)] {
                        for (l, c) in src_map.iter().filter(|(_, c)| !c.is_empty()) {
                            let slot = dst_map.entry(*l).or_default();
                            let before = slot.len();
                            slot.extend(c.iter().copied());
                            changed |= slot.len() != before;
                        }
                    }
                    let mut all_ct_locals: HashSet<Local> = entry.ct.keys().copied().collect();
                    all_ct_locals.extend(cur_ct.keys().copied());
                    for l in all_ct_locals {
                        let in_entry = entry.ct.contains_key(&l);
                        let in_cur = cur_ct.contains_key(&l);
                        if in_entry && in_cur {
                            let slot = entry.ct.entry(l).or_default();
                            let before = slot.len();
                            slot.extend(cur_ct[&l].iter().copied());
                            changed |= slot.len() != before;
                        } else if in_cur {
                            entry.ct.insert(l, cur_ct[&l].clone());
                            if !first {
                                entry.ct_inc.insert(l);
                            }
                            changed = true;
                        } else {
                            // Present in `entry` from another predecessor but absent here => incomplete.
                            changed |= entry.ct_inc.insert(l);
                        }
                    }
                    for &l in &cur_ct_inc {
                        changed |= entry.ct_inc.insert(l);
                    }
                }
            }
        }
    }
}

impl Pass<'_> {
    fn local_origins(&self, l: Local) -> Origins {
        self.st.org.get(&(self.id, l)).cloned().unwrap_or_default()
    }

    fn origins(&self, op: &Operand) -> Origins {
        op.place().map(|p| self.resolve_place(p).0).unwrap_or_default()
    }

    /// P1' (`AdaptivePublication`): a value that flows into something typed through an adaptive `Ref<T>` may be reached
    /// by a `Back` lease, so its target loses every confinement proof. Even when the `Ref` never leaves its scope.
    fn adaptive(&self, ty: TyId) -> bool {
        self.tcx.is_adap_ref(ty) || self.tcx.data(ty).children().into_iter().any(|c| self.adaptive(c))
    }

    fn publish_if_adaptive(&mut self, ty: TyId, value: &Origins) {
        if self.adaptive(ty) {
            self.st.mark_program(value);
        }
    }

    fn resolve(&self, target: &ArenaTarget, here: RegionId) -> Owner {
        match target {
            ArenaTarget::Current => Owner::Region(here),
            ArenaTarget::Region(r) => Owner::Region(*r),
            ArenaTarget::Home(l) => match self.st.caps.param(self.id, *l) {
                Some((v, crate::hir::CaptureMode::ByAddress)) => Owner::Var(v),
                Some((_, crate::hir::CaptureMode::InPlace)) => Owner::Env,
                _ => Owner::Region(self.body.locals[l.0 as usize].region),
            },
            ArenaTarget::ObjectArena(l) => Owner::Nodes(self.local_origins(*l)),
            ArenaTarget::Root | ArenaTarget::Fresh(_) => Owner::External,
            ArenaTarget::ResultSink => Owner::Returned(Sink::Result),
            ArenaTarget::CallerParent => Owner::Returned(Sink::Parent),
        }
    }

    /// The regions of this body in which `node` is allocated (sites of other bodies are checked in their own pass).
    fn sites_of(&self, node: NodeId) -> Vec<RegionId> {
        self.st.obj.scopes().get(&node).into_iter().flatten().filter(|(b, _)| *b == self.id).map(|(_, r)| *r).collect()
    }

    /// The caller arena the allocation `n` of this body targets (`None`: this body's own regions).
    fn placed_in(&self, n: NodeId) -> Option<Sink> {
        self.st.obj.placed().get(&(self.id, n)).copied().flatten()
    }

    /// P3: a counted lease from `owner` to each of `targets` needs the owner to live inside the target's scope.
    /// Whatever cannot be shown to (unknown owner, no site in this body) leaves the target program-lived.
    /// An owner object that this body places in a caller arena (the result sink) outlives every region of the body,
    /// so it leases like that arena itself: only a target placed in the same arena is confined.
    fn confine(&mut self, owner: Owner, targets: &Origins) {
        self.confine_as(owner, targets, false)
    }

    /// `root`: the lease is a hidden strong root, which exists only for a dynamic target (decided where the target is known).
    fn confine_as(&mut self, owner: Owner, targets: &Origins, root: bool) {
        for t in targets {
            // A parameter's object belongs to the caller and outlives this body: a lease owned by this body's own regions
            // or objects is confined; one owned by a caller arena or another parameter is recorded in the summary and
            // replayed with the actual arguments (`Fact::Lease`).
            if self.st.virt.contains_key(t) {
                match &owner {
                    Owner::Region(_) => {}
                    Owner::Returned(k) => _ = self.st.leases.insert((*t, if root { LeaseOwner::SinkRoot(*k) } else { LeaseOwner::Sink(*k) })),
                    Owner::Var(v) if v == t => {}
                    Owner::Var(v) => _ = self.st.leases.insert((*t, LeaseOwner::Var { var: *v, root })),
                    Owner::Env => _ = self.st.leases.insert((*t, LeaseOwner::Env { root })),
                    Owner::Nodes(ns) if proves(ns) => {
                        for n in ns {
                            match (self.st.virt.contains_key(n), self.placed_in(*n)) {
                                (true, _) => _ = self.st.leases.insert((*t, LeaseOwner::Param(*n))),
                                (false, Some(k)) => _ = self.st.leases.insert((*t, LeaseOwner::Sink(k))),
                                // Not placed in a caller arena: this body's own object, which dies before the parameter's caller-owned
                                // object unless it is program-lived or this body knows nothing about where it lives.
                                (false, None) => {
                                    if self.st.program.contains(n) || self.sites_of(*n).is_empty() {
                                        self.st.mark_program(&Origins::from([*t]));
                                    }
                                }
                            }
                        }
                    }
                    Owner::Nodes(_) | Owner::External => self.st.mark_program(&Origins::from([*t])),
                }
                continue;
            }
            let scopes = self.sites_of(*t);
            let ok = !scopes.is_empty()
                && match &owner {
                    // An object of this body's own that a captured variable or the environment holds outlives the body.
                    Owner::External | Owner::Var(_) | Owner::Env => false,
                    Owner::Returned(k) => self.placed_in(*t) == Some(*k),
                    Owner::Region(r) => scopes.iter().all(|s| within(self.body, *s, *r)),
                    Owner::Nodes(ns) => {
                        proves(ns) && ns.iter().all(|n| {
                            if self.st.virt.contains_key(n) {
                                return false;
                            }
                            if let Some(k) = self.placed_in(*n) {
                                return self.placed_in(*t) == Some(k);
                            }
                            let owner_sites = self.sites_of(*n);
                            // A program-lived owner outlives every scope; it is re-read each round, so a later promotion of the
                            // owner (through any lease category) reconsiders this constraint.
                            !self.st.program.contains(n)
                                && !owner_sites.is_empty() && owner_sites.iter().all(|o| scopes.iter().all(|s| within(self.body, *s, *o)))
                        })
                    }
                };
            if !ok {
                self.st.mark_program(&Origins::from([*t]));
            }
        }
    }

    /// A hidden strong root (`bork_arena_root_strong_if_dynamic`) is a counted lease only when the target's arena is
    /// dynamic; a lexical one takes none. For an owner outside this body that decides the lease exists at all,
    /// so a still-lexical target is left alone (the pass re-runs when it later becomes dynamic). `targets` are what a
    /// by-value copy holds (`copied`): the payload objects, never the slot that was copied.
    fn confine_root(&mut self, owner: Owner, targets: &Origins) {
        if matches!(owner, Owner::Returned(_) | Owner::Var(_) | Owner::Env) {
            // A parameter's dynamism is the caller's to say: keep its lease, conditional, in the summary.
            let live: Origins = targets.iter().filter(|t| self.st.virt.contains_key(t) || self.st.dynamic.contains(t)).copied().collect();
            return self.confine_as(owner, &live, true);
        }
        self.confine(owner, targets)
    }

    fn add(&mut self, l: Local, more: &Origins) {
        let ty = self.ty_of(l);
        self.publish_if_adaptive(ty, more);
        // Plain data (an `i32` read out of an object) carries no provenance.
        if !more.is_empty() && carries(self.tcx, ty) {
            self.st.org.entry((self.id, l)).or_default().extend(more.iter().copied());
        }
    }

    /// Everything `l` may hold lives for the whole program.
    fn mark_local_program(&mut self, l: Local) {
        let all = self.local_origins(l);
        self.st.mark_program(&all);
    }

    /// What a by-value copy of a value of type `ty` (origins `v`) holds. `copy_value_into` makes a new text, array or
    /// `Vec` in the destination: the copy refers to what the source referred to, never to the source itself.
    fn copied(&self, ty: Option<TyId>, v: Origins) -> Origins {
        self.st.copied_origins(self.tcx, ty, v)
    }

    fn ty_of(&self, l: Local) -> TyId {
        self.body.locals[l.0 as usize].ty
    }

    /// The type of a bare local operand, if it is one.
    fn operand_ty(&self, op: &Operand) -> Option<TyId> {
        op.place().map(|p| self.ty_of(p.local))
    }

    /// Replays what callee `c` does to its parameters on the actual arguments of this call: each synthetic origin
    /// stands for the argument's own origins (and what they reach), so nothing of another call site leaks in (the
    /// summary stays parametric). A fact the callee has not derived yet is simply absent: nothing is promoted for it,
    /// the next round replays it.
    fn replay(&mut self, c: usize, bi: usize, args: &[Operand], hidden: &[ArenaTarget], dest: &Place, here: RegionId, facts: &[Fact]) {
        let actual: Vec<Origins> = args.iter().map(|a| self.origins(a)).collect();
        // The arena this call passes for each of the callee's hidden parameters, in ABI order.
        let abi = self.st.abis[c];
        let mut given = hidden.iter();
        let parent = if abi.caller_parent { given.next() } else { None };
        let result = if abi.result_sink { given.next() } else { None };
        let sink_target = |k: Sink| match k {
            Sink::Parent => parent,
            Sink::Result => result,
        };
        // The callee's fresh allocations this call creates: one instance per call site.
        let mut fresh: HashMap<NodeId, NodeId> = HashMap::new();
        for f in facts {
            for n in f.nodes() {
                if !self.st.virt.contains_key(&n) && !fresh.contains_key(&n) && self.st.obj.scopes().get(&n).is_some_and(|ss| ss.iter().any(|(b, _)| *b == c)) {
                    let inst = self.st.clone_node((self.id, bi), n, here);
                    fresh.insert(n, inst);
                }
            }
        }
        let map = |st: &State, n: NodeId| -> Origins {
            match st.virt.get(&n) {
                Some((b, k)) if *b == c => {
                    let o = actual.get(*k).cloned().unwrap_or_default();
                    if st.deep.contains(&n) { st.reach(&o) } else { o }
                }
                _ => Origins::from([fresh.get(&n).copied().unwrap_or(n)]),
            }
        };
        for f in facts {
            match f {
                Fact::Program(n, escapes) => {
                    let o = map(self.st, *n);
                    if *escapes {
                        self.st.mark_program(&o);
                    } else {
                        self.st.mark_program_quiet(&o);
                    }
                }
                Fact::RefsEscape(v) => {
                    let o = self.st.held_refs(&map(self.st, *v));
                    self.st.escape_refs(&o);
                }
                Fact::FieldCaps(a, i, bs) => {
                    let t: Origins = bs.iter().flat_map(|b| map(self.st, *b)).collect();
                    for x in map(self.st, *a) {
                        self.st.hold(x, Held::Caps(*i, &t));
                    }
                }
                // Only a closure body captures, and no call names one.
                Fact::Rebind(..) => {}
                Fact::Returned(n) if *n == OUTSIDE => {
                    if dest.is_bare() {
                        self.add(dest.local, &Origins::from([OUTSIDE]));
                    }
                }
                Fact::Dynamic(n) => {
                    let o = map(self.st, *n);
                    self.st.mark_dynamic(&o);
                }
                // The result holds what the argument held (and what it reaches): nothing is promoted here, the
                // caller's own rules see the origins flow on. The builder never hoists through a call, so whatever
                // reaches the caller's result this way is recorded in `via_call` (checked in `converge`).
                Fact::Returned(n) if self.st.virt.contains_key(n) => {
                    if !carries(self.tcx, self.ty_of(dest.local)) {
                        continue;
                    }
                    let o = map(self.st, *n);
                    self.st.via_call.extend(o.iter().map(|n| (self.id, *n)));
                    if dest.is_bare() {
                        self.add(dest.local, &o);
                    } else {
                        self.st.mark_program(&o);
                    }
                }
                // A fresh allocation of the callee: the result points to it, and it lives where this call put the
                // callee's result sink (the callee placed it there, or it stays in the callee's own regions).
                Fact::Returned(n) => {
                    if !carries(self.tcx, self.ty_of(dest.local)) {
                        continue;
                    }
                    // A node the callee returns is allocated in its result sink by lowering (the neutral MIR does not show it).
                    let callee_placed = self.st.obj.placed().get(&(c, *n)).copied().flatten().or_else(|| self.st.ret_in.contains(&(c, *n)).then_some(Sink::Result));
                    let in_caller = callee_placed.and_then(|k| match sink_target(k) {
                        Some(ArenaTarget::ResultSink) => Some(Sink::Result),
                        Some(ArenaTarget::CallerParent) => Some(Sink::Parent),
                        _ => None,
                    });
                    let inst = fresh.get(n).copied().unwrap_or(*n);
                    self.st.obj.identify(inst, Identity::Placed(self.id, in_caller));
                    self.st.obj.identify(inst, Identity::Scope(self.id, here));
                    // Not placed in this body's sink: returning it would hand out an arena the body is about to free.
                    self.st.via_call.insert((self.id, inst));
                    if dest.is_bare() {
                        self.add(dest.local, &Origins::from([inst]));
                    }
                }
                // What the callee stored into another object is held by it from now on: the holder's arena leases the
                // stored object (a holder in the result sink outlives this body's regions).
                Fact::Nested(a, b) => {
                    let (holders, inner) = (map(self.st, *a), map(self.st, *b));
                    self.st.via_call.extend(inner.iter().map(|n| (self.id, *n)));
                    // Only what the caller passed in needs the holder to outlive it; a callee's own allocation is built
                    // into its holder's arena by the builder, as in the callee body.
                    if self.st.virt.contains_key(b) {
                        self.confine(Owner::Nodes(holders.clone()), &inner);
                    }
                    for x in &holders {
                        for y in &inner {
                            self.st.hold(*x, Held::Object(*y));
                        }
                    }
                }
                Fact::NestedAt(a, i, bs) => {
                    let inner: Origins = bs.iter().flat_map(|b| map(self.st, *b)).collect();
                    let holders = map(self.st, *a);
                    self.st.via_call.extend(inner.iter().map(|n| (self.id, *n)));
                    if bs.iter().any(|b| self.st.virt.contains_key(b)) {
                        self.confine(Owner::Nodes(holders.clone()), &inner);
                    }
                    for x in holders {
                        self.st.hold(x, Held::ObjectsAt(*i, &inner));
                    }
                }
                Fact::Edge(a, b) => {
                    let (s, t) = (map(self.st, *a), map(self.st, *b));
                    self.st.add_ref_edges(&s, &t);
                }
                Fact::Field(a, i, bs) => {
                    let t: Origins = bs.iter().flat_map(|b| map(self.st, *b)).collect();
                    for x in map(self.st, *a) {
                        self.st.hold(x, Held::Refs(*i, &t));
                    }
                }
                Fact::Bad(a, i) => {
                    for x in map(self.st, *a) {
                        self.st.hold(x, Held::Unresolved(*i));
                    }
                }
                // The callee leases the parameter from a caller arena (or another parameter): the same check, on what
                // this call passes.
                Fact::Lease(t, owner) => {
                    let targets = map(self.st, *t);
                    let root = matches!(owner, LeaseOwner::SinkRoot(_));
                    let owner = match owner {
                        LeaseOwner::Param(q) => Owner::Nodes(map(self.st, *q)),
                        LeaseOwner::Sink(k) | LeaseOwner::SinkRoot(k) => match sink_target(*k) {
                            Some(a) => self.resolve(a, here),
                            None => Owner::External,
                        },
                        LeaseOwner::Var { .. } | LeaseOwner::Env { .. } => continue,
                    };
                    if root {
                        self.confine_root(owner, &targets);
                    } else {
                        self.confine(owner, &targets);
                    }
                }
            }
        }
    }

   /// Calls have no escape summaries: a record passed to one becomes program-lived.
    fn escape_args(&mut self, args: &[Operand]) {
        for a in args {
            if a.place().is_some_and(|p| p.is_bare() && self.tcx.owns_result(self.ty_of(p.local))) {
                let v = self.origins(a);
                self.st.mark_program(&v);
            }
        }
    }

    fn stmt(&mut self, s: &Statement) {
        match &s.kind {
            StmtKind::Alloc { dst, kind: AllocKind::Object { class: name } | AllocKind::EnumSlot { enum_name: name, .. }, arena } => {
                if matches!(&s.kind, StmtKind::Alloc { kind: AllocKind::EnumSlot { .. }, .. }) {
                    s.node.into_iter().for_each(|n| self.st.obj.identify(n, Identity::EnumSlot));
                }
                self.alloc(s, dst, name, arena)
            }
            StmtKind::Assign(dst, rv) => self.assign(s, dst, rv),
            StmtKind::Ref(op) => self.ref_op(op, s.region),
            // Builtins that are calls in HIR (`strongCount`, `weakCount`, intrinsics): arguments become program-lived.
            StmtKind::Intrinsic { args, .. } => self.escape_args(args),
            StmtKind::Observe { obs, object, value, .. } => {
                let v = self.origins(value);
                if let Some(t) = self.operand_ty(value) {
                    self.publish_if_adaptive(t, &v);
                }
                // The observation pin is a lease owned by its guard's region.
                self.confine(Owner::Region(self.body.locals[obs.0 as usize].region), &v);
                self.add(*object, &v);
            }
            StmtKind::Promote { dst, src, arena } | StmtKind::CopyInto { dst, src, arena } => {
                // The place being copied, not its base local: `dst.ids = src.ids` copies one field's value.
                let ty = place_ty(self.body, self.tcx, src).unwrap_or_else(|| self.ty_of(src.local));
                let v = if copy_holds_handles(self.tcx, ty) { self.copied(Some(ty), self.resolve_place(src).0) } else { Origins::new() };
                // A copy holding an object roots its arena in the destination (`root_object_arena`): neutral MIR does not
                // show that lease, so it is modelled here with the owner the copy lands in.
                let owner = self.resolve(arena, s.region);
                self.confine_root(owner, &v);
                self.add(dst.local, &v);
            }
            StmtKind::Move { dst, src } | StmtKind::Borrow { dst, src, .. } => {
                let v = self.local_origins(src.local);
                self.add(dst.local, &v);
            }
            _ => {}
        }
    }

    fn alloc(&mut self, s: &Statement, dst: &Place, name: &str, arena: &ArenaTarget) {
        let (Some(node), true) = (s.node, dst.is_bare()) else { return };
        let here = match arena {
            ArenaTarget::ResultSink => Some(Sink::Result),
            ArenaTarget::CallerParent => Some(Sink::Parent),
            _ => None,
        };
        self.st.obj.identify(node, Identity::Placed(self.id, here));
        let scope = self.body.regions[s.region.0 as usize].arena;
        self.st.obj.identify(node, Identity::Scope(self.id, s.region));
        self.st.obj.identify(node, Identity::Class(name));
        self.sites.entry(node).or_insert_with(|| ArenaPlan {
            node,
            allocation_site: s.span,
            class_name: name.to_owned(),
            class: ArenaClass::Lexical,
            lifetime_domain: LifetimeDomain::LexicalScope(scope),
        });
        self.add(dst.local, &Origins::from([node]));
    }

    fn assign(&mut self, s: &Statement, dst: &Place, rv: &Rvalue) {
        let value = match rv {
            Rvalue::Use(op) => self.origins(op),
            Rvalue::Binary(_, a, b) => {
                let mut v = self.origins(a);
                v.extend(self.origins(b));
                v
            }
            Rvalue::Unary(_, a) | Rvalue::Cast(a, _) | Rvalue::Slice { base: a, .. } => self.origins(a),
            // The environment holds what it captures, so it carries their origins.
            Rvalue::Closure { captures, arena, .. } => {
                let v: Origins = captures.iter().flat_map(|c| self.copied(self.operand_ty(c), self.origins(c))).collect();
                for c in captures {
                    if let (Some(t), o) = (self.operand_ty(c), self.origins(c)) {
                        self.publish_if_adaptive(t, &o);
                    }
                }
                // The environment holds its captures (hidden roots), owned by the arena it is allocated in.
                let owner = self.resolve(arena, s.region);
                self.confine_root(owner, &v);
                v
            }
            _ => Origins::new(),
        };
        let src_ty = match rv {
            Rvalue::Use(op) => self.operand_ty(op),
            _ => None,
        };
        match dst.proj.last() {
            None => self.assign_local(s, dst.local, &value),
            Some(Proj::Field(i)) => {
                let src = match rv {
                    Rvalue::Use(op) => op.place().filter(|p| p.is_bare()).map(|p| p.local),
                    _ => None,
                };
                self.assign_field(dst.local, *i, &value, src_ty, src)
            }
            Some(Proj::Index(_)) => self.assign_index(dst.local, &value, src_ty),
            Some(Proj::Some) => self.add(dst.local, &value),
            _ => {}
        }
    }

    /// `x = value` on a whole local: the return slot, or a variable / result temp assigned from an inner region.
    fn assign_local(&mut self, s: &Statement, local: Local, value: &Origins) {
        let decl = &self.body.locals[local.0 as usize];
        self.add(local, value);
        if self.tcx.is_managed_ref(decl.ty) {
            let region = decl.region;
            self.confine(Owner::Region(region), value);
        }
        if local == self.body.ret {
            if self.tcx.is_managed_ref(decl.ty) {
                self.st.mark_program_quiet(value);
            } else if carries(self.tcx, decl.ty) {
                self.st.returned.extend(value.iter().copied());
                self.st.ret_in.extend(value.iter().map(|n| (self.id, *n)));
            }
        } else if encloses(self.body, decl.region, s.region)
            && (decl.kind == LocalKind::Var || (decl.kind == LocalKind::Temp && self.tcx.owns_result(decl.ty)))
        {
            self.mark_local_program(local);
        }
    }

    /// A nested object stored in an object, or a `Ref` array stored in a field.
    fn assign_field(&mut self, local: Local, field: u32, value: &Origins, src_ty: Option<TyId>, src: Option<Local>) {
        let tcx = self.tcx;
        if src_ty.is_some_and(|t| tcx.array_elem(t).is_some_and(|e| tcx.is_managed_ref(e))) {
            self.st.mark_program(value);
        } else if src_ty.is_some_and(|t| tcx.holds_object(t)) {
            let owners = self.local_origins(local);
            // A node-less slot is the `Some(..)` wrapper: it passes the payload's origins on.
            if owners.is_empty() {
                self.add(local, value);
            }
            // #604: what an object that outlives its block takes under a `val` has to live as long, so that the builder can
            // build the object beside it. Only what this body allocates: an object a callee made keeps its own plan. The
            // builder need not move anything, so the promotion has to change nothing by itself. In a body without a result
            // arena the content's own arena is rooted where the content would be anyway. An arena of its own is younger than
            // the region's, though, and age decides whether a reference counts: content that may hold one stays as it is.
            let named = src.is_some_and(|l| self.body.locals[l.0 as usize].kind == LocalKind::Val)
                && !self.body.abi.result_sink
                && !src_ty.is_some_and(|t| may_hold(self.body, tcx, t, |tcx, t| tcx.is_managed_ref(t) || tcx.is_callable(t)));
            for owner in owners {
                if named && self.kept_past_its_block(owner) {
                    let own: Origins = value.iter().copied().filter(|n| self.sites.contains_key(n) && !self.sites_of(*n).is_empty()).collect();
                    self.st.mark_program_quiet(&own);
                }
                for inner in value {
                    self.st.hold(owner, Held::Object(*inner));
                    self.st.hold(owner, Held::ObjectsAt(field, &Origins::from([*inner])));
                }
            }
        }
    }

    /// Whether `n`, or an object it is built into, lives past the block that made it.
    fn kept_past_its_block(&self, n: NodeId) -> bool {
        let mut at = vec![n];
        let mut i = 0;
        while let Some(&n) = at.get(i) {
            if self.st.program.contains(&n) && self.st.dynamic.contains(&n) {
                return true;
            }
            for (outer, inner) in self.st.obj.nested() {
                if *inner == n && !at.contains(outer) {
                    at.push(*outer);
                }
            }
            i += 1;
        }
        false
    }

    /// An array literal carries the origins of its elements; a `Ref` element makes them program-lived.
    fn assign_index(&mut self, local: Local, value: &Origins, src_ty: Option<TyId>) {
        self.add(local, value);
        if src_ty.is_some_and(|t| self.tcx.is_managed_ref(t)) {
            self.mark_local_program(local);
        }
    }

    fn vec_store(&mut self, args: &[Operand]) {
        // A pushed closure holds the objects its `Ref` captures reach, so they outlive the pushing scope too.
        let pushes_ref = args.last().and_then(|a| self.operand_ty(a)).is_some_and(|t| self.tcx.is_managed_ref(t) || self.tcx.is_callable(t));
        if pushes_ref {
            // What is pushed (and what its closure captured) outlives the pushing scope; the vector holding it is
            // judged by its own leases, not promoted for holding a reference.
            let pushed = args.last().map(|a| self.origins(a)).unwrap_or_default();
            self.st.mark_program(&pushed);
        }
    }

    /// The counted lease a `Ref` held in the local `dst` makes: its owner is the region the local was declared in.
    fn local_lease(&mut self, dst: &Place, v: &Origins) {
        let region = self.body.locals[dst.local.0 as usize].region;
        self.confine(Owner::Region(region), v);
    }

    fn ref_op(&mut self, op: &RefOp, here: RegionId) {
        match op {
            RefOp::Create { dst, source, object, .. } => {
                let v = self.origins(object);
                self.st.mark_dynamic(&v);
                // The counted handle is owned by `source`, not necessarily by the region the temp was declared in.
                let owner = self.resolve(source, here);
                self.confine(owner, &v);
                self.add(dst.local, &v);
            }
            RefOp::Clone { dst, src } => {
                let v = self.clone_origins(src);
                self.local_lease(dst, &v);
                self.add(dst.local, &v);
            }
            RefOp::MoveOut { dst, src } => {
                let v = self.local_origins(src.local);
                self.local_lease(dst, &v);
                self.add(dst.local, &v);
            }
            RefOp::Rehome { dst, value, owner, .. } => {
                let v = self.origins(value);
                let owner = self.resolve(owner, here);
                self.confine(owner, &v);
                self.add(dst.local, &v);
            }
            RefOp::Store { slot, value, owner, .. } => {
                self.ref_store(slot, value);
                let v = self.origins(value);
                let owner = self.resolve(owner, here);
                self.confine(owner, &v);
            }
            RefOp::Count { value, .. } => {
                let v = self.origins(value);
                self.st.mark_program(&v);
            }
            _ => {}
        }
    }

    /// The allocations `base` reaches after `proj`: a field step goes to the objects stored in *that* field of every
    /// possible owner; other steps keep the set. The flag is false unless every owner has a known, non-empty
    /// content for the requested field that was never overwritten with an unresolved value. Otherwise the result is the
    /// owner's own set (legacy fallback) and the read is *unresolved*.
    fn walk(&self, base: Origins, proj: &[Proj]) -> (Origins, bool) {
        self.st.walk_nested(base, proj)
    }

    /// What a place read may reach, and whether that is complete.
    fn resolve_place(&self, p: &Place) -> (Origins, bool) {
        self.walk(self.local_origins(p.local), &p.proj)
    }

    /// Every possible owner has a known, non-empty target set stored in field `i`.
    fn field_known(&self, owners: &Origins, i: u32) -> bool {
        proves(owners)
            && !self.st.obj.bad_all().contains(&i)
            && owners.iter().all(|o| self.st.obj.field().get(&(*o, i)).is_some_and(proves) && !self.st.obj.bad().contains(&(*o, i)))
    }

    /// A `Ref` read out of a field holds what was stored into that field, along the whole path (`h.inner.r`); any other
    /// copy keeps its source's origins. An empty result is "unknown" unless the source local is proven empty.
    fn clone_origins(&self, src: &Operand) -> Origins {
        let Some(p) = src.place() else { return Origins::new() };
        let Some(Proj::Field(i)) = p.proj.last() else { return self.local_origins(p.local) };
        let owners = self.walk(self.local_origins(p.local), &p.proj[..p.proj.len() - 1]).0;
        let mut out = Origins::new();
        for source in owners {
            if let Some(stored) = self.st.obj.field().get(&(source, *i)) {
                out.extend(stored.iter().copied());
            }
            // A parameter's field holds whatever the caller put there: the clone reaches the parameter.
            if let Some(i) = self.st.contents_of(&source) {
                out.insert(i);
            }
        }
        out
    }

    fn ref_store(&mut self, slot: &Place, value: &Operand) {
        let targets = self.origins(value);
        if let Some(t) = self.operand_ty(value) {
            self.publish_if_adaptive(t, &targets);
        }
        if let Some(Proj::Index(_)) = slot.proj.last() {
            self.add(slot.local, &targets);
            self.mark_local_program(slot.local);
            return;
        }
        // A captured variable is not an object with edges: what it receives is said to whoever made the closure (`Rebind`).
        if slot.is_bare() && self.st.caps.param(self.id, slot.local).is_some() {
            self.st.mark_dynamic(&targets);
            self.add(slot.local, &targets);
            return;
        }
        let last_field = slot.proj.iter().rposition(|p| matches!(p, Proj::Field(_)));
        let prefix = &slot.proj[..last_field.unwrap_or(0)];
        let sources = self.walk(self.local_origins(slot.local), prefix).0;
        self.st.add_ref_edges(&sources, &targets);
        if slot.is_bare() && self.st.caps.tracks(self.id, slot.local) {
            self.add(slot.local, &targets);
        }
        let field = last_field.and_then(|k| if let Proj::Field(i) = slot.proj[k] { Some(i) } else { None });
        if let Some(i) = field {
            for source in sources {
                self.st.hold(source, Held::Refs(i, &targets));
            }
        }
    }
}

fn converge(bodies: &[Body], tcx: &TyCtx, st: &mut State, sites: &mut HashMap<NodeId, ArenaPlan>) {
    loop {
        let before = st.size();
        let facts = st.facts();
        count!(plan_rounds, 1);
        count!(plan_facts, facts.values().map(Vec::len).sum::<usize>());
        st.index = Index::of(st);
        for (id, body) in bodies.iter().enumerate() {
            analyse(body, id, tcx, st, sites, &facts);
        }
        // Lifetimes spread along edges and nesting until nothing changes.
        loop {
            let mut grew = false;
            // The builder hoists a value into the result sink only along a syntactic return. What reached this body
            // through a call and then leaves it in the result, without being placed in that sink, outlives every region.
            // An instance and its original are one allocation in the plan: what one needs, the other gets.
            let pairs: Vec<_> = st.obj.clones().iter().map(|(c, (o, _))| (*c, *o)).collect();
            for (c, o) in pairs {
                for (from, to) in [(c, o), (o, c)] {
                    if st.program.contains(&from) && !st.program.contains(&to) {
                        st.mark_program(&Origins::from([to]));
                        grew = true;
                    }
                    if st.dynamic.contains(&from) && !st.dynamic.contains(&to) {
                        st.mark_dynamic(&Origins::from([to]));
                        grew = true;
                    }
                }
            }
            // A dynamic allocation its own body returns lives in an arena rooted at the result sink: a scoped dynamic arena
            // hangs off the body's region and would be freed on return.
            let rets: Vec<_> = st.ret_in.iter().copied().collect();
            for (b, n) in rets {
                if st.dynamic.contains(&n) && !st.program.contains(&n) && st.obj.scopes().get(&n).is_some_and(|ss| ss.iter().any(|(sb, _)| *sb == b)) {
                    st.mark_program(&Origins::from([n]));
                    grew = true;
                }
            }
            let via: Vec<_> = st.via_call.iter().copied().collect();
            for (b, n) in via {
                if st.ret_in.contains(&(b, n)) && !st.program.contains(&n) && st.obj.placed().get(&(b, n)).copied().flatten().is_none() {
                    st.mark_program(&Origins::from([n]));
                    grew = true;
                }
            }
            let nested: Vec<_> = st.obj.nested().iter().copied().collect();
            for (owner, inner) in &nested {
                let bodies: Vec<usize> = st.ret_in.iter().filter(|(_, n)| n == owner).map(|(b, _)| *b).collect();
                for b in bodies {
                    grew |= st.ret_in.insert((b, *inner));
                }
            }
            for (owner, inner) in nested {
                if st.returned.contains(&owner) {
                    grew |= st.returned.insert(inner);
                }
            }
            let edges: Vec<_> = st.obj.edges().iter().copied().collect();
            for (source, target) in edges {
                let escapes = st.escapes.contains(&source) || st.returned.contains(&source);
                if escapes && !st.escapes.contains(&target) {
                    st.mark_program(&Origins::from([target]));
                    grew = true;
                } else if st.program.contains(&source) && !st.program.contains(&target) {
                    st.mark_program_quiet(&Origins::from([target]));
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        if st.size() == before {
            break;
        }
    }
}

/// The class names of the targets of every adaptive `Ref<T>` inside `ty`; `None` when a target is not a class.
fn adaptive_targets(tcx: &TyCtx, ty: TyId, out: &mut Vec<Option<String>>) {
    if let crate::ty::TyData::AdapRef(inner) = tcx.data(ty) {
        out.push(crate::mono::class_instance_name(tcx, *inner));
    }
    for c in tcx.data(ty).children() {
        adaptive_targets(tcx, c, out);
    }
}

/// Whether a value of `ty` can carry a reference or an object, i.e. whether its provenance matters.
/// What a by-value copy (`CopyInto`) keeps of its source: new storage for text, arrays and `Vec`s, so only the handles the
/// elements hold; never the source's own arena.
pub(crate) fn copy_holds_handles(tcx: &TyCtx, ty: TyId) -> bool {
    if tcx.is_text(ty) || tcx.is_string(ty) {
        return false;
    }
    match tcx.array_elem(ty).or_else(|| tcx.vec_elem(ty)) {
        Some(elem) => carries(tcx, elem),
        None => carries(tcx, ty),
    }
}

pub(crate) fn carries(tcx: &TyCtx, ty: TyId) -> bool {
    tcx.is_managed_ref(ty)
        || tcx.holds_object(ty)
        || tcx.is_callable(ty)
        || tcx.array_elem(ty).is_some()
        || tcx.vec_elem(ty).is_some()
        || tcx.data(ty).children().into_iter().any(|c| carries(tcx, c))
}

/// Provenance is complete (RFC 0008 P1', "unknown never safe"). On the settled state, a local is *unresolved* when
/// - it is an argument or a call result, or a place read the origins cannot follow (seeds);
/// - it holds no origin and is not provably empty (all of its definitions are the literal `None` or copies of
///   provably empty locals); or
/// - any value that flows into one of its definitions is unresolved (a join of a known and an unknown alternative).
/// Every allocation of the target class of an unresolved adaptive `Ref<T>` is published. Returns whether that promoted
/// something new.
fn promote_unknown(bodies: &[Body], tcx: &TyCtx, st: &mut State) -> bool {
    // Anything it adds (a promotion, a tainted field) feeds the next `converge` round, not only a growing `program`.
    let before = st.size();
    let mut dummy = HashMap::new();
    let mut hits = Origins::new();
    let mut ret_unres: HashSet<usize> = HashSet::new();
    // Memory locations (owner allocation, field index) that may hold a value of unresolved provenance: a store of an
    // unresolved value taints the field for every alias of the owner. `bad_all`: the owner was unknown, so any owner.
    loop {
    ret_unres.clear();
    let bad_before = st.obj.bad().len() + st.obj.bad_all().len();
    for (id, body) in bodies.iter().enumerate() {
        let carrying = |l: Local| carries(tcx, body.locals[l.0 as usize].ty);
        let mut seeds: HashSet<Local> = HashSet::new();
        // What an operation the analysis cannot follow wrote: unknown even where it is a parameter.
        let mut unfollowed: HashSet<Local> = HashSet::new();
        let mut flows: Vec<(Local, Local)> = Vec::new();
        let mut defined: HashSet<Local> = HashSet::new();
        {
            let pass = Pass { body, id, tcx, st: &mut *st, sites: &mut dummy };
            for (i, decl) in body.locals.iter().enumerate() {
                if decl.kind == LocalKind::Arg {
                    seeds.insert(Local(i as u32));
                }
                if pass.st.org.get(&(id, Local(i as u32))).is_some_and(|o| o.contains(&OUTSIDE)) {
                    seeds.insert(Local(i as u32));
                }
            }
            let collect = |walk: &mut dyn FnMut(&mut dyn FnMut(Use<'_>))| {
                let (mut srcs, mut defs) = (Vec::new(), Vec::new());
                walk(&mut |u| match u {
                    Use::Op(op) => srcs.extend(op.place().map(|p| p.local)),
                    Use::Read(p) | Use::Consume(p) => srcs.push(p.local),
                    Use::Def(p) => defs.push(p.local),
                    _ => {}
                });
                (srcs, defs)
            };
            let scan = |flows: &mut Vec<(Local, Local)>, defined: &mut HashSet<Local>, walk: &mut dyn FnMut(&mut dyn FnMut(Use<'_>))| {
                let (srcs, defs) = collect(walk);
                for d in &defs {
                    defined.insert(*d);
                    for s in &srcs {
                        flows.push((*s, *d));
                    }
                }
                defs
            };
            for block in &body.blocks {
                for s in &block.stmts {
                    let defs = scan(&mut flows, &mut defined, &mut |f| s.kind.walk(f));
                    // Operations that define through `Use::Local` or write memory are modelled one by one (`Use::Local` is
                    // not a definition in general).
                    match &s.kind {
                        // The observed object is what the observed reference points to.
                        StmtKind::Observe { object, value, .. } => flows.extend(value.place().map(|p| (p.local, *object))),
                        // A buffer slot holds what was stored in it; reads out of buffers are not tracked per slot.
                        StmtKind::Intrinsic { op: IntrinsicOp::SlotStore, args, .. } => {
                            if let (Some(buf), Some(v)) = (args.first().and_then(Operand::place), args.get(2).and_then(Operand::place)) {
                                flows.push((v.local, buf.local));
                            }
                        }
                        StmtKind::Intrinsic { op: IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake | IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw, dst: Some(d), .. } => {
                            seeds.insert(d.local);
                            unfollowed.insert(d.local);
                        }
                        _ => {}
                    }
                    // A place read the analysis cannot follow leaves its destination unresolved.
                    let read = match &s.kind {
                        StmtKind::Assign(_, Rvalue::Use(op)) => op.place().filter(|p| !pass.resolve_place(p).1),
                        // The last field is looked up in `field` (what was stored), only the prefix is walked.
                        StmtKind::Ref(RefOp::Clone { src, .. }) => src.place().filter(|p| match p.proj.last() {
                            Some(Proj::Field(i)) => {
                                let (owners, complete) = pass.walk(pass.local_origins(p.local), &p.proj[..p.proj.len() - 1]);
                                !complete || !pass.field_known(&owners, *i)
                            }
                            _ => !pass.resolve_place(p).1,
                        }),
                        _ => None,
                    };
                    if read.is_some() {
                        unfollowed.extend(defs.iter().copied());
                        seeds.extend(defs);
                    }
                }
                if let Some(t) = &block.term {
                    if let TermKind::Match { scrutinee, arms } = &t.kind {
                        // A pattern binding takes what the scrutinee holds.
                        for arm in arms {
                            for (bound, place) in &arm.bindings {
                                flows.push((place.local, *bound));
                                flows.push((scrutinee.local, *bound));
                            }
                        }
                    }
                    let defs = scan(&mut flows, &mut defined, &mut |f| t.kind.walk(f));
                    if matches!(t.kind, TermKind::Call { .. } | TermKind::CallClosure { .. }) {
                        unfollowed.extend(defs.iter().copied());
                        seeds.extend(defs);
                    }
                }
            }
        }
        let has_origin = |l: Local| st.org.get(&(id, l)).is_some_and(|o| !o.is_empty());
        // Provably empty: greatest fixpoint over copies, starting from the carrying locals that hold nothing.
        let mut empty: HashSet<Local> = (0..body.locals.len() as u32)
            .map(Local)
            .filter(|l| carrying(*l) && !has_origin(*l) && !seeds.contains(l) && defined.contains(l))
            .collect();
        loop {
            let drop: Vec<Local> = flows.iter().filter(|(s, d)| empty.contains(d) && carrying(*s) && !empty.contains(s)).map(|(_, d)| *d).collect();
            if drop.is_empty() {
                break;
            }
            for d in drop {
                empty.remove(&d);
            }
        }
        let mut unresolved: HashSet<Local> = seeds.clone();
        unresolved.extend((0..body.locals.len() as u32).map(Local).filter(|l| carrying(*l) && !has_origin(*l) && !empty.contains(l)));
        loop {
            let grown: Vec<Local> = flows.iter().filter(|(s, d)| unresolved.contains(s) && carrying(*s) && !unresolved.contains(d)).map(|(_, d)| *d).collect();
            if grown.is_empty() {
                break;
            }
            unresolved.extend(grown);
        }
        if unresolved.contains(&body.ret) {
            ret_unres.insert(id);
        }
        open_captures(body, id, tcx, st, &unfollowed, &empty, &flows);
        // A write of an unresolved value taints the field it writes, for every alias of the owner: `RefOp::Store` for
        // `Ref` fields, a plain `Assign` through a field projection for object fields (`store_owned`).
        let mut tainted: Vec<(Option<Vec<NodeId>>, u32)> = Vec::new();
        {
            let pass = Pass { body, id, tcx, st: &mut *st, sites: &mut dummy };
            for s in body.blocks.iter().flat_map(|b| &b.stmts) {
                let (slot, v) = match &s.kind {
                    StmtKind::Ref(RefOp::Store { slot, value, .. }) => (slot, value.place()),
                    StmtKind::Assign(slot, Rvalue::Use(value)) => (slot, value.place()),
                    _ => continue,
                };
                let Some(v) = v else { continue };
                let Some(k) = slot.proj.iter().rposition(|p| matches!(p, Proj::Field(_))) else { continue };
                let Proj::Field(i) = slot.proj[k] else { continue };
                if !(unresolved.contains(&v.local) && carrying(v.local)) {
                    continue;
                }
                let (owners, complete) = pass.walk(pass.local_origins(slot.local), &slot.proj[..k]);
                if complete && !owners.is_empty() && !unresolved.contains(&slot.local) {
                    tainted.push((Some(owners.into_iter().collect()), i));
                } else {
                    tainted.push((None, i));
                }
            }
        }
        for (owners, i) in tainted {
            match owners {
                Some(owners) => owners.into_iter().for_each(|o| st.hold(o, Held::Unresolved(i))),
                None => st.obj.taint_any(i),
            }
        }
        for l in unresolved {
            let mut targets = Vec::new();
            adaptive_targets(tcx, body.locals[l.0 as usize].ty, &mut targets);
            for target in targets {
                hits.extend(st.obj.class_of().iter().filter(|(_, c)| target.as_ref().is_none_or(|t| *c == t)).map(|(n, _)| *n));
            }
        }
    }
    if st.obj.bad().len() + st.obj.bad_all().len() == bad_before {
        break;
    }
    }
    st.ret_unresolved = ret_unres;
    st.mark_program(&hits);
    st.size() != before
}

/// Gives every carrying argument of every body a synthetic origin, and indexes bodies by name. Every body with a
/// unique name starts at the bottom summary (no effects), so a callee not analysed yet is never "unknown".
fn seed_params(bodies: &[Body], tcx: &TyCtx, st: &mut State) {
    // Index 0 is `OUTSIDE`: program-lived, dynamic, and its own contents.
    st.mark_program_quiet(&Origins::from([OUTSIDE]));
    st.deep.insert(OUTSIDE);
    let mut next = 1u32;
    for (id, body) in bodies.iter().enumerate() {
        st.abis.push(body.abi);
        st.ids.entry(body.name.clone()).and_modify(|e| *e = None).or_insert(Some(id));
        let mut args = Vec::new();
        for (i, decl) in body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg) {
            if !carries(tcx, decl.ty) {
                args.push(None);
                continue;
            }
            let v = NodeId::synthetic(next);
            next += 1;
            st.virt.insert(v, (id, args.len()));
            let inner = NodeId::synthetic(next);
            next += 1;
            st.virt.insert(inner, (id, args.len()));
            st.inner_of.insert(v, inner);
            st.contents_owner.insert(inner, v);
            st.deep.insert(inner);
            st.org.insert((id, Local(i as u32)), Origins::from([v]));
            // An argument typed through adaptive `Ref<T>` publishes what it points to (P1').
            let mut targets = Vec::new();
            adaptive_targets(tcx, decl.ty, &mut targets);
            if !targets.is_empty() {
                st.mark_program(&Origins::from([v]));
            }
            args.push(Some(v));
        }
        st.args.push(args);
    }
    st.next_syn = next;
    st.closure_bodies = bodies.iter().enumerate().filter(|(_, b)| !b.env_modes.is_empty()).map(|(i, _)| i).collect();
    st.caps = Captures::of(bodies, tcx, &st.ids, &st.args);
}

/// #565: on the settled state, a captured variable or a captured value that holds something nobody can name. A written
/// variable then takes `OUTSIDE` and whatever flows into it, which has to outlive it.
fn open_captures(body: &Body, id: usize, tcx: &TyCtx, st: &mut State, unfollowed: &HashSet<Local>, empty: &HashSet<Local>, flows: &[(Local, Local)]) {
    let carrying = |l: Local| carries(tcx, body.locals[l.0 as usize].ty);
    let watched: Vec<Local> = (0..body.locals.len() as u32).map(Local).filter(|l| st.caps.tracks(id, *l) && carrying(*l)).collect();
    if watched.is_empty() {
        return;
    }
    let arg = |l: Local| body.locals[l.0 as usize].kind == LocalKind::Arg;
    let has_origin = |l: Local| st.org.get(&(id, l)).is_some_and(|o| !o.is_empty());
    // A parameter is named by its synthetic origin, so it is no unknown by itself.
    let outside = |l: Local| st.org.get(&(id, l)).is_some_and(|o| o.contains(&OUTSIDE));
    let mut into: HashMap<Local, Vec<Local>> = HashMap::new();
    for &(s, d) in flows {
        into.entry(s).or_default().push(d);
    }
    let grow = |mut set: HashSet<Local>| {
        let mut work: Vec<Local> = set.iter().copied().filter(|l| carrying(*l)).collect();
        while let Some(s) = work.pop() {
            for &d in into.get(&s).into_iter().flatten() {
                if set.insert(d) && carrying(d) {
                    work.push(d);
                }
            }
        }
        set
    };
    // Nothing at all is known of these: what a captured value may be is then no better than "from outside".
    let lost = grow((0..body.locals.len() as u32).map(Local).filter(|l| outside(*l) || (!arg(*l) && carrying(*l) && !has_origin(*l) && !empty.contains(l))).collect());
    // A written variable is stricter: a call's result may be anything even where some of it is known (`w = same(n)`).
    let unknown = grow(lost.iter().chain(unfollowed).copied().collect());
    // Who flows into whom the other way round, built for the first written variable only.
    let mut back: Option<HashMap<Local, Vec<Local>>> = None;
    for l in watched.into_iter().filter(|l| carrying(*l)) {
        let written = st.caps.rewritten.contains(&(id, l));
        if !(if written { &unknown } else { &lost }).contains(&l) {
            continue;
        }
        st.open.insert((id, l));
        if !written {
            continue;
        }
        let back = back.get_or_insert_with(|| {
            let mut back: HashMap<Local, Vec<Local>> = HashMap::new();
            for &(s, d) in flows {
                back.entry(d).or_default().push(s);
            }
            back
        });
        let (mut from, mut work) = (HashSet::from([l]), vec![l]);
        while let Some(d) = work.pop() {
            for &s in back.get(&d).into_iter().flatten() {
                if from.insert(s) {
                    work.push(s);
                }
            }
        }
        let mut sources: Origins = from.into_iter().filter(|s| *s != l && carrying(*s)).flat_map(|s| st.org.get(&(id, s)).into_iter().flatten().copied()).collect();
        sources.insert(OUTSIDE);
        let mut dummy = HashMap::new();
        let mut pass = Pass { body, id, tcx, st: &mut *st, sites: &mut dummy };
        pass.add(l, &sources);
        sources.remove(&OUTSIDE);
        if pass.takes_lease(pass.ty_of(l)) {
            let owner = pass.resolve(&ArenaTarget::Home(l), RegionId(0));
            pass.confine(owner, &sources);
        }
    }
}

/// Plan of every object / enum allocation in `bodies`, sorted by source position like `memory::plan`.
pub fn derive_memory_plan(bodies: &[Body], tcx: &TyCtx) -> MemoryPlan {
    let (st, sites) = settle(bodies, tcx);
    plan_of(bodies, tcx, st, sites)
}

/// The fixed point of every body's facts, before anything is read off it.
fn settle(bodies: &[Body], tcx: &TyCtx) -> (State, HashMap<NodeId, ArenaPlan>) {
    let mut st = State::default();
    let mut sites = HashMap::new();
    seed_params(bodies, tcx, &mut st);
    // Provenance facts only grow and promotion is irreversible, so this reaches one fixed point whatever the body order.
    // "No origins" is judged on a settled state only (`promote_unknown`), then the analysis runs again.
    loop {
        converge(bodies, tcx, &mut st, &mut sites);
        if !promote_unknown(bodies, tcx, &mut st) {
            break;
        }
    }
    (st, sites)
}

fn plan_of(bodies: &[Body], tcx: &TyCtx, st: State, sites: HashMap<NodeId, ArenaPlan>) -> MemoryPlan {
    let mut allocations: Vec<ArenaPlan> = sites.into_values().collect();
    for a in &mut allocations {
        if st.dynamic.contains(&a.node) {
            a.class = ArenaClass::Dynamic;
        }
        if st.program.contains(&a.node) {
            a.lifetime_domain = LifetimeDomain::Program;
        }
    }
    // `sites` is a hash map: instances of one generic function share a span, so break the tie by name.
    allocations.sort_by(|a, b| (a.allocation_site.start, &a.class_name).cmp(&(b.allocation_site.start, &b.class_name)));
    // The result of a callee is `Fresh` only when its return value is resolved: no return path can forward, hold or read an
    // argument (`promote_unknown`'s flow closure marks every value derived from an argument, a call result or an unfollowable
    // read unresolved, which includes `return move param`, a conditional mix of fresh and forwarded, a recursive or nested
    // call result and a closure call). A returned reference or closure keeps its argument dependencies in the verifier.
    let mut result_origins = HashMap::new();
    for (id, body) in bodies.iter().enumerate() {
        let ret_ty = body.locals[body.ret.0 as usize].ty;
        let unique = st.ids.get(&body.name).copied().flatten() == Some(id);
        // Resolved is not enough: a returned object may *retain* an argument (`fill(&rw h, move p)` stores it in `h`). Nothing the
        // returned value reaches may be a parameter's origin. (Checked last: `reach` scans the program-wide edge sets.)
        if !(unique && !st.ret_unresolved.contains(&id) && !tcx.is_managed_ref(ret_ty) && !tcx.is_callable(ret_ty)) {
            continue;
        }
        let seeds = st.org.get(&(id, body.ret)).cloned().unwrap_or_default();
        // Nor something nobody can name, also not in a closure one of its fields holds.
        let outside = seeds.contains(&OUTSIDE) || st.reach_all(&seeds).contains(&OUTSIDE);
        if !outside && !(seeds.iter().chain(st.reach(&seeds).iter()).any(|n| st.virt.contains_key(n))) {
            result_origins.insert(body.name.clone(), RetOrigin::Fresh);
        }
    }
    MemoryPlan { allocations, result_origins, together: together::together(bodies, tcx, &st) }
}

/// `ArenaNode::id`s of the regions of `body` that need a real `arena_push` (RFC 0006 3.3): the function root, and
/// every region that, itself or through a nested region, allocates, registers a drop, creates a dynamic arena or
/// observes a presence guard. `body` must come from `build_program_neutral` so that every region is visible.
pub fn derive_push(body: &Body, bodies: &[Body]) -> HashSet<usize> {
    let mut out = HashSet::from([body.regions[0].arena]);
    for s in body.blocks.iter().flat_map(|b| &b.stmts) {
        // A presence guard pushes its own region only (its ancestors have to allocate on their own).
        if matches!(s.kind, StmtKind::ObservationRegister { .. }) {
            out.insert(body.regions[s.region.0 as usize].arena);
        }
        let needs = match &s.kind {
            StmtKind::Alloc { arena, .. }
            | StmtKind::RegisterDrop { arena, .. }
            | StmtKind::CopyInto { arena, .. }
            | StmtKind::Promote { arena, .. } => lands_here(arena),
            StmtKind::ArenaCreateDynamic { .. } => true,
            // A closure with captures allocates its environment (none: a constant global).
            StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) => !captures.is_empty() && lands_here(arena),
            StmtKind::Intrinsic { arena, .. } => arena.as_ref().is_some_and(lands_here),
            _ => false,
        };
        if needs || has_str(&s.kind) {
            mark(body, &mut out, s.region);
        }
    }
    for t in body.blocks.iter().filter_map(|b| b.term.as_ref()) {
        if matches!(&t.kind, TermKind::Call { args, .. } | TermKind::CallClosure { args, .. } if args.iter().any(is_str)) {
            mark(body, &mut out, t.region);
        }
        // A closure that returns a value allocated in the caller's sink allocates here too: the callee is unknown.
        // `hidden` is the caller's parent arena, then the result sink only when the result needs one.
        if let TermKind::CallClosure { hidden, .. } = &t.kind {
            if hidden.len() > 1 && hidden.last().is_some_and(lands_here) {
                mark(body, &mut out, t.region);
            }
        }
        // A callee that allocates its result into the caller's sink (last hidden argument) allocates here.
        if let TermKind::Call { callee, hidden, .. } = &t.kind {
            let sinks = bodies.iter().any(|b| b.name == *callee && b.abi.result_sink);
            if sinks && hidden.last().is_some_and(lands_here) {
                mark(body, &mut out, t.region);
            }
        }
    }
    out
}

/// Only what lands in a region's own arena (or a fresh one made there) needs the push; a result-sink, root or
/// caller arena does not.
fn lands_here(a: &ArenaTarget) -> bool {
    matches!(a, ArenaTarget::Current | ArenaTarget::Region(_) | ArenaTarget::Fresh(_) | ArenaTarget::Home(_))
}

fn is_str(op: &Operand) -> bool {
    matches!(op, Operand::Const(Const::Str(_)))
}

/// A string literal is an allocation in the old rule (`HirExprKind::Str`).
fn has_str(kind: &StmtKind) -> bool {
    match kind {
        StmtKind::Assign(_, Rvalue::Use(op)) => is_str(op),
        StmtKind::Assign(_, Rvalue::Binary(_, a, b)) => is_str(a) || is_str(b),
        StmtKind::Intrinsic { args, .. } => args.iter().any(is_str),
        _ => false,
    }
}

fn mark(body: &Body, out: &mut HashSet<usize>, region: RegionId) {
    let mut cur = Some(region);
    while let Some(r) = cur {
        out.insert(body.regions[r.0 as usize].arena);
        cur = body.regions[r.0 as usize].parent;
    }
}

/// Writes the push decision into the report: `codegen_push` is true exactly for the regions in `pushed`.
pub fn stamp_push(node: &mut ArenaNode, pushed: &HashSet<usize>) {
    node.codegen_push = pushed.contains(&node.id);
    node.children.iter_mut().for_each(|c| stamp_push(c, pushed));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_insertion_changes_state_size() {
        let mut st = State::default();
        let before = st.size();
        st.obj.hold(NodeId::synthetic(7), Held::Caps(0, &Origins::from([NodeId::synthetic(1)])));
        assert_eq!(st.size(), before + 1);
        st.obj.hold(NodeId::synthetic(7), Held::Caps(0, &Origins::from([NodeId::synthetic(2)])));
        assert_eq!(st.size(), before + 2);
        // Duplicate insertion does not increase size.
        st.obj.hold(NodeId::synthetic(7), Held::Caps(0, &Origins::from([NodeId::synthetic(2)])));
        assert_eq!(st.size(), before + 2);
    }
}
