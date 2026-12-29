//! A reference that is the value of an `if`, a `when` or an `if val` leaves the block (#591).
//!
//! A handle read out of an object may hold no lease (`Arena`, RFC 0008 5.2): it is good only as long as the arena of that object. If the
//! object ends with the block, the block hands out a handle made for the region it stands in. That region is there before the block and
//! cannot be replaced from inside it, unlike the object or variable the value goes to in the end. Whoever takes the value (`Store`,
//! `return`) makes the handle for that place, and only after `?:` has picked a side.
//!
//! Out of an `if val` a handle goes that is good only there: the observation ends with the arm. A call made it for the arena it was given, so it is
//! handed on for that one. Everything else is made for where the value goes: the result of the function if the block is the value of a `return`.

use super::expr::span_of;
use super::sinks::value_tails;
use super::{FnBuilder, Res};
use crate::ast::{BinOp, UnaryOp};
use crate::hir::{HirBlock, HirClassField, HirExpr, HirExprKind, HirStmt};
use crate::mir::body::*;

/// Where the outermost of these blocks stands that an expression is the value of.
#[derive(Clone)]
pub(super) struct Leaf {
    /// `scopes.len()` there: a name in one of these is from before the block.
    scopes: usize,
    region: RegionId,
    /// Where a value goes that has to be made anew.
    into: ArenaTarget,
}

/// Where an object comes from, as far as the expression shows it.
#[derive(Clone)]
pub(super) struct Origin {
    root: Root,
    /// It was read out of what `root` names (a field, a payload, an element), so it may be in another arena.
    held: bool,
    /// It is the payload of a `when` that stands in this region. The verifier places it there, wherever its enum is.
    matched_in: Option<RegionId>,
}

#[derive(Clone)]
enum Root {
    /// Built by a literal, for this place.
    Literal(ArenaTarget),
    /// In this local, or a borrow of it.
    Local(Local),
}

impl<'a> FnBuilder<'a> {
    /// `e` is an `if`, a `when` or an `if val`: notes the expressions its value may come from. An outer block has noted its own already.
    pub(super) fn note_leaves(&mut self, e: &HirExpr) {
        if self.tcx.is_managed_ref(e.ty) && !self.leaves.contains_key(&e.id) {
            let region = self.innermost_pushed().unwrap_or(RegionId(0));
            let into = if self.returned.contains(&e.id) { ArenaTarget::ResultSink } else { self.outer_sink() };
            self.note_leaf(e, &Leaf { scopes: self.scopes.len(), region, into });
        }
    }

    fn note_leaf(&mut self, e: &HirExpr, at: &Leaf) {
        self.leaves.insert(e.id, at.clone());
        if let HirExprKind::Binary { op: BinOp::Elvis, lhs, rhs } = &e.kind {
            self.note_leaf(lhs, &Leaf { into: self.before_choice(&at.into), ..at.clone() });
            return self.note_leaf(rhs, at);
        }
        for v in blocks_of(e).into_iter().filter_map(value_of) {
            self.note_leaf(v, at);
        }
    }

    /// Every expression the value of a `return` goes through.
    pub(super) fn note_returned(&mut self, e: &HirExpr) {
        self.returned.insert(e.id);
        if let HirExprKind::Binary { op: BinOp::Elvis, lhs, rhs } = &e.kind {
            // An `Option` on the left is only read: what made it is not made for the result.
            if self.tcx.is_managed_ref(lhs.ty) {
                self.note_returned(lhs);
            }
            return self.note_returned(rhs);
        }
        // The converted handle is made for the result, and so is the one it is made from: a call would make it for the iteration of a loop.
        if let HirExprKind::ArenaToRef(inner) | HirExprKind::RefToArena(inner) = &e.kind {
            return self.note_returned(inner);
        }
        for v in blocks_of(e).into_iter().filter_map(value_of) {
            self.note_returned(v);
        }
    }

    /// Notes what a value for one of `fields` may be or be read out of, where the field takes it by its handle: the object
    /// that has the field keeps what these build (#604). A condition or a statement of a block is none of them, and neither is
    /// what a `Ref`, a text, an array or a `Vec` field is given: it takes a lease or a copy of its own.
    pub(super) fn note_held(&mut self, values: &[HirExpr], fields: &[HirClassField]) {
        let by_handle = |ty| self.tcx.is_callable(ty) || (self.moves_handle(ty) && !self.tcx.is_vec(ty));
        let held: Vec<&HirExpr> = values.iter().zip(fields).filter(|(_, f)| by_handle(f.ty)).map(|(value, _)| value).collect();
        for value in held {
            self.note_taken(value);
        }
    }

    fn note_taken(&mut self, value: &HirExpr) {
        let mut tails = Vec::new();
        value_tails(value, &mut tails);
        for e in tails {
            self.held.insert(e.id);
            if let HirExprKind::ObjectField { receiver, .. } = &e.kind {
                self.note_taken(receiver);
            }
        }
    }

    /// What the left side of `?:` is made for when the whole goes to `sink`. It is asked whether it is there before the `Store` makes the handle for `sink`, and
    /// a handle for an arena younger than the object may be the end of it. The region `?:` stands in is as good or better for an arena that is younger than it.
    /// For one that is not known to be younger the handle is made for `sink`.
    pub(super) fn before_choice(&self, sink: &ArenaTarget) -> ArenaTarget {
        match self.innermost_pushed() {
            Some(here) if self.younger(sink, here) => ArenaTarget::Region(here),
            _ => sink.clone(),
        }
    }

    /// Whether `arena` was certainly made after that of the open region `here`, read off what the builder emitted. An arena gets its number when it is made, and a
    /// reset makes a new one: a dynamic arena made while `here` was the innermost region is younger, and a name for it is gone when `here` is reset or ends.
    fn younger(&self, arena: &ArenaTarget, here: RegionId) -> bool {
        match arena {
            ArenaTarget::Fresh(n) => self.made_with.get(&Local(*n)) == Some(&here),
            ArenaTarget::ObjectArena(l) => self.built_in.get(l).is_some_and(|a| self.younger(a, here)),
            _ => false,
        }
    }

    fn in_if_val(&self, r: RegionId) -> bool {
        use crate::region_walk::RegionSite::*;
        matches!(self.regions[r.0 as usize].site, PresenceSome | PresenceNone)
    }

    /// The arena a call is given, and the one its result is handed on for. An object that a variable names is frozen first: the callee may replace it.
    pub(super) fn given(&mut self, e: &HirExpr, target: ArenaTarget, span: crate::span::Span) -> ArenaTarget {
        let hands_on = self.leaves.get(&e.id).is_some_and(|at| {
            self.innermost_pushed().is_some_and(|r| self.in_if_val(r) || (r != at.region && self.stays(&target, at)))
        });
        let given = match &target {
            ArenaTarget::ObjectArena(l) if hands_on && self.locals[l.0 as usize].kind != LocalKind::Temp => {
                let object = self.temp(self.locals[l.0 as usize].ty);
                self.stmt(StmtKind::Assign(Place::local(object), Rvalue::Use(Operand::Copy(Place::local(*l)))), span, None);
                ArenaTarget::ObjectArena(object)
            }
            _ => target,
        };
        if hands_on {
            self.given.insert(e.id, given.clone());
        }
        given
    }

    /// The value `op` of `e`, right before the block or the `?:` puts it into its result: still in the region its object is protected in,
    /// and after any choice that depends on it.
    pub(super) fn settle(&mut self, e: &HirExpr, op: Operand) -> Res<Operand> {
        let read_from = match &e.kind {
            HirExprKind::ObjectField { receiver, safe: false, .. } | HirExprKind::Index { receiver, .. } => Some(&**receiver),
            HirExprKind::Unary { op: UnaryOp::NotNullAssert, expr } => Some(&**expr),
            _ => None,
        };
        self.settle_read(e, read_from, op)
    }

    /// [`Self::settle`] for a value that was read out of `read_from`, if it was read out of anything.
    pub(super) fn settle_read(&mut self, e: &HirExpr, read_from: Option<&HirExpr>, op: Operand) -> Res<Operand> {
        let Some(at) = self.leaves.get(&e.id).cloned() else { return Ok(op) };
        // No arena ends between here and there: a block without one of its own has its objects in the region around it.
        if !self.tcx.is_managed_ref(e.ty) || self.innermost_pushed() == Some(at.region) {
            return Ok(op);
        }
        let owner = match &e.kind {
            _ if read_from.is_some() => {
                // The payload of an `Option`, as that of a `when` (`note_payload`), is held: a literal built outside does not say where it is.
                let payload = matches!(e.kind, HirExprKind::Unary { .. } | HirExprKind::Binary { .. });
                if read_from.is_some_and(|from| self.outlives_block(from, &at, payload)) {
                    return Ok(op);
                }
                if at.into == ArenaTarget::ResultSink || self.innermost_pushed().is_some_and(|r| self.in_if_val(r)) { at.into } else { ArenaTarget::Region(at.region) }
            }
            HirExprKind::Ident { name, .. } => {
                let l = self.lookup(name, span_of(e))?;
                let declared = self.locals[l.0 as usize].region;
                if self.is_before(l, &at) {
                    return Ok(op);
                } else if self.in_if_val(declared) {
                    at.into
                } else if self.stays(&self.sink, &at) {
                    ArenaTarget::Region(at.region)
                } else {
                    return Ok(op);
                }
            }
            HirExprKind::Call { .. } => match self.given.get(&e.id) {
                Some(given) => given.clone(),
                None => return Ok(op),
            },
            _ => return Ok(op),
        };
        // To a region of this function the value goes as a copy does without the block: a lease that it has stays what it is.
        let adaptive = self.tcx.is_adap_ref(e.ty);
        let keep = !adaptive && matches!(owner, ArenaTarget::Region(_));
        let dst = self.temp(e.ty);
        self.stmt(StmtKind::Ref(RefOp::Rehome { dst: Place::local(dst), owner, value: op, adaptive, keep }), span_of(e), None);
        Ok(Operand::Move(Place::local(dst)))
    }

    /// Whether a handle made for `arena` is certainly made for a place that is not younger than the region around the block at `at`.
    /// The home of a reference or an array is what lowering makes it: that of the region it is declared in (`ref_homes`), or the environment's for a capture,
    /// a parameter of region 0 here and older than the body either way. An object's is read from its value, as `ObjectArena` is.
    fn stays(&self, arena: &ArenaTarget, at: &Leaf) -> bool {
        match arena {
            ArenaTarget::Home(l) => {
                let d = &self.locals[l.0 as usize];
                (self.tcx.is_managed_ref(d.ty) || self.tcx.is_array(d.ty)) && self.is_around(&ArenaTarget::Region(d.region), at)
            }
            a => self.is_around(a, at),
        }
    }

    fn is_before(&self, l: Local, at: &Leaf) -> bool {
        self.scopes[..at.scopes].iter().any(|s| s.values().any(|x| *x == l))
    }

    /// Whether the object `e` names is known to outlive the blocks since `at`, or, with `held`, what it holds is. The verifier has a proof of
    /// its own (`object_ends`).
    fn outlives_block(&self, e: &HirExpr, at: &Leaf, mut held: bool) -> bool {
        let mut next = self.origin(e, &self.sink);
        while let Some(o) = next {
            held |= o.held;
            if o.matched_in.is_some_and(|r| r != at.region) {
                return false;
            }
            match o.root {
                // Built where the value of the block goes to, if that is a place the block is in. What it holds may be elsewhere.
                Root::Literal(sink) => return !held && self.is_around(&sink, at),
                // An owned `var` of an outer scope cannot be named in a block (`sema/policy.rs`), so it holds what it held before.
                Root::Local(l) if self.is_before(l, at) => return true,
                Root::Local(l) => next = self.origins.get(&l).cloned(),
            }
        }
        false
    }

    /// Whether `arena` is the caller's or that of a region around the block at `at`. A variable's home or another object's arena may be so
    /// as well, but the verifier cannot always tell.
    fn is_around(&self, arena: &ArenaTarget, at: &Leaf) -> bool {
        match arena {
            ArenaTarget::ResultSink => true,
            ArenaTarget::Region(r) => !self.open.iter().rev().take_while(|o| o.id != at.region).any(|o| o.id == *r),
            _ => false,
        }
    }

    /// Notes where the object bound to `local` comes from: a declaration whose literal is built for `sink`.
    pub(super) fn note_origin(&mut self, local: Local, value: &HirExpr, sink: &ArenaTarget) {
        self.origins.extend(self.origin(value, sink).map(|o| (local, o)));
        let lasting = match &value.kind {
            HirExprKind::Ident { name, .. } => self.lookup(name, span_of(value)).is_ok_and(|l| self.lasting_vals.contains(&l)),
            _ => self.lasting.contains(&value.id),
        };
        if lasting {
            self.lasting_vals.insert(local);
        }
        let arena = match &value.kind {
            HirExprKind::Ident { name, .. } => self.lookup(name, span_of(value)).ok().and_then(|l| self.built_in.get(&l)),
            _ => self.allocated.get(&value.id),
        };
        self.built_in.extend(arena.cloned().map(|a| (local, a)));
    }

    /// The same for the payload of a pattern, of a `when` in the region `matched_in`.
    pub(super) fn note_payload(&mut self, local: Local, scrutinee: &HirExpr, matched_in: Option<RegionId>) {
        self.origins.extend(self.origin(scrutinee, &self.sink).map(|o| (local, Origin { held: true, matched_in, ..o })));
    }

    fn origin(&self, e: &HirExpr, sink: &ArenaTarget) -> Option<Origin> {
        let is = |root| Some(Origin { root, held: false, matched_in: None });
        match &e.kind {
            HirExprKind::Ident { name, .. } => self.lookup(name, span_of(e)).ok().and_then(|l| is(Root::Local(l))),
            HirExprKind::ObjectField { receiver, safe: false, .. } | HirExprKind::Index { receiver, .. } => self.origin(receiver, sink).map(|o| Origin { held: true, ..o }),
            HirExprKind::Unary { op: UnaryOp::Borrow { .. }, expr } => self.origin(expr, sink),
            HirExprKind::ObjectConstruct { .. } | HirExprKind::EnumConstruct { .. } | HirExprKind::ArrayLit { .. } => is(Root::Literal(sink.clone())),
            _ => None,
        }
    }
}

/// The blocks of an `if`, a `when` or an `if val`.
fn blocks_of(e: &HirExpr) -> Vec<&HirBlock> {
    match &e.kind {
        HirExprKind::If { then_block, else_block, .. } => std::iter::once(then_block).chain(else_block).collect(),
        HirExprKind::PresenceMatch { some_block, none_block, .. } => std::iter::once(some_block).chain(none_block).collect(),
        HirExprKind::Match { arms, .. } => arms.iter().map(|a| &a.body).collect(),
        _ => Vec::new(),
    }
}

fn value_of(b: &HirBlock) -> Option<&HirExpr> {
    match b.stmts.last() {
        Some(HirStmt::Expr(v)) => Some(v),
        _ => None,
    }
}
