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
//! - **Who gives a lease** (RFC 0008 5.5, #541): what takes over the lease of a reference gets it from a `Ref` temporary (`check_takes`).
//!
//! - **Lease ownership** (RFC 0008 5.4, 5.5, #412): `Buf` owner provenance for grow and slot stores, observation pin
//!   confinement, and Conf for leases into `DynamicScoped` arenas.
//!
//! Not checked here: that the value stored into an arena does not outlive it (that is `mir::escape`; a second copy
//! here would be a duplicate), nor moves out of a projected place (`a.f`).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

use super::body::*;
use super::event::{By, Event as MirEvent, LeaseOp, Of, Src, WriteKind};
use crate::ty::{TyCtx, TyId};

/// Distinguishes a controlled user-program environment-lifetime refusal from an internal compiler/MIR error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerifyKind {
    #[default]
    Internal,
    EnvLifetime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    pub kind: VerifyKind,
    pub block: Option<BlockId>,
    pub stmt: Option<usize>,
    pub message: String,
    /// User-facing explanation for [`VerifyKind::EnvLifetime`] diagnostics.
    pub note: Option<String>,
}

impl VerifyError {
    pub fn internal(block: Option<BlockId>, stmt: Option<usize>, message: impl Into<String>) -> Self {
        Self { kind: VerifyKind::Internal, block, stmt, message: message.into(), note: None }
    }

    pub fn env_lifetime(block: Option<BlockId>, stmt: Option<usize>, message: impl Into<String>, note: impl Into<String>) -> Self {
        Self { kind: VerifyKind::EnvLifetime, block, stmt, message: message.into(), note: Some(note.into()) }
    }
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

const VIEW_AS_OWNER: &str = "FnOnce: a view of an FnOnce becomes an owner";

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

/// Pairs of types found compatible, kept for one body.
pub(super) type Agreed = HashSet<(TyId, TyId)>;

/// Whether MIR may put a value of one type where it asks for the other. For types without variables this is what the unifier of the type checker
/// (`infer/unify.rs`) decides, and it has to stay so: a stricter answer refuses valid programs, a weaker one hides broken MIR.
/// `mir::tests::the_flows_compare_types_as_the_type_checker_does` asks both the same questions.
///
/// It is symmetric, because a `Cell<() -> i32>` may be assigned to a variable declared with a `Cell<closure>` as well as the other way round. It is
/// *not* an equality: two closures of one signature both fit the function type, and not each other. What a type says beyond that is
/// kept at every depth: the kind of a function, the flag of a borrow, `Ref` or `ArenaRef`, the definition, the length, which closure it is.
///
/// A pair is looked into once, however often a type shares its parts, and without recursion. Any constructor not named here is only itself.
pub(super) fn compatible(tcx: &TyCtx, a: TyId, b: TyId, agreed: &mut Agreed) -> bool {
    use crate::ty::TyData::*;
    fn both(work: &mut Vec<(TyId, TyId)>, x: &[TyId], y: &[TyId]) -> bool {
        work.extend(x.iter().copied().zip(y.iter().copied()));
        x.len() == y.len()
    }
    let (mut seen, mut work) = (Agreed::new(), vec![(a, b)]);
    while let Some((a, b)) = work.pop() {
        if a == b || agreed.contains(&(a, b)) || !seen.insert((a, b)) {
            continue;
        }
        count!(type_pairs, 1);
        let w = &mut work;
        let fits = match (tcx.data(a), tcx.data(b)) {
            (Func { params: p, ret: r, kind: j }, Func { params: q, ret: s, kind: k }) => j == k && both(w, p, q) && both(w, &[*r], &[*s]),
            // A closure fits a function type whose kind is at least as permissive as its own.
            (Closure { params: p, ret: r, .. }, Func { params: q, ret: s, kind }) => tcx.closure_kind(a).is_some_and(|k| k <= *kind) && both(w, p, q) && both(w, &[*r], &[*s]),
            (Func { params: p, ret: r, kind }, Closure { params: q, ret: s, .. }) => tcx.closure_kind(b).is_some_and(|k| k <= *kind) && both(w, p, q) && both(w, &[*r], &[*s]),
            // One closure expression in two instances of its function.
            (Closure { id: i, params: p, ret: r, captures: c }, Closure { id: j, params: q, ret: s, captures: d }) => i == j && both(w, c, d) && both(w, p, q) && both(w, &[*r], &[*s]),
            (Class(d, x), Class(e, y)) | (Enum(d, x), Enum(e, y)) => d == e && both(w, x, y),
            (Array { elem: x, len: m }, Array { elem: y, len: n }) => m == n && both(w, &[*x], &[*y]),
            (Ref(x, m), Ref(y, n)) => m == n && both(w, &[*x], &[*y]),
            (ArenaRef(x), ArenaRef(y)) | (AdapRef(x), AdapRef(y)) => both(w, &[*x], &[*y]),
            _ => false,
        };
        if !fits {
            return false;
        }
    }
    agreed.extend(seen);
    true
}

/// The class instances that some flow of the program takes for another one, and a name they share (#539). An object that is made as a `P<closure>` is a
/// `P<() -> i32>` in a callee that asks for that; what is known about its fields has to be known under one name. Instances that never meet in a flow
/// are never one object, and neither are two groups of instances that do not meet.
pub(super) fn views(bodies: &[&Body], tcx: &TyCtx, sums: &super::Summaries) -> BTreeMap<String, String> {
    use crate::mono::{class_instance_name, enum_instance_name};
    let mut met = Agreed::new();
    for body in bodies {
        let v = Verifier { body, tcx, sums, errors: Vec::new(), mistyped: Vec::new(), agreed: Agreed::new(), seen_moved: std::collections::HashSet::new() };
        for block in &body.blocks {
            let flows = block.stmts.iter().flat_map(|s| v.stmt_flows(&s.kind)).chain(block.term.iter().flat_map(|t| v.term_flows(&t.kind)));
            for (_, dst, src) in flows {
                if let (Some(a), Some(b)) = (dst, src) {
                    compatible(tcx, tcx.deref_ty(a), tcx.deref_ty(b), &mut met);
                }
            }
        }
    }
    // What two such classes hold in one field is seen as each other too.
    let fields = |t| class_instance_name(tcx, t).or_else(|| enum_instance_name(tcx, t)).and_then(|n| bodies[0].classes.get(&n));
    let mut near: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut work: Vec<_> = met.iter().copied().collect();
    while let Some((a, b)) = work.pop() {
        if let (Some(x), Some(y)) = (fields(a), fields(b)) {
            for (f, g) in x.iter().zip(y) {
                let mut inside = Agreed::new();
                compatible(tcx, *f, *g, &mut inside);
                work.extend(inside.into_iter().filter(|pair| met.insert(*pair)));
            }
        }
        if let (Some(x), Some(y)) = (class_instance_name(tcx, a), class_instance_name(tcx, b)) {
            near.entry(x.clone()).or_default().insert(y.clone());
            near.entry(y).or_default().insert(x);
        }
    }
    // Each group goes by the name of its first instance.
    let mut views = BTreeMap::new();
    for first in near.keys() {
        let mut work = vec![first];
        while let Some(name) = work.pop() {
            if !views.contains_key(name) {
                views.insert(name.clone(), first.clone());
                work.extend(&near[name]);
            }
        }
    }
    views
}

/// What flows where, and the types of the destination and the source (`None`: not a typed place).
type Flow = (&'static str, Option<TyId>, Option<TyId>);

/// Who takes over the lease of a reference, whether the operand is a `Move`, and the place it comes from.
type Take<'a> = (&'static str, bool, &'a Place);

fn take<'a>(what: &'static str, op: &'a Operand) -> Option<Take<'a>> {
    op.place().map(|p| (what, matches!(op, Operand::Move(_)), p))
}

/// The operands a statement takes over, if they are references: what it assigns, moves, or releases. Not here, because they only look: `Observe`,
/// `IsNone`, the source of a `Clone`, and a capture that the environment does not own.
pub(super) fn stmt_takes(kind: &StmtKind) -> Vec<Take<'_>> {
    let mut takes = Vec::new();
    kind.events(&mut |e| match e {
        MirEvent::Write { from: Some(Src::Op(v)), kind: WriteKind::Assign, .. } => takes.extend(take("an assignment", v)),
        MirEvent::Write { from: Some(Src::Place(p)), kind: WriteKind::Move, .. } => takes.push(("a move", true, p)),
        // Whatever the condition: a handle that is kept or a slot of another type is still handed over.
        MirEvent::Lease(LeaseOp::Unlink { of: Of::Value(v), by }, _) => {
            let what = match by {
                By::Store => "a store",
                By::Rehome => "a rehome",
                By::Drop => "a drop",
                By::Count => "a count",
                By::Eq => "a comparison",
                By::Slot => "a slot store",
                By::Env => "a closure",
            };
            takes.extend(take(what, v));
        }
        MirEvent::Write { .. } | MirEvent::Lease(..) | MirEvent::Read { .. } | MirEvent::Consume { .. } | MirEvent::Expose { .. } | MirEvent::Arena(_) | MirEvent::Observe(_) | MirEvent::Invoke { .. } | MirEvent::Nothing(_) => {}
    });
    takes
}

/// The arguments of a call. A parameter of type `Ref` belongs to the callee, which releases it; for a `&Ref` parameter the operand is a borrow, not a `Ref`.
pub(super) fn term_takes(kind: &TermKind) -> Vec<Take<'_>> {
    kind.invocation().map_or_else(Vec::new, |call| call.args.iter().filter_map(|a| take("a call", a)).collect())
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
    verify_with(body, tcx, &super::Summaries::default())
}

/// [`verify`] with what the program's callees return (#434): a call result is given the owner its callee's summary proves.
pub fn verify_with(body: &Body, tcx: &TyCtx, sums: &super::Summaries) -> Vec<VerifyError> {
    match run_verifier(body, tcx, sums, true) {
        Ok((mut errors, mistyped)) => {
            errors.splice(0..0, mistyped);
            errors
        }
        Err(u) => vec![VerifyError::internal(Some(u.at), None, u.to_string())],
    }
}

/// Structural, env-home, path and value checks without running the lease pass. Returns `(errors, mistyped)` separately
/// so the lease pass still runs when only `mistyped` is non-empty, preserving diagnostic order.
pub(super) fn check_structure(body: &Body, tcx: &TyCtx, sums: &super::Summaries) -> (Vec<VerifyError>, Vec<VerifyError>) {
    run_verifier(body, tcx, sums, false).expect("check_structure does not run lease certification")
}

fn run_verifier(body: &Body, tcx: &TyCtx, sums: &super::Summaries, run_lease: bool) -> Result<(Vec<VerifyError>, Vec<VerifyError>), super::lease::Uncertified> {
    let mut v = Verifier {
        body,
        tcx,
        sums,
        errors: Vec::new(),
        mistyped: Vec::new(),
        agreed: Agreed::new(),
        seen_moved: std::collections::HashSet::new(),
    };
    v.run(run_lease)?;
    Ok((v.errors, v.mistyped))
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
    sums: &'a super::Summaries,
    errors: Vec<VerifyError>,
    /// What `check_flows` found. Kept apart, because it does not stop the later passes: their findings are reported with it.
    mistyped: Vec<VerifyError>,
    agreed: Agreed,
    /// Reusable per-op set detecting duplicate moves within one stmt/term in `O(moves)` (`INV-3.8`).
    seen_moved: std::collections::HashSet<Local>,
}

/// Whether copying a value moves its environment: codegen gives a literal copy glue only without `ByAddress` captures.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Glue {
    Copyable,
    NotCopyable,
    /// The entry is the obligation of one `CopyInto` and says nothing about where the environment is.
    Unknown,
}

/// What [`Verifier::check_env_homes`] knows about the locals at one point.
#[derive(Clone, Default)]
struct EnvHomes<'a> {
    /// The arenas the environment a local holds has to be judged by. Every entry is an obligation; none proves anything.
    made: std::collections::BTreeMap<Local, Vec<(&'a ArenaTarget, Glue)>>,
    /// The captured variables in whose arena the object a local names may have been allocated.
    homes: std::collections::BTreeMap<Local, BTreeSet<Local>>,
}

impl<'a> EnvHomes<'a> {
    fn forget(&mut self, dst: &Place) {
        if dst.is_bare() {
            self.made.remove(&dst.local);
            self.homes.remove(&dst.local);
            // The arena of the object the local named is not the arena of the one it names next.
            let old = ArenaTarget::ObjectArena(dst.local);
            for (arena, _) in self.made.values_mut().flatten().filter(|(a, _)| **a == old) {
                *arena = &ArenaTarget::Current;
            }
        }
    }

    /// Runs one statement. `Some(x)`: it puts an environment that is not in `home(x)` into the captured `x`, or into a field
    /// of an object in `home(x)` (where the object's own arena is as good).
    fn step(&mut self, kind: &'a StmtKind, captured: &BTreeSet<Local>, callable: &BTreeSet<Local>) -> Option<Local> {
        // `moved_over`: the value comes from another captured variable, which may be overwritten before it matters.
        let mut moved_over = false;
        let (dst, arenas, homes) = match kind {
            StmtKind::Assign(dst, Rvalue::Closure { captures, arena, modes, .. }) if !captures.is_empty() => {
                let glue = if modes.contains(&crate::hir::CaptureMode::ByAddress) { Glue::NotCopyable } else { Glue::Copyable };
                (dst, vec![(arena, glue)], None)
            }
            StmtKind::CopyInto { dst, src, arena } if dst.is_bare() && src.is_bare() && callable.contains(&dst.local) => {
                // Recorded also without an entry for the source, so that a join cannot lose the obligation.
                let mut to = vec![(arena, Glue::Unknown)];
                for &(at, glue) in self.made.get(&src.local).into_iter().flatten() {
                    match glue {
                        Glue::Copyable => to.push((arena, Glue::Copyable)),
                        Glue::NotCopyable => to.push((at, glue)),
                        Glue::Unknown => {}
                    }
                }
                (dst, to, None)
            }
            // Nothing lowers `Promote`, so nothing says it moves an environment.
            StmtKind::Promote { dst, src, .. } if dst.is_bare() && src.is_bare() && callable.contains(&dst.local) => (dst, self.made.get(&src.local).cloned().unwrap_or_default(), None),
            // `&rw h` is the object `h` itself.
            StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src) | Operand::Reborrow(src))) | StmtKind::Move { dst, src } | StmtKind::Borrow { dst, src, .. }
                if src.is_bare() =>
            {
                moved_over = captured.contains(&src.local);
                (dst, self.made.get(&src.local).cloned().unwrap_or_default(), self.homes.get(&src.local).cloned())
            }
            StmtKind::Alloc { dst, arena: ArenaTarget::Home(x), .. } if captured.contains(x) => (dst, Vec::new(), Some(BTreeSet::from([*x]))),
            StmtKind::Assign(dst, _) | StmtKind::Alloc { dst, .. } | StmtKind::CopyInto { dst, .. } | StmtKind::Promote { dst, .. } => {
                self.forget(dst);
                return None;
            }
            _ => return None,
        };
        if !dst.is_bare() {
            let own = ArenaTarget::ObjectArena(dst.local);
            let owners = self.homes.get(&dst.local)?;
            return owners.iter().copied().find(|&x| arenas.iter().any(|&(a, _)| *a != own && *a != ArenaTarget::Home(x)));
        }
        let wrong = !moved_over && captured.contains(&dst.local) && arenas.iter().any(|(a, _)| **a != ArenaTarget::Home(dst.local));
        self.forget(dst);
        if !arenas.is_empty() {
            self.made.insert(dst.local, arenas);
        }
        if let Some(homes) = homes {
            self.homes.insert(dst.local, homes);
        }
        wrong.then_some(dst.local)
    }

    /// The union with another path; whether anything is new.
    fn join(&mut self, other: &Self) -> bool {
        let mut grew = false;
        for (l, arenas) in &other.made {
            let into = self.made.entry(*l).or_default();
            for a in arenas {
                if !into.contains(a) {
                    into.push(*a);
                    grew = true;
                }
            }
        }
        for (l, homes) in &other.homes {
            let into = self.homes.entry(*l).or_default();
            for x in homes {
                grew |= into.insert(*x);
            }
        }
        grew
    }
}

impl Verifier<'_> {
    fn has_internal(&self) -> bool {
        self.errors.iter().any(|e| e.kind == VerifyKind::Internal)
    }

    fn err(&mut self, block: Option<BlockId>, stmt: Option<usize>, message: impl Into<String>) {
        self.errors.push(VerifyError::internal(block, stmt, message));
    }

    fn err_env(&mut self, block: Option<BlockId>, stmt: Option<usize>, message: impl Into<String>, note: impl Into<String>) {
        self.errors.push(VerifyError::env_lifetime(block, stmt, message, note));
    }

    fn run(&mut self, run_lease: bool) -> Result<(), super::lease::Uncertified> {
        let body = self.body;
        if body.blocks.is_empty() {
            self.err(None, None, "body has no blocks");
            return Ok(());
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
        let nregions = body.regions.len();
        for (i, l) in body.locals.iter().enumerate() {
            if l.region.0 as usize >= nregions {
                self.err(None, None, format!("local _{i} is declared in missing region r{}", l.region.0));
            }
        }
        for (bi, block) in body.blocks.iter().enumerate() {
            let b = BlockId(bi as u32);
            for (si, s) in block.stmts.iter().enumerate() {
                if s.region.0 as usize >= nregions {
                    self.err(Some(b), Some(si), format!("statement is in missing region r{}", s.region.0));
                }
                self.check_uses(b, Some(si), |f| s.kind.walk(f));
            }
            match &block.term {
                None => self.err(Some(b), None, "block has no terminator"),
                Some(t) => {
                    if t.region.0 as usize >= nregions {
                        self.err(Some(b), None, format!("terminator is in missing region r{}", t.region.0));
                    }
                    self.check_uses(b, None, |f| t.kind.walk(f));
                    for target in t.kind.successors() {
                        if target.0 as usize >= body.blocks.len() {
                            self.err(Some(b), None, format!("jump to missing bb{}", target.0));
                        }
                    }
                }
            }
        }
        if !self.has_internal() {
            self.check_env_homes();
        }
        if !self.has_internal() {
            self.walk_paths();
        }
        if !self.has_internal() {
            self.check_values();
        }
        if run_lease && !self.has_internal() {
            let (found, env_found) = super::lease::check_typed(self.body, self.tcx, self.sums)?;
            for (b, si, m) in found {
                self.err(Some(b), si, m);
            }
            for (b, si, m, note) in env_found {
                self.err_env(Some(b), si, m, note);
            }
        }
        Ok(())
    }

    /// Locals whose value the init/move check follows: variables and temporaries, not the hidden ABI locals.
    fn is_value_local(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| !matches!(d.kind, LocalKind::Hidden(_)))
    }

    /// #565: the arena of a closure's environment, decided from `env_modes` and the body alone.
    /// `home(l)` is only for a variable this body captured by address or holds in its environment (`l`'s arena is not a region
    /// of this body). The environment of a literal with captures put into such a variable `x`, directly or through locals, has
    /// to be in `home(x)`; a field of an object allocated in `home(x)` may also take it from the arena of that object. A value
    /// moved over from another captured variable is judged by what `x` still holds when the body returns. Whole-value copies and
    /// moves keep both what a value holds and the home of the object it names. A literal without captures is a constant.
    /// A `CopyInto` of a closure moves a `Copyable` environment to the arena it names and leaves a `NotCopyable` one (#583);
    /// its own arena is an obligation whatever the source is known to be.
    /// Aliases through fields, results and containers are not followed (#573).
    ///
    /// Transitional, not the model of how long an environment lives. What a program needs is that the environment outlives every
    /// use through `x`; asking for `home(x)` itself is today's placement policy, sufficient and stricter. #573 takes the whole
    /// question over and removes this rule, so that there is one source of truth.
    fn check_env_homes(&mut self) {
        let body = self.body;
        // The captures are the first arguments.
        let args = body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).map(|(i, _)| Local(i as u32));
        let captured: BTreeSet<Local> = args.zip(&body.env_modes).filter(|(_, m)| **m != crate::hir::CaptureMode::ByValue).map(|(l, _)| l).collect();
        let mut literals = false;
        let callable: BTreeSet<Local> = body.locals.iter().enumerate().filter(|(_, d)| self.tcx.is_callable(d.ty) && !self.tcx.is_nullable(d.ty)).map(|(i, _)| Local(i as u32)).collect();
        // A copy of an environment names an arena of its own: a writer may move one without making any literal.
        literals |= body.blocks.iter().flat_map(|b| &b.stmts).any(|s| matches!(&s.kind, StmtKind::CopyInto { dst, .. } | StmtKind::Promote { dst, .. } if callable.contains(&dst.local)));
        for (bi, block) in body.blocks.iter().enumerate() {
            for (si, s) in block.stmts.iter().enumerate() {
                let StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) = &s.kind else { continue };
                literals |= !captures.is_empty();
                if let ArenaTarget::Home(l) = arena {
                    if !captured.contains(l) {
                        self.err(Some(BlockId(bi as u32)), Some(si), format!("env home: `home(_{})` is not a variable captured by address or in the environment", l.0));
                    }
                }
            }
        }
        // Nothing to put anywhere, or nowhere it would have to go.
        if !literals || captured.is_empty() {
            return;
        }
        // Forward from the entry block, with the union where paths meet, so that the order of the blocks does not decide.
        let mut at: std::collections::BTreeMap<usize, EnvHomes> = std::collections::BTreeMap::from([(0, EnvHomes::default())]);
        let mut work = vec![0];
        while let Some(bi) = work.pop() {
            let mut st = at[&bi].clone();
            for s in &body.blocks[bi].stmts {
                st.step(&s.kind, &captured, &callable);
            }
            let Some(term) = &body.blocks[bi].term else { continue };
            if let TermKind::Call { dest, .. } | TermKind::CallClosure { dest, .. } = &term.kind {
                st.forget(dest);
            }
            for next in term.kind.successors() {
                let n = next.0 as usize;
                match at.get_mut(&n) {
                    Some(old) => {
                        if old.join(&st) {
                            work.push(n);
                        }
                    }
                    None => {
                        at.insert(n, st.clone());
                        work.push(n);
                    }
                }
            }
        }
        let name_of = |x: Local| body.local(x).and_then(|d| d.name.as_deref()).filter(|n| !n.is_empty());
        for (bi, mut st) in at {
            let b = BlockId(bi as u32);
            for (si, s) in body.blocks[bi].stmts.iter().enumerate() {
                if let Some(x) = st.step(&s.kind, &captured, &callable) {
                    let note = match name_of(x) {
                        Some(n) => format!("the closure environment stored in `{n}` is allocated outside its arena"),
                        None => "the closure environment is allocated outside the arena of the captured variable that stores it".to_string(),
                    };
                    self.err_env(Some(b), Some(si), format!("env home: a closure environment outside the arena of captured `_{}` is put into it or its object", x.0), note);
                }
            }
            if !matches!(body.blocks[bi].term.as_ref().map(|t| &t.kind), Some(TermKind::Return)) {
                continue;
            }
            for &x in &captured {
                if st.made.get(&x).is_some_and(|arenas| arenas.iter().any(|(a, _)| **a != ArenaTarget::Home(x))) {
                    let note = match name_of(x) {
                        Some(n) => format!("captured variable `{n}` is left with a closure environment allocated outside its arena"),
                        None => "a captured variable is left with a closure environment allocated outside its arena".to_string(),
                    };
                    self.err_env(Some(b), None, format!("env home: captured `_{}` is left with a closure environment outside its arena", x.0), note);
                }
            }
        }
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
            let Some(term) = &body.blocks[bi].term else { continue };
            for (i, next) in term.kind.successors().into_iter().enumerate() {
                let n = next.0 as usize;
                // The successors of a `Match` are its arms, and each edge has a state of its own, before it meets the others.
                let edge = match &term.kind {
                    TermKind::Match { arms, .. } => Cow::Owned(self.edge_state(&st, &arms[i])),
                    _ => Cow::Borrowed(&st),
                };
                let merged = match at.get(&n) {
                    None => edge.into_owned(),
                    Some(old) => ValueState { init: old.init.intersection(&edge.init).copied().collect(), moved: old.moved.union(&edge.moved).copied().collect() },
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

    /// `st` on the way into `arm`: what it binds whole has left its source, and what it binds is there. In the other arms neither is so.
    fn edge_state(&self, st: &ValueState, arm: &MirArm) -> ValueState {
        count!(match_edges, 1);
        let mut st = st.clone();
        st.moved.extend(self.owned_sources(arm));
        for (l, _) in &arm.bindings {
            st.moved.remove(l);
            st.init.insert(*l);
        }
        st
    }

    /// Advances `st` over block `bi`; `on_err(statement, message)` gets every violation (`None` = the terminator). What the arms of a `Match` bind is no part of it (`edge_state`).
    fn run_block(&mut self, bi: usize, st: &mut ValueState, on_err: &mut dyn FnMut(Option<usize>, String)) {
        let stmts_len = self.body.blocks[bi].stmts.len();
        for si in 0..stmts_len {
            let mut seen = std::mem::take(&mut self.seen_moved);
            let s_kind = &self.body.blocks[bi].stmts[si].kind;
            let errs = self.apply_values_with_seen(st, &mut seen, |f| s_kind.walk(f));
            self.seen_moved = seen;
            errs.into_iter().for_each(|m| on_err(Some(si), m));
            // Re-homing a bare FnOnce temporary consumes it so it cannot be copied twice.
            if let StmtKind::CopyInto { src, .. } | StmtKind::Promote { src, .. } = &self.body.blocks[bi].stmts[si].kind {
                if self.is_fnonce_bare(src) {
                    st.moved.insert(src.local);
                }
            }
        }
        let Some(term) = &self.body.blocks[bi].term else { return };
        let mut seen = std::mem::take(&mut self.seen_moved);
        let is_match = matches!(term.kind, TermKind::Match { .. });
        let errs = self.apply_values_with_seen(st, &mut seen, |f| {
            term.kind.walk(&mut |u| {
                if !(is_match && matches!(u, Use::Local(_))) {
                    f(u);
                }
            })
        });
        self.seen_moved = seen;
        errs.into_iter().for_each(|m| on_err(None, m));
        if matches!(term.kind, TermKind::Return) {
            let ret_unit = self.body.local(self.body.ret).is_some_and(|d| d.ty == self.tcx.prim_id(crate::hir::Prim::Unit));
            if !ret_unit && !st.init.contains(&self.body.ret) {
                on_err(None, "return of a value that was not assigned on every path".into());
            }
        }
    }

    /// A buffer local reached through `Deref` alone: the same storage as the bare local (see `Place::is_deref_only`).
    fn is_buf_deref(&self, p: &Place) -> bool {
        p.is_deref_only() && self.body.local(p.local).is_some_and(|d| self.tcx.buf_elem(d.ty).or_else(|| self.tcx.segbuf_elem(d.ty)).is_some())
    }

    /// One statement or terminator: reads are checked against `st` before its definitions apply (the order `walk`
    /// reports). Returns the violations and advances `st`.
    fn apply_values_with_seen<'b>(
        &self,
        st: &mut ValueState,
        seen_moved: &mut std::collections::HashSet<Local>,
        walk: impl FnOnce(&mut dyn FnMut(Use<'b>)),
    ) -> Vec<String> {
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
                if p.is_bare() || self.is_buf_deref(p) {
                    if self.is_value_local(p.local) && !seen_moved.insert(p.local) {
                        errors.push(format!("_{} is moved more than once in the same operation", p.local.0));
                    }
                    moves.push(p.local);
                }
            }
            Use::Def(p) if p.is_bare() || self.is_buf_deref(p) => defs.push(p.local),
            // A store into `a.f` / `a[i]` needs `a` (and `i`) to be there; it does not initialise `a`.
            Use::Def(p) => read(st, p, &mut errors),
            Use::Local(l) => defs.push(l),
            _ => {}
        });
        for &l in &moves {
            seen_moved.remove(&l);
        }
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
                ArenaTarget::Region(r) if r.0 as usize >= nregions => found.push(format!("missing region r{}", r.0)),
                ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l) => local(*l, &mut found),
                ArenaTarget::ResultSink if !abi.result_sink => {
                    found.push("`result_sink` used but the CallAbi has no result sink".into())
                }
                ArenaTarget::CallerParent if !abi.caller_parent => {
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

    /// The full type of `p` when it names a managed reference (`None`: not one, or the type is unknown).
    fn slot_ref_ty(&self, p: &Place) -> Option<TyId> {
        let ty = crate::mir::lease::place_ty(self.body, self.tcx, p)?;
        self.tcx.is_managed_ref(ty).then_some(ty)
    }

    /// Whether `p` names a slot of adaptive `Ref<T>` type (`None`: not a managed reference, or the type is unknown).
    fn slot_adaptive(&self, p: &Place) -> Option<bool> {
        self.slot_ref_ty(p).map(|ty| self.tcx.is_adap_ref(ty))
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
                let before = self.errors.len();
                self.check_t1(&s.kind, b, si);
                if self.errors.len() == before {
                    self.check_flows(b, Some(si), self.stmt_flows(&s.kind));
                    self.check_takes(b, Some(si), stmt_takes(&s.kind));
                    self.check_stmt_fnonce(&s.kind, b, si);
                }
                // A `Read` takes the value over if its statement makes another one of it; else it looks at it (`Borrow`, `RegisterDrop`, `Len`).
                let reads_take = matches!(s.kind, StmtKind::CopyInto { .. } | StmtKind::Promote { .. });
                let mut taken = Vec::new();
                let mut events = Vec::new();
                let mut arenas = Vec::new();
                s.kind.walk(&mut |u| {
                    taken.extend(self.fnonce_taken(&u, reads_take));
                    if let Use::Arena(a) = u {
                        arenas.push(a);
                    } else {
                        events.push(self.temp_event(u));
                    }
                });
                self.report_taken(taken, b, Some(si));
                for a in arenas {
                    self.check_arena(a, &st, b, Some(si));
                }
                self.apply_temps(&mut st, events, b, Some(si));
            }
            let Some(term) = &block.term else { continue };
            self.check_flows(b, None, self.term_flows(&term.kind));
            self.check_takes(b, None, term_takes(&term.kind));
            self.check_term_fnonce(&term.kind, b);
            let mut taken = Vec::new();
            let mut events = Vec::new();
            let mut arenas = Vec::new();
            term.kind.walk(&mut |u| {
                taken.extend(self.fnonce_taken(&u, false));
                if let Use::Arena(a) = u {
                    arenas.push(a);
                } else {
                    events.push(self.temp_event(u));
                }
            });
            self.report_taken(taken, b, None);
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

    /// What a `Rehome` with `keep` must show by itself: one `ArenaRef` type on both sides, a temporary that gives up its lease, and a region. That the region is
    /// one around the statement with an arena of its own is `lease::check`.
    fn kept_handle(&self, dst: &Place, owner: &ArenaTarget, value: &Operand, adaptive: bool) -> Option<String> {
        let from = match value {
            Operand::Move(p) if self.is_ref_local(p, &[LocalKind::Temp]) => p,
            _ => return Some("a Rehome that keeps the handle takes it from something else than a moved Ref temporary".into()),
        };
        if !matches!(owner, ArenaTarget::Region(_)) {
            return Some(format!("a Rehome that keeps the handle names {owner:?}, not a region"));
        }
        match (self.slot_ref_ty(dst), self.slot_ref_ty(from)) {
            (Some(a), Some(b)) if a == b && !adaptive && !self.tcx.is_adap_ref(a) => None,
            _ => Some(format!("a Rehome that keeps the handle goes from `{from:?}` to `{dst:?}`, which are not of one `ArenaRef` type")),
        }
    }

    /// RFC 0008 5.5 T1, as far as MIR can see it. A counted lease is written only as: a same-owner clone or a move
    /// into a bare Ref temporary (`Clone`, `MoveOut`, `SlotLoad`, `SlotTake`), through an owner-naming store
    /// (`Store`, `Rehome`, `SlotStore`: acquire, then release), or as the one bitwise relocation, `BufGrow`.
    /// The `BufGrow`/`SlotStore` owner equality and the temporary and observation lifetimes are `lease::check`.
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
            StmtKind::Ref(RefOp::Rehome { dst, owner, value, adaptive, keep: true }) => problem = self.kept_handle(dst, owner, value, *adaptive),
            // `adaptive` selects the classifier, so it must follow the slot's type; it never implies a Backward result.
            StmtKind::Ref(RefOp::Create { dst: slot, adaptive, .. } | RefOp::Rehome { dst: slot, adaptive, .. } | RefOp::Store { slot, adaptive, .. }) => {
                problem = match self.slot_adaptive(slot) {
                    None => Some(format!("`{slot:?}` is not a resolved managed-reference slot, so `adaptive` cannot be checked")),
                    Some(want) if want != *adaptive => Some(format!("`adaptive` = {adaptive} but `{slot:?}` has the other reference type")),
                    Some(_) => None,
                };
            }
            // A clone or move keeps the handle: the type, target included, stays the same (only a `Rehome` converts).
            StmtKind::Ref(RefOp::Clone { dst, src: Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p) } | RefOp::MoveOut { dst, src: p }) => {
                problem = match (self.slot_ref_ty(dst), self.slot_ref_ty(p)) {
                    (Some(a), Some(b)) if a == b => None,
                    (Some(_), Some(_)) => Some(format!("`{dst:?}` and `{p:?}` have different reference types (kind or target); only a Rehome converts")),
                    _ => Some(format!("`{dst:?}` or `{p:?}` is not a resolved managed-reference place, so the reference types cannot be compared")),
                };
            }
            // A raw handle copy into a field or slot: only `Store` may write a lease there.
            StmtKind::Assign(dst, Rvalue::Use(src)) if !dst.is_bare() && src.place().is_some_and(|p| p.is_bare() && self.is_ref_ty(p.local)) => {
                problem = Some(format!("a Ref handle is copied into `{dst:?}` without `Store`"));
            }
            // #558: independent semantic checks for per-capture modes and `owned_refs` (`INV-2.1`–`INV-2.3`).
            StmtKind::Assign(_, Rvalue::Closure { function, captures, modes, owned_refs, .. }) => {
                use crate::hir::CaptureMode;
                count!(verify_closures, 1);
                count!(verify_closure_captures, captures.len());
                if modes.len() != captures.len() || owned_refs.len() != captures.len() {
                    problem = Some(format!("closure `{function}` has {} captures, {} modes, and {} owned_refs", captures.len(), modes.len(), owned_refs.len()));
                } else if let Some(callee_modes) = self.sums.env_modes(function).filter(|cm| *cm != modes.as_slice()) {
                    problem = Some(format!("closure `{function}` modes {modes:?} do not match callee env_modes {callee_modes:?}"));
                } else {
                    for (i, ((c, &mode), &owned)) in captures.iter().zip(modes).zip(owned_refs).enumerate() {
                        let cty = c.place().and_then(|p| self.place_ty(p));
                        let managed = cty.is_some_and(|t| self.tcx.is_managed_ref(t));
                        if mode == CaptureMode::ByAddress && !matches!(c, Operand::Copy(p) if p.is_bare()) {
                            problem = Some(format!("closure `{function}` capture {i} is ByAddress on a non-bare or non-copy operand"));
                            break;
                        }
                        if owned && (mode != CaptureMode::InPlace || !managed) {
                            problem = Some(format!("closure `{function}` capture {i} sets owned_refs=true for mode {mode:?} (managed={managed})"));
                            break;
                        }
                        if !owned && mode == CaptureMode::InPlace && managed {
                            problem = Some(format!("closure `{function}` capture {i} is an InPlace managed ref without owned_refs=true"));
                            break;
                        }
                        if mode == CaptureMode::ByValue && self.sums.capture_read_only(function, i) == Some(false) {
                            problem = Some(format!("closure `{function}` capture {i} is ByValue but the callee body writes or mutably borrows it"));
                            break;
                        }
                    }
                }
            }
            StmtKind::Intrinsic { dst, op, args, arena } => {
                let buf = args.first().and_then(Operand::place).filter(|p| p.is_bare() || self.is_buf_deref(p)).and_then(|p| self.body.local(p.local));
                let elem = buf.and_then(|l| self.tcx.buf_elem(l.ty).or_else(|| self.tcx.segbuf_elem(l.ty)));
                let ref_elem = elem.is_some_and(|e| self.tcx.is_managed_ref(e));
                problem = match op {
                    IntrinsicOp::SlotStore | IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake if elem.is_none() => {
                        Some(format!("{op:?}: buffer operand is not a bare `Buf`/`SegBuf` local, slot type unknown"))
                    }
                    IntrinsicOp::SlotTake | IntrinsicOp::SlotLoad if ref_elem => dst
                        .as_ref()
                        .map_or(Some(format!("{op:?} of a Ref has no destination")), |d| {
                            if !self.is_ref_local(d, &[LocalKind::Temp]) {
                                return Some(format!("{op:?} writes a Ref handle into `{d:?}`, not a bare Ref temporary"));
                            }
                            // The handle is kept as it is: the destination has the element's full type, kind and target.
                            (elem != self.slot_ref_ty(d)).then(|| format!("{op:?} of a `{}` element writes a different reference type into `{d:?}`", elem.map_or("?".to_string(), |e| self.tcx.display(e).to_string())))
                        }),
                    IntrinsicOp::SlotStore if ref_elem && arena.is_none() => Some("SlotStore of a Ref handle without a destination owner".into()),
                    IntrinsicOp::SlotStore if ref_elem && args.get(2).and_then(Operand::place).is_some_and(|v| self.slot_ref_ty(v) != elem) => {
                        Some("SlotStore stores a different reference type than the buffer element".into())
                    }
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

    /// RFC 0008 5.5 T1, the giving side (#541): what takes over the lease of a reference gets it from a `Ref` temporary. Whatever made the temporary gave it
    /// one lease of its own, and `apply_temps` proves that it is live and handed on once. A variable, a parameter or a field keeps its lease and
    /// releases it at the end of its region, so neither a copy nor a move of that place itself hands one on (`Clone` and `MoveOut` do).
    /// Which operation made the temporary is not asked, and nothing is said about references inside an enum, an array or a closure.
    fn check_takes(&mut self, b: BlockId, s: Option<usize>, takes: Vec<Take<'_>>) {
        for (what, moved, p) in takes {
            count!(takes, 1);
            if self.slot_ref_ty(p).is_some() && !(moved && self.is_ref_local(p, &[LocalKind::Temp])) {
                self.err(Some(b), s, format!("T1: {what} takes over the lease of `{p:?}`, which keeps it; only a Ref temporary hands one on"));
            }
        }
    }

    fn is_fnonce_bare(&self, p: &Place) -> bool {
        p.is_bare() && self.body.local(p.local).is_some_and(|d| self.tcx.is_fnonce(d.ty))
    }

    /// Whether `p` is a place inside something else and the value there, at the end of the projection, is an owned `FnOnce`.
    fn fnonce_projection(&self, p: &Place) -> bool {
        if p.is_bare() {
            return false;
        }
        count!(fnonce_projections, 1);
        count!(fnonce_proj_steps, p.proj.len());
        self.place_ty(p).is_some_and(|t| self.tcx.is_fnonce(t))
    }

    /// The projection `u` takes an owned `FnOnce` out of. `Def` writes there, which is no way out; the bindings of a `Match` are `check_term_fnonce`'s.
    fn fnonce_taken(&self, u: &Use<'_>, reads_take: bool) -> Option<Local> {
        let p = match u {
            Use::Op(op) => op.place()?,
            Use::Consume(p) => p,
            Use::Read(p) if reads_take => p,
            _ => return None,
        };
        self.fnonce_projection(p).then_some(p.local)
    }

    /// The same environment is left in the container, where the next read finds it again (#555, INV-M4-6).
    fn report_taken(&mut self, taken: Vec<Local>, b: BlockId, s: Option<usize>) {
        for l in taken {
            self.err(Some(b), s, format!("FnOnce: an owned FnOnce is taken out of a projection of `_{}`", l.0));
        }
    }

    fn is_fnonce_view(&self, ty: Option<TyId>) -> bool {
        ty.is_some_and(|t| self.tcx.is_ref(t) && self.tcx.is_fnonce(self.tcx.deref_ty(t)))
    }

    /// The bare `FnOnce` locals that `arm` takes over whole (INV-M4-9). A binding that is a borrow leaves its source alone.
    fn owned_sources<'m>(&'m self, arm: &'m MirArm) -> impl Iterator<Item = Local> + 'm {
        arm.bindings.iter().filter(|(l, p)| self.is_fnonce_bare(p) && !self.is_ref_binding(*l)).map(|(_, p)| p.local)
    }

    fn is_ref_binding(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| self.tcx.is_ref(d.ty))
    }

    fn check_fnonce_op(&mut self, what: &str, op: &Operand, b: BlockId, s: Option<usize>) {
        if let Operand::Copy(p) | Operand::Reborrow(p) = op {
            if self.is_fnonce_bare(p) {
                let verb = if matches!(op, Operand::Reborrow(_)) { "reborrows" } else { "copies" };
                self.err(
                    Some(b),
                    s,
                    format!("FnOnce: {what} {verb} bare FnOnce local `_{}` instead of moving it", p.local.0),
                );
            }
        }
    }

    /// Independent MIR second line of defense (`INV-3.8`): every consuming operation on a bare local
    /// of `FnOnce` type must use `Operand::Move` (never `Copy` or `CopyInto`), and `Rvalue::Closure`
    /// captures of a bare `FnOnce` local must use `CaptureMode::InPlace`. Combined with `check_values`,
    /// this proves no double-call, use-after-move, loop reuse, or alias copy can survive in MIR.
    ///
    /// Out of a container no operation takes one, whatever the operand says (`fnonce_taken`), and a borrow of one stays a borrow (M4 of #555). What is trusted here are
    /// the types of the locals, `Body::classes` and the kinds of the closures: not the rule of the type checker (`HirExpr::owner_takes`), `UseKind`, or sema.
    fn check_stmt_fnonce(&mut self, kind: &StmtKind, b: BlockId, si: usize) {
        match kind {
            StmtKind::Assign(_, Rvalue::Use(op)) => self.check_fnonce_op("Assign", op, b, Some(si)),
            StmtKind::CopyInto { src, .. } | StmtKind::Promote { src, .. } if self.is_fnonce_bare(src) => {
                // Re-homing a temporary FnOnce (e.g. `materialize_returned_local`) consumes that temp
                // in `run_block`; a bare named FnOnce (`Arg`/`Val`/`Var`) must be moved out first.
                let is_temp = self.body.local(src.local).is_some_and(|d| d.kind == LocalKind::Temp);
                if !is_temp {
                    let what = if matches!(kind, StmtKind::Promote { .. }) { "Promote" } else { "CopyInto" };
                    self.err(Some(b), Some(si), format!("FnOnce: {what} copies bare FnOnce local `_{}` without moving it", src.local.0));
                }
            }
            StmtKind::Borrow { dst, .. } if self.place_ty(dst).is_some_and(|t| self.tcx.is_fnonce(t)) => {
                self.err(Some(b), Some(si), format!("{VIEW_AS_OWNER} in `_{}`", dst.local.0));
            }
            StmtKind::Intrinsic { op: IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake | IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw, dst: Some(dst), .. }
                if self.place_ty(dst).is_some_and(|t| self.tcx.is_fnonce(t)) =>
            {
                self.err(Some(b), Some(si), format!("FnOnce: an owned FnOnce is taken out of a slot into `_{}`", dst.local.0));
            }
            StmtKind::Assign(_, Rvalue::Closure { function, captures, modes, .. }) => {
                for (i, (c, &mode)) in captures.iter().zip(modes).enumerate() {
                    self.check_fnonce_op("closure capture", c, b, Some(si));
                    if c.place().is_some_and(|p| self.is_fnonce_bare(p)) && mode != crate::hir::CaptureMode::InPlace {
                        self.err(
                            Some(b),
                            Some(si),
                            format!(
                                "FnOnce: closure `{function}` capture {i} takes bare FnOnce local with mode {mode:?}, expected InPlace"
                            ),
                        );
                    }
                }
            }
            StmtKind::Intrinsic { op: IntrinsicOp::SlotStore, args, .. } => {
                if let Some(v) = args.get(2) {
                    self.check_fnonce_op("SlotStore", v, b, Some(si));
                }
            }
            _ => {}
        }
    }

    fn check_term_fnonce(&mut self, kind: &TermKind, b: BlockId) {
        match kind {
            TermKind::Call { args, .. } => {
                for a in args {
                    self.check_fnonce_op("call argument", a, b, None);
                }
            }
            TermKind::CallClosure { callee, args, .. } => {
                self.check_fnonce_op("CallClosure callee", callee, b, None);
                if self.is_fnonce_view(callee.place().and_then(|p| self.place_ty(p))) {
                    self.err(Some(b), None, format!("{VIEW_AS_OWNER} when it is called"));
                }
                for a in args {
                    self.check_fnonce_op("CallClosure argument", a, b, None);
                }
            }
            TermKind::Match { arms, .. } => {
                for arm in arms {
                    for (l, p) in &arm.bindings {
                        if !self.is_ref_binding(*l) && self.fnonce_projection(p) {
                            self.report_taken(vec![p.local], b, None);
                        }
                    }
                    let (mut seen, mut twice) = (BTreeSet::new(), None);
                    for l in self.owned_sources(arm) {
                        if !seen.insert(l) {
                            twice = Some(l);
                        }
                    }
                    if let Some(l) = twice {
                        self.err(Some(b), None, format!("FnOnce: one arm binds `_{}` more than once", l.0));
                    }
                }
            }
            _ => {}
        }
    }

    /// RFC 0008 §17.1 (#530), preservation: a value keeps its type wherever it flows, so a slot of type `Ref<T>` is written only
    /// from a `Ref<T>` or by the operations that make one (`Create`, `Rehome`).
    ///
    /// At the outermost level a borrow is the value it borrows, whatever its flag: in MIR both are the handle, a `Borrow` makes one of the other, and
    /// a flow into a callee is a reborrow. The type checker has judged that. Inside a type nothing is left out (`compatible`).
    /// A difference matters only if one of the two types may hold a handle.
    fn check_flows(&mut self, b: BlockId, s: Option<usize>, flows: Vec<Flow>) {
        let tcx = self.tcx;
        for (what, dst, src) in flows {
            count!(flows, 1);
            // Below a borrow and its target are the same value. For an `FnOnce` they are not: the owner is still there (#555, INV-M4-7).
            if dst.is_some_and(|t| tcx.is_fnonce(t)) && self.is_fnonce_view(src) {
                self.err(Some(b), s, format!("{VIEW_AS_OWNER}: {what}"));
            }
            let agreed = &mut self.agreed;
            let mut same = |a: TyId, c: TyId| compatible(tcx, tcx.deref_ty(a), tcx.deref_ty(c), agreed);
            // A buffer has no layout to look into, so any may hold one.
            let handles = |t: TyId| super::lease::may_hold(self.body, tcx, t, |c, t| {
                count!(flow_types, 1);
                c.is_managed_ref(t) || c.is_callable(t) || c.any_buf_elem(t).is_some()
            });
            let bad = match (dst, src) {
                (Some(a), Some(c)) => !same(a, c) && (handles(a) || handles(c)),
                (Some(t), None) | (None, Some(t)) => handles(t),
                (None, None) => true,
            };
            if bad {
                let show = |t: Option<TyId>| t.map_or("an unknown type".to_string(), |t| format!("`{}`", tcx.display(t)));
                let message = format!("T1: {what}: a value of {} flows into {}; only a Rehome converts a reference", show(src), show(dst));
                self.mistyped.push(VerifyError::internal(Some(b), s, message));
            }
        }
    }

    fn place_ty(&self, p: &Place) -> Option<TyId> {
        super::lease::place_ty(self.body, self.tcx, p)
    }

    /// The flow of `src` into something of type `dst`; a constant holds no handle and is no flow.
    fn flow(&self, what: &'static str, dst: Option<TyId>, src: &Operand) -> Option<Flow> {
        src.place().map(|p| (what, dst, self.place_ty(p)))
    }

    fn stmt_flows(&self, kind: &StmtKind) -> Vec<Flow> {
        let t = self.tcx;
        let ty = |p: &Place| self.place_ty(p);
        let target = |r: TyId| t.managed_ref_inner(t.deref_ty(r));
        let elem = |a: TyId| t.array_elem(t.deref_ty(a));
        let slot = |a: TyId| t.buf_elem(t.deref_ty(a)).or_else(|| t.segbuf_elem(t.deref_ty(a)));
        match kind {
            StmtKind::Assign(d, Rvalue::Use(o)) => self.flow("Assign", ty(d), o).into_iter().collect(),
            StmtKind::Assign(d, Rvalue::Slice { base, .. }) => vec![("Slice", ty(d).and_then(elem), base.place().and_then(ty).and_then(elem))],
            StmtKind::Assign(d, Rvalue::Closure { function, captures, .. }) => {
                // The environment's fields are the first parameters of the closure body, the arguments of a call the others.
                let Some((params, ret)) = self.sums.sig(function) else { return Vec::new() };
                let env = params.iter().map(|p| Some(*p)).chain(std::iter::repeat(None));
                let mut flows: Vec<Flow> = captures.iter().zip(env).filter_map(|(c, p)| self.flow("closure capture", p, c)).collect();
                let sig = ty(d).and_then(|c| t.func_sig(t.base(c)));
                let (ps, r) = sig.map_or((Vec::new(), None), |(ps, r)| (ps, Some(r)));
                if captures.len() + ps.len() != params.len() {
                    flows.push(("closure with a wrong number of parameters", None, None));
                }
                flows.extend(params.iter().skip(captures.len()).zip(&ps).map(|(p, a)| ("closure parameter", Some(*p), Some(*a))));
                flows.push(("closure result", r, Some(*ret)));
                flows
            }
            // Arithmetic, a length and a cast make no handle.
            StmtKind::Assign(d, _) => vec![("Assign", ty(d), None)],
            StmtKind::CopyInto { dst, src, .. } => vec![("CopyInto", ty(dst), ty(src))],
            StmtKind::Promote { dst, src, .. } => vec![("Promote", ty(dst), ty(src))],
            StmtKind::Borrow { dst, src, .. } => vec![("Borrow", ty(dst), ty(src))],
            StmtKind::Move { dst, src } => vec![("Move", ty(dst), ty(src))],
            StmtKind::Observe { object, value, .. } => value.place().map(|p| ("Observe", self.body.local(*object).map(|d| d.ty), ty(p).and_then(target))).into_iter().collect(),
            StmtKind::Ref(RefOp::Store { slot, value, .. }) => self.flow("Store", ty(slot), value).into_iter().collect(),
            StmtKind::Ref(RefOp::Rehome { dst, value, .. }) => value.place().map(|p| ("Rehome target", ty(dst).and_then(target), ty(p).and_then(target))).into_iter().collect(),
            StmtKind::Ref(RefOp::Create { dst, object, .. }) => self.flow("Create", ty(dst).and_then(target), object).into_iter().collect(),
            StmtKind::Intrinsic { dst, op, args, .. } => {
                // A view is `(receiver, buf, i)`: the buffer is the second operand.
                let view = matches!(op, IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw);
                let buf = args.get(usize::from(view)).and_then(Operand::place).and_then(ty);
                match (op, dst) {
                    (IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake | IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw, Some(d)) => vec![("slot read", ty(d), buf.and_then(slot))],
                    (IntrinsicOp::BufGrow | IntrinsicOp::SegGrow, Some(d)) => vec![("buffer grow", ty(d), buf)],
                    (IntrinsicOp::SlotStore, _) => args.get(2).and_then(|v| self.flow("SlotStore", buf.and_then(slot), v)).into_iter().collect(),
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// The flows of a terminator. A callee with no signature is no error: its call leaves the adaptive targets unproven (`keeps_adaptive`).
    fn term_flows(&self, kind: &TermKind) -> Vec<Flow> {
        let t = self.tcx;
        let call = |params: &[TyId], ret: TyId, args: &[Operand], dest: &Place| {
            let mut flows: Vec<Flow> = args.iter().zip(params).filter_map(|(a, p)| self.flow("call argument", Some(*p), a)).collect();
            if args.len() != params.len() {
                flows.push(("call with a wrong number of arguments", None, None));
            }
            flows.push(("call result", self.place_ty(dest), Some(ret)));
            flows
        };
        match kind {
            TermKind::Match { arms, .. } => arms.iter().flat_map(|a| &a.bindings).map(|(l, p)| ("match binding", self.body.local(*l).map(|d| d.ty), self.place_ty(p))).collect(),
            TermKind::Call { callee, args, dest, .. } => self.sums.sig(callee).map_or(Vec::new(), |(params, ret)| call(params, *ret, args, dest)),
            TermKind::CallClosure { callee, args, dest, .. } => match callee.place().and_then(|p| self.place_ty(p)).and_then(|c| t.func_sig(t.base(t.deref_ty(c)))) {
                Some((params, ret)) => call(&params, ret, args, dest),
                None => vec![("closure callee", None, None)],
            },
            _ => Vec::new(),
        }
    }

    /// The arena `a` exists at this point of the path.
    fn check_arena(&mut self, a: &ArenaTarget, st: &State, b: BlockId, s: Option<usize>) {
        match a {
            ArenaTarget::Region(r) if !st.regions.contains(r) => self.err(Some(b), s, format!("arena r{} is not open here", r.0)),
            ArenaTarget::Current if st.regions.is_empty() && !self.body.abi.caller_parent => {
                self.err(Some(b), s, "`current` arena with no open region and no caller parent")
            }
            ArenaTarget::Fresh(n) if self.body.local(Local(*n)).is_none_or(|d| d.kind != LocalKind::Hidden(HiddenKind::DynamicArena)) => {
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

#[cfg(test)]
mod env_glue_tests {
    use super::*;
    use crate::mir::Operand;

    fn copy(dst: u32, src: u32, arena: &ArenaTarget) -> StmtKind {
        StmtKind::CopyInto { dst: Place::local(Local(dst)), src: Place::local(Local(src)), arena: arena.clone() }
    }

    #[test]
    fn only_a_copyable_environment_follows_a_copy_and_unknown_stays_unknown() {
        let (home, cur) = (ArenaTarget::Home(Local(1)), ArenaTarget::Current);
        let captured = BTreeSet::from([Local(1)]);
        let callable: BTreeSet<Local> = (1..9).map(Local).collect();
        let with = |glue: Option<Glue>| {
            let mut st = EnvHomes::default();
            glue.into_iter().for_each(|g| drop(st.made.insert(Local(2), vec![(&cur, g)])));
            st
        };
        let (first, second, direct) = (copy(3, 2, &cur), copy(4, 3, &home), copy(3, 2, &home));
        let put = |src| StmtKind::Assign(Place::local(Local(1)), Rvalue::Use(Operand::Copy(Place::local(Local(src)))));
        let (put_second, put_direct) = (put(4), put(3));
        let cases = [
            (None, vec![(true, Glue::Unknown)]),
            (Some(Glue::Unknown), vec![(true, Glue::Unknown)]),
            (Some(Glue::Copyable), vec![(true, Glue::Unknown), (true, Glue::Copyable)]),
            (Some(Glue::NotCopyable), vec![(true, Glue::Unknown), (false, Glue::NotCopyable)]),
        ];
        for (glue, want) in cases {
            let mut st = with(glue);
            st.step(&first, &captured, &callable);
            st.step(&second, &captured, &callable);
            let got: Vec<_> = st.made[&Local(4)].iter().map(|&(a, g)| (*a == home, g)).collect();
            assert_eq!(got, want, "{glue:?}");
            assert_eq!(st.step(&put_second, &captured, &callable).is_some(), glue == Some(Glue::NotCopyable), "{glue:?}");
        }
        // At a join the obligation of the path that knows survives, and the path that does not adds nothing.
        for (known, refused) in [(Glue::NotCopyable, true), (Glue::Copyable, false)] {
            for other in [None, Some(Glue::Unknown)] {
                let mut st = with(Some(known));
                st.join(&with(other));
                st.step(&direct, &captured, &callable);
                assert_eq!(st.step(&put_direct, &captured, &callable).is_some(), refused, "{known:?} {other:?}");
            }
        }
    }
}
