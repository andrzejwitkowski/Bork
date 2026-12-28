//! Places, arrays, slices, `Vec` operations and bounds checks.

use super::expr::span_of;
use super::{BuildError, FnBuilder, Res, SinkKey};
use crate::ast::BinOp;
use crate::hir::{ChildMut, HirAssignTarget, HirBlock, HirExpr, HirExprKind, HirFunction, HirStmt, UseKind};
use crate::mir::body::*;
use crate::mir::capability::Capability;
use crate::span::Span;
use crate::ty::TyId;

impl<'a> FnBuilder<'a> {
    pub(super) fn operand_place(&mut self, op: Operand, ty: TyId, span: Span) -> Place {
        match op {
            Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p) => p,
            Operand::Const(_) => {
                let temp = self.temp(ty);
                self.stmt(StmtKind::Assign(Place::local(temp), Rvalue::Use(op)), span, None);
                Place::local(temp)
            }
        }
    }

    /// The prelude's `Vec` (a class written in Bork, #285), or a borrow of it.
    pub(super) fn is_vec_class_ty(&self, ty: TyId) -> bool {
        self.tcx.is_vec_class(ty)
    }

    /// The storage `e` names (a binding, a field, an array element); anything else is evaluated into a temporary.
    pub(super) fn place_of(&mut self, e: &HirExpr) -> Res<Place> {
        let span = span_of(e);
        match &e.kind {
            HirExprKind::Ident { name, .. } => {
                let local = self.lookup(name, span)?;
                Ok(Place::local(local))
            }
            HirExprKind::ObjectField { receiver, field_index, safe: false, .. } => {
                let mut place = self.place_of(receiver)?;
                place.proj.push(Proj::Field(*field_index as u32));
                Ok(place)
            }
            HirExprKind::Index { receiver, index, .. } => {
                let mut place = self.place_of(receiver)?;
                let idx = self.bare_operand(index)?;
                self.bounds_guard(&place, &idx, span, e);
                place.proj.push(Proj::Index(Box::new(idx)));
                Ok(place)
            }
            _ => {
                let op = self.expr(e)?;
                Ok(self.operand_place(op, e.ty, span))
            }
        }
    }

    /// `e` as an operand the lowering can read: a constant or a bare local. A projected place (`h.v`, `b[1]`) is copied
    /// to a temporary first; for a `Vec` receiver that copies the handle, and the header lives in its arena, so
    /// mutations stay visible.
    pub(super) fn bare_operand(&mut self, e: &HirExpr) -> Res<Operand> {
        let op = self.expr(e)?;
        match &op {
            Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p) if !p.is_bare() => {
                Ok(Operand::Copy(Place::local(self.operand_local(op.clone(), e.ty, span_of(e)))))
            }
            _ => Ok(op),
        }
    }

    /// Aborts unless `0 <= idx < len(base)`.
    pub(super) fn bounds_guard(&mut self, base: &Place, idx: &Operand, span: Span, e: &HirExpr) {
        let i32_ty = self.tcx.prim_id(crate::hir::Prim::I32);
        let len = self.temp(i32_ty);
        self.stmt(StmtKind::Assign(Place::local(len), Rvalue::Len(base.clone())), span, Some(e.id));
        // Two checks, because MIR comparisons are signed: a negative index is below `len` too.
        let checks = [(BinOp::Ge, idx.clone(), Operand::Const(Const::Int(0))), (BinOp::Lt, idx.clone(), Operand::Copy(Place::local(len)))];
        self.abort_unless(&checks, AbortReason::Bounds, span, e);
    }

    /// Aborts with `reason` unless every `lhs op rhs` in `checks` holds.
    pub(super) fn abort_unless(&mut self, checks: &[(BinOp, Operand, Operand)], reason: AbortReason, span: Span, e: &HirExpr) {
        let abort = self.new_block();
        for (op, lhs, rhs) in checks {
            let inb = self.temp(self.bool_ty);
            self.stmt(StmtKind::Assign(Place::local(inb), Rvalue::Binary(op.clone(), lhs.clone(), rhs.clone())), span, Some(e.id));
            let ok = self.new_block();
            self.terminate(TermKind::Switch { value: Operand::Copy(Place::local(inb)), cases: vec![(1, ok)], otherwise: abort }, span, Some(e.id));
            self.cur = ok;
        }
        let ok = self.cur;
        self.cur = abort;
        self.terminate(TermKind::Abort(reason), span, Some(e.id));
        self.cur = ok;
    }

    pub(super) fn index(&mut self, e: &HirExpr) -> Res<Operand> {
        let span = span_of(e);
        let place = self.place_of(e)?;
        if self.tcx.is_managed_ref(e.ty) {
            let dst = self.temp(e.ty);
            self.stmt(StmtKind::Ref(RefOp::Clone { dst: Place::local(dst), src: Operand::Copy(place) }), span, Some(e.id));
            return Ok(Operand::Copy(Place::local(dst)));
        }
        Ok(Operand::Copy(place))
    }

    pub(super) fn slice(&mut self, e: &HirExpr, receiver: &HirExpr, lo: &HirExpr, hi: &HirExpr) -> Res<Operand> {
        let base = self.expr(receiver)?;
        let (lo, hi) = (self.expr(lo)?, self.expr(hi)?);
        Ok(self.assign_temp(e, Rvalue::Slice { base, lo, hi }))
    }

    pub(super) fn field(&mut self, e: &HirExpr, receiver: &HirExpr, name: &str, safe: bool) -> Res<Operand> {
        let span = span_of(e);
        if name != "length" {
            return Err(BuildError::unsupported(Capability::FieldAccess, span));
        }
        if safe {
            return self.safe_navigate(e, receiver, None, |b, base| {
                let len = b.temp(b.tcx.prim_id(crate::hir::Prim::I32));
                b.stmt(StmtKind::Assign(Place::local(len), Rvalue::Len(base)), span, Some(e.id));
                Ok(Operand::Copy(Place::local(len)))
            });
        }
        let place = self.place_of(receiver)?;
        Ok(self.assign_temp(e, Rvalue::Len(place)))
    }

    /// Stores a `Ref` into an array element through the runtime protocol, labelled `[]` with its index for the debug
    /// registry. The runtime store does not register the slot for release: `array_lit` does that for its fresh slots.
    fn ref_element_store(&mut self, slot: Place, value: Operand, el: &HirExpr, arena: &ArenaTarget, fresh: bool, index: Operand) {
        let label = DebugLabel { name: "[]".into(), ty: el.ty, span: span_of(el), source: None, declaration: false, argument: None, owner: Some(arena.clone()), index: Some(index) };
        self.stmt_with(StmtKind::Ref(RefOp::Store { slot, owner: arena.clone(), value, fresh, adaptive: self.tcx.is_adap_ref(el.ty) }), span_of(el), Some(el.id), Some(label));
    }

    pub(super) fn array_lit(&mut self, e: &HirExpr, elements: &[HirExpr]) -> Res<Operand> {
        let span = span_of(e);
        let mut ops = Vec::with_capacity(elements.len());
        for el in elements {
            ops.push(self.expr(el)?);
        }
        let dst = self.temp(e.ty);
        let arena = self.sink.clone();
        self.stmt(StmtKind::Alloc { dst: Place::local(dst), kind: AllocKind::Array, arena: arena.clone() }, span, Some(e.id));
        for (i, (op, el)) in ops.into_iter().zip(elements).enumerate() {
            let index = Operand::Const(Const::Int(i as i64));
            let slot = Place { local: dst, proj: vec![Proj::Index(Box::new(index.clone()))] };
            if self.tcx.is_managed_ref(el.ty) {
                self.ref_element_store(slot.clone(), op, el, &arena, true, index);
                self.stmt(StmtKind::RegisterDrop { arena: arena.clone(), place: slot, glue: DropGlue::RefSlot }, span_of(el), None);
                continue;
            }
            let v = self.materialize(op, el.ty, &arena, span_of(el))?;
            self.stmt(StmtKind::Assign(slot, Rvalue::Use(v)), span_of(el), Some(el.id));
        }
        Ok(Operand::Copy(Place::local(dst)))
    }

    /// Records that `local` was given an array it may not own: a field read or a slice still points into the array's owner.
    pub(super) fn note_array_view(&mut self, local: Local, value: &HirExpr, span: Span) -> Res<()> {
        if self.tcx.is_array(self.locals[local.0 as usize].ty) && views_an_array(value) {
            self.note_view(local, span)?;
        }
        Ok(())
    }

    fn note_view(&mut self, local: Local, span: Span) -> Res<()> {
        self.viewed_arrays.insert(local);
        if self.stored_arrays.contains(&local) {
            return Err(BuildError::unsupported(Capability::BorrowedStoreEscapes, span));
        }
        Ok(())
    }

    /// Applies to `local`, captured by address, what the lifted closure `function` does with it as `name`: the variable is
    /// the same one on both sides, so a view taken in one function and a store in another must meet here (#500).
    pub(super) fn note_captured_array(&mut self, function: &str, name: &str, local: Local, elem: TyId, span: Span) -> Res<()> {
        let mut uses = ArrayUses { functions: &self.mono.hir.functions, stored: false, viewed: false };
        uses.function(function, name)?;
        if uses.viewed {
            self.note_view(local, span)?;
        }
        if uses.stored {
            self.note_array_store(local, elem, span)?;
        }
        Ok(())
    }

    /// An element of type `elem` is stored through `local`. A text/array descriptor names no owner arena, so unless `local`
    /// owns the array the store would land in this function's (dying) region.
    pub(super) fn note_array_store(&mut self, local: Local, elem: TyId, span: Span) -> Res<()> {
        let t = self.tcx;
        if t.is_managed_ref(elem) || t.is_string(elem) || t.is_array(elem) {
            self.stored_arrays.insert(local);
            // Any `&rw` local, not only a parameter: `val alias: &rw [..] = &rw buf` has the same owner. shortcut: also rejects an alias of a local array, upgrade when origins are tracked.
            if t.is_rw_ref(self.locals[local.0 as usize].ty) || self.viewed_arrays.contains(&local) {
                return Err(BuildError::unsupported(Capability::BorrowedStoreEscapes, span));
            }
        }
        Ok(())
    }

    /// Stores into `place[idx]` / `vec[idx]`.
    pub(super) fn assign_index(&mut self, name: &str, index: &HirExpr, value: &HirExpr, span: Span) -> Res<()> {
        let local = self.lookup(name, span)?;
        let v = self.with_sink(ArenaTarget::Home(local), |b| b.expr(value))?;
        let idx = self.bare_operand(index)?;
        self.note_array_store(local, value.ty, span)?;
        let base = Place::local(local);
        self.bounds_guard(&base, &idx, span, value);
        let slot = Place { local, proj: vec![Proj::Index(Box::new(idx.clone()))] };
        if self.tcx.is_managed_ref(value.ty) {
            self.ref_element_store(slot, v, value, &ArenaTarget::Home(local), false, idx);
            return Ok(());
        }
        self.stmt(StmtKind::Assign(slot, Rvalue::Use(v)), span, Some(value.id));
        Ok(())
    }

    /// Copies arena-resident values (`String`, arrays, `Vec`, nullables) into `arena`; handles and scalars pass through.
    pub(super) fn materialize(&mut self, op: Operand, ty: TyId, arena: &ArenaTarget, span: Span) -> Res<Operand> {
        let t = self.tcx;
        if t.is_managed_ref(ty) {
            let dst = self.temp(ty);
            self.stmt(StmtKind::Ref(RefOp::Rehome { dst: Place::local(dst), owner: arena.clone(), value: op, adaptive: t.is_adap_ref(ty), keep: false }), span, None);
            return Ok(Operand::Move(Place::local(dst)));
        }
        if !(t.is_nullable(ty) || t.is_string(ty) || t.is_array(ty) || t.is_vec(ty)) {
            return Ok(op);
        }
        // A `Vec` already allocated where it is going is passed on as is (a returned `val v = vecNew()`).
        if t.is_vec(ty) && op.place().is_some_and(|p| p.is_bare() && self.handle_move_ok(p, arena)) {
            return Ok(op);
        }
        Ok(self.copy_into(op, ty, arena, span))
    }

    /// `materialize` for a local going into the result sink (returned, or stored in a field of a returned value) that is
    /// not already there: a handle-holding enum or a closure is copied too, as the call result it came from may live in a
    /// loop region the exit resets (#338).
    pub(super) fn materialize_returned_local(&mut self, op: Operand, ty: TyId, arena: &ArenaTarget, span: Span) -> Res<Operand> {
        if *arena != ArenaTarget::ResultSink {
            return Ok(op);
        }
        let local = match &op {
            Operand::Copy(p) | Operand::Move(p) if p.proj.is_empty() => p.local,
            _ => return Ok(op),
        };
        let named = matches!(self.locals[local.0 as usize].kind, LocalKind::Val | LocalKind::Var | LocalKind::Arg);
        let in_result = matches!(self.decl_sinks.get(&local), Some(SinkKey::Other(ArenaTarget::ResultSink)));
        if !(named && !in_result && (self.tcx.is_callable(ty) || self.holds_ref_enum(ty))) {
            return Ok(op);
        }
        Ok(self.copy_into(op, ty, arena, span))
    }

    pub(super) fn copy_into(&mut self, op: Operand, ty: TyId, arena: &ArenaTarget, span: Span) -> Operand {
        if self.tcx.is_fnonce(ty) {
            // Move out of `op` first so a named FnOnce local is consumed, then re-home the temp into
            // `arena` and return a moving operand (`INV-3.8`).
            let moved = self.temp(ty);
            self.stmt(StmtKind::Assign(Place::local(moved), Rvalue::Use(op)), span, None);
            let dst = self.temp(ty);
            self.stmt(StmtKind::CopyInto { dst: Place::local(dst), src: Place::local(moved), arena: arena.clone() }, span, None);
            return Operand::Move(Place::local(dst));
        }
        let src = self.operand_place(op, ty, span);
        let dst = self.temp(ty);
        self.stmt(StmtKind::CopyInto { dst: Place::local(dst), src, arena: arena.clone() }, span, None);
        Operand::Copy(Place::local(dst))
    }
}

/// Whether an array valued `value` may still belong to another owner: only a literal, a call result and a `move`/`promote`
/// are built for the binding that takes them.
fn views_an_array(value: &HirExpr) -> bool {
    let mut tails = Vec::new();
    super::sinks::value_tails(value, &mut tails);
    !tails.iter().all(|t| {
        matches!(
            t.kind,
            HirExprKind::ArrayLit { .. } | HirExprKind::Call { .. } | HirExprKind::Ident { use_kind: UseKind::Move | UseKind::Promote, .. }
        )
    })
}

/// What a lifted closure, and the closures it builds, do with one array captured by address. A binding inside that reuses
/// the name counts as the capture: that can only reject more.
struct ArrayUses<'a> {
    functions: &'a [HirFunction],
    stored: bool,
    viewed: bool,
}

impl ArrayUses<'_> {
    fn function(&mut self, function: &str, name: &str) -> Res<()> {
        let f = self.functions.iter().find(|f| f.name == function);
        let f = f.ok_or_else(|| BuildError::Internal(format!("no lifted closure `{function}`")))?;
        // The one walk over every HIR variant is `children_mut`.
        self.block(&mut f.body.clone(), name)
    }

    fn block(&mut self, b: &mut HirBlock, name: &str) -> Res<()> {
        for s in &mut b.stmts {
            match s {
                HirStmt::Assign { target: HirAssignTarget::Index { name: n, .. }, .. } => self.stored |= n == name,
                HirStmt::Assign { target: HirAssignTarget::Name { name: n }, value } => self.viewed |= n == name && views_an_array(value),
                _ => {}
            }
            for c in s.children_mut() {
                self.child(c, name)?;
            }
        }
        Ok(())
    }

    fn child(&mut self, c: ChildMut<'_>, name: &str) -> Res<()> {
        let e = match c {
            ChildMut::Block(b) => return self.block(b, name),
            ChildMut::Expr(e) => e,
        };
        if let HirExprKind::MakeClosure { function, captures, modes, .. } = &e.kind {
            if captures.iter().zip(modes).any(|(c, m)| *m == crate::hir::CaptureMode::ByAddress && matches!(&c.kind, HirExprKind::Ident { name: n, .. } if n == name)) {
                self.function(function, name)?;
            }
        }
        e.children_mut().into_iter().try_for_each(|c| self.child(c, name))
    }
}
