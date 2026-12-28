//! A reference that is the value of an `if` or a `when` leaves the block (#591).
//!
//! A handle read out of an object may hold no lease (`Arena`, RFC 0008 5.2): it is good only as long as the arena of that object. If the
//! object ends with the block, the block hands out a handle made for the region it stands in. That region is there before the block and
//! cannot be replaced from inside it, unlike the object or variable the value goes to in the end. Whoever takes the value (`Store`,
//! `return`) makes the handle for that place, and only after `?:` has picked a side.
//!
//! The arm of an `if val` hands its value on with a rehome of its own (`block_value_in`), so what is noted here ends at such an arm.

use super::expr::span_of;
use super::{FnBuilder, Res};
use crate::ast::{BinOp, UnaryOp};
use crate::hir::{HirBlock, HirExpr, HirExprKind, HirStmt};
use crate::mir::body::*;

/// Where the outermost `if` or `when` stands that an expression is the value of.
#[derive(Clone, Copy)]
pub(super) struct Leaf {
    /// `scopes.len()` there: a name in one of these is from before the block.
    scopes: usize,
    region: RegionId,
}

/// Where an object comes from, as far as the expression shows it.
#[derive(Clone)]
pub(super) struct Origin {
    root: Root,
    /// It was read out of what `root` names (a field, a payload, an element), so it may be in another arena.
    held: bool,
}

#[derive(Clone)]
enum Root {
    /// Built by a literal, for this place.
    Literal(ArenaTarget),
    /// In this local, or a borrow of it.
    Local(Local),
}

impl<'a> FnBuilder<'a> {
    /// `e` is an `if` or a `when`: notes the expressions its value may come from. An outer block has noted its own already.
    pub(super) fn note_leaves(&mut self, e: &HirExpr) {
        if self.tcx.is_managed_ref(e.ty) && !self.leaves.contains_key(&e.id) {
            let at = Leaf { scopes: self.scopes.len(), region: self.innermost_pushed().unwrap_or(RegionId(0)) };
            self.note_leaf(e, at);
        }
    }

    fn note_leaf(&mut self, e: &HirExpr, at: Leaf) {
        self.leaves.insert(e.id, at);
        match &e.kind {
            HirExprKind::If { then_block, else_block, .. } => {
                for v in std::iter::once(then_block).chain(else_block).filter_map(value_of) {
                    self.note_leaf(v, at);
                }
            }
            HirExprKind::Match { arms, .. } => {
                for v in arms.iter().filter_map(|a| value_of(&a.body)) {
                    self.note_leaf(v, at);
                }
            }
            HirExprKind::Binary { op: BinOp::Elvis, lhs, rhs } => {
                self.note_leaf(lhs, at);
                self.note_leaf(rhs, at);
            }
            _ => {}
        }
    }

    /// The value `op` of `e`, right before the block or the `?:` puts it into its result: still in the region its object is protected in,
    /// and after any choice that depends on it.
    pub(super) fn settle(&mut self, e: &HirExpr, op: Operand) -> Res<Operand> {
        let Some(&at) = self.leaves.get(&e.id) else { return Ok(op) };
        let (HirExprKind::ObjectField { receiver, safe: false, .. } | HirExprKind::Index { receiver, .. }) = &e.kind else { return Ok(op) };
        // No arena ends between here and there: a block without one of its own has its objects in the region around it.
        if !self.tcx.is_managed_ref(e.ty) || self.innermost_pushed() == Some(at.region) || self.outlives_block(receiver, at) {
            return Ok(op);
        }
        self.materialize(op, e.ty, &ArenaTarget::Region(at.region), span_of(e))
    }

    /// Whether the object `e` names is known to outlive the blocks since `at`. The verifier has a proof of its own (`object_ends`).
    fn outlives_block(&self, e: &HirExpr, at: Leaf) -> bool {
        let (mut next, mut held) = (self.origin(e, &self.sink), false);
        while let Some(o) = next {
            held |= o.held;
            match o.root {
                // Built where the value of the block goes to, if that is a place the block is in. What it holds may be elsewhere.
                Root::Literal(sink) => return !held && self.is_around(&sink, at),
                // An owned `var` of an outer scope cannot be named in a block (`sema/policy.rs`), so it holds what it held before.
                Root::Local(l) if self.scopes[..at.scopes].iter().any(|s| s.values().any(|x| *x == l)) => return true,
                Root::Local(l) => next = self.origins.get(&l).cloned(),
            }
        }
        false
    }

    /// Whether `arena` is the caller's or that of a region around the block at `at`. A variable's home or another object's arena may be so
    /// as well, but the verifier cannot always tell.
    fn is_around(&self, arena: &ArenaTarget, at: Leaf) -> bool {
        match arena {
            ArenaTarget::ResultSink => true,
            ArenaTarget::Region(r) => !self.open.iter().rev().take_while(|o| o.id != at.region).any(|o| o.id == *r),
            _ => false,
        }
    }

    /// Notes where the object bound to `local` comes from: a declaration whose literal is built for `sink`.
    pub(super) fn note_origin(&mut self, local: Local, value: &HirExpr, sink: &ArenaTarget) {
        self.origins.extend(self.origin(value, sink).map(|o| (local, o)));
    }

    /// The same for the payload of a pattern.
    pub(super) fn note_payload(&mut self, local: Local, scrutinee: &HirExpr) {
        self.origins.extend(self.origin(scrutinee, &self.sink).map(|o| (local, Origin { held: true, ..o })));
    }

    fn origin(&self, e: &HirExpr, sink: &ArenaTarget) -> Option<Origin> {
        let is = |root| Some(Origin { root, held: false });
        match &e.kind {
            HirExprKind::Ident { name, .. } => self.lookup(name, span_of(e)).ok().and_then(|l| is(Root::Local(l))),
            HirExprKind::ObjectField { receiver, safe: false, .. } | HirExprKind::Index { receiver, .. } => self.origin(receiver, sink).map(|o| Origin { held: true, ..o }),
            HirExprKind::Unary { op: UnaryOp::Borrow { .. }, expr } => self.origin(expr, sink),
            HirExprKind::ObjectConstruct { .. } | HirExprKind::EnumConstruct { .. } | HirExprKind::ArrayLit { .. } => is(Root::Literal(sink.clone())),
            _ => None,
        }
    }
}

fn value_of(b: &HirBlock) -> Option<&HirExpr> {
    match b.stmts.last() {
        Some(HirStmt::Expr(v)) => Some(v),
        _ => None,
    }
}
