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

/// Where the object in a `val` comes from, as far as its initialiser shows it.
#[derive(Clone, Copy)]
pub(super) enum Origin {
    /// Built by a literal, in the arena the value of the block goes to.
    Literal,
    /// The object in this local, a part of it, or a borrow of it.
    Of(Local),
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
        let mut origin = self.origin(e);
        while let Some(Origin::Of(l)) = origin {
            // An owned `var` of an outer scope cannot be named in a block (`sema/policy.rs`), so it holds what it held before.
            if self.scopes[..at.scopes].iter().any(|s| s.values().any(|x| *x == l)) {
                return true;
            }
            origin = self.origins.get(&l).copied();
        }
        origin.is_some()
    }

    /// Notes where the object bound to `local` comes from.
    pub(super) fn note_origin(&mut self, local: Local, value: &HirExpr) {
        if let Some(o) = self.origin(value) {
            self.origins.insert(local, o);
        }
    }

    fn origin(&self, e: &HirExpr) -> Option<Origin> {
        match &e.kind {
            HirExprKind::Ident { name, .. } => self.lookup(name, span_of(e)).ok().map(Origin::Of),
            HirExprKind::ObjectField { receiver, safe: false, .. } | HirExprKind::Index { receiver, .. } => self.origin(receiver),
            HirExprKind::Unary { op: UnaryOp::Borrow { .. }, expr } => self.origin(expr),
            HirExprKind::ObjectConstruct { .. } | HirExprKind::EnumConstruct { .. } | HirExprKind::ArrayLit { .. } => Some(Origin::Literal),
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
