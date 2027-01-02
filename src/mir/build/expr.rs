//! Expression lowering: every expression yields an [`Operand`], evaluated left to right.

use super::{BuildError, FnBuilder, Res};
use crate::ast::{BinOp, UnaryOp};
use crate::builtins;
use crate::hir::{HirBlock, HirExpr, HirExprKind, HirStmt, UseKind};
use crate::mir::body::*;
use crate::mir::capability::Capability;
use crate::region_walk::RegionSite;
use crate::span::Span;

pub(super) fn span_of(e: &HirExpr) -> Span {
    e.span.unwrap_or_default()
}

/// `vecNew` / `vecWithCapacity` (#285): a vector is allocated where it is declared, like the compiler `Vec` header was,
/// not in the function's result sink, so closures built in its arena can capture the declaring block's objects.
/// A call to one of those whose result is a prelude vector: a user function that merely shares the name keeps the normal result-sink rules.
pub(super) fn is_vec_factory_call_of(tcx: &crate::ty::TyCtx, name: &str, result: crate::ty::TyId) -> bool {
    is_vec_factory(name) && tcx.is_vec(result)
}

pub(super) fn is_vec_factory(name: &str) -> bool {
    ["vecNew", "vecWithCapacity", "segVecNew", "segVecWithCapacity"].iter().any(|f| name == *f || name.strip_prefix(f).is_some_and(|rest| rest.starts_with('<')))
}

impl<'a> FnBuilder<'a> {
    /// Evaluates `e`. An owned `Ref` or `FnOnce` temporary comes back as `Move` so its single consumer is checkable.
    pub(super) fn expr(&mut self, e: &HirExpr) -> Res<Operand> {
        let op = self.expr_inner(e)?;
        match op {
            Operand::Copy(p)
                if p.is_bare()
                    && self.locals[p.local.0 as usize].kind == LocalKind::Temp
                    && (self.tcx.is_managed_ref(e.ty)
                        || self.tcx.is_fnonce(e.ty)
                        || self.tcx.is_fnonce(self.locals[p.local.0 as usize].ty)) =>
            {
                Ok(Operand::Move(p))
            }
            other => Ok(other),
        }
    }

    fn expr_inner(&mut self, e: &HirExpr) -> Res<Operand> {
        let span = span_of(e);
        match &e.kind {
            HirExprKind::Int { value } => Ok(Operand::Const(Const::Int(*value))),
            HirExprKind::Float { value } => Ok(Operand::Const(Const::Float(*value))),
            HirExprKind::Bool { value } => Ok(Operand::Const(Const::Bool(*value))),
            HirExprKind::Str { value } => Ok(Operand::Const(Const::Str(value.clone()))),
            HirExprKind::Ident { name, use_kind } => self.ident(e, name, *use_kind),
            HirExprKind::Binary { op, lhs, rhs } => self.binary(e, op, lhs, rhs),
            HirExprKind::Unary { op, expr } => self.unary(e, op, expr),
            HirExprKind::Call { callee, args } => self.call(e, callee, args),
            HirExprKind::MakeClosure { function, captures, modes, is_move } => self.make_closure(e, function, captures, modes, *is_move),
            HirExprKind::Closure { .. } => Err(BuildError::Internal("a closure expression survived mono lifting".into())),
            HirExprKind::If { cond, then_block, else_block } => self.if_expr(e, cond, then_block, else_block.as_ref()),
            HirExprKind::Index { .. } => self.index(e),
            HirExprKind::Slice { receiver, lo, hi } => self.slice(e, receiver, lo, hi),
            HirExprKind::Field { receiver, name, safe } => self.field(e, receiver, name, *safe),
            HirExprKind::ArrayLit { elements } => self.array_lit(e, elements),
            HirExprKind::ObjectConstruct { class_name, fields } => self.object_construct(e, class_name, fields),
            HirExprKind::EnumConstruct { enum_name, variant, fields } => self.enum_construct(e, enum_name, variant, fields),
            HirExprKind::ObjectField { receiver, field_index, safe, .. } => self.object_field(e, receiver, *field_index, *safe),
            HirExprKind::None => self.make_none(e.ty, span),
            HirExprKind::Some(inner) => {
                let v = self.expr(inner)?;
                self.make_some(e.ty, v, inner.ty, span)
            }
            HirExprKind::Match { scrutinee, arms } => self.match_expr(e, scrutinee, arms),
            HirExprKind::RefCreate(inner) => self.ref_create(e, inner),
            // A conversion re-creates the handle in the sink arena with the destination's kind (`Rehome`: `None` and an
            // expired `Weak` give `None`, a live `Weak` is upgraded under a pin), never a `Clone` across types.
            HirExprKind::ArenaToRef(inner) | HirExprKind::RefToArena(inner) => {
                let src = self.expr(inner)?;
                let dst = self.temp(e.ty);
                let owner = if self.returned.contains(&e.id) { ArenaTarget::ResultSink } else { self.sink.clone() };
                let adaptive = self.tcx.is_adap_ref(e.ty);
                self.stmt(StmtKind::Ref(RefOp::Rehome { dst: Place::local(dst), owner, value: src, adaptive, keep: false }), span, Some(e.id));
                Ok(Operand::Move(Place::local(dst)))
            }
            HirExprKind::PresenceMatch { bindings, some_block, none_block } => self.presence(e, bindings, some_block, none_block.as_ref()),
        }
    }

    pub(super) fn assign_temp(&mut self, e: &HirExpr, rvalue: Rvalue) -> Operand {
        let temp = self.temp(e.ty);
        self.stmt(StmtKind::Assign(Place::local(temp), rvalue), span_of(e), Some(e.id));
        Operand::Copy(Place::local(temp))
    }

    fn ident(&mut self, e: &HirExpr, name: &str, use_kind: UseKind) -> Res<Operand> {
        let local = self.lookup(name, span_of(e))?;
        let place = Place::local(local);
        match use_kind {
            UseKind::Local | UseKind::Shared | UseKind::Copy => Ok(Operand::Copy(place)),
            UseKind::Borrow => Ok(Operand::Reborrow(place)),
            UseKind::Move | UseKind::Promote | UseKind::RefCopy | UseKind::RefMove => self.ident_moved(e, place, use_kind),
        }
    }

    fn binary(&mut self, e: &HirExpr, op: &BinOp, lhs: &HirExpr, rhs: &HirExpr) -> Res<Operand> {
        let span = span_of(e);
        match op {
            BinOp::And | BinOp::Or => return self.logical(e, matches!(op, BinOp::And), lhs, rhs),
            BinOp::Elvis => return self.elvis(e, lhs, rhs),
            BinOp::RangeTo => return Err(BuildError::unlowered("a range outside `for`", span)),
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Gt | BinOp::Lt | BinOp::Ge | BinOp::Le | BinOp::Eq | BinOp::Ne => {}
        }
        let special = |t| self.tcx.is_managed_ref(t) || self.tcx.is_text(t) || self.tcx.is_nullable(t);
        if matches!(op, BinOp::Eq | BinOp::Ne)
            && (special(lhs.ty) || special(rhs.ty) || matches!(lhs.kind, HirExprKind::None) || matches!(rhs.kind, HirExprKind::None))
        {
            return self.equality(e, matches!(op, BinOp::Ne), lhs, rhs);
        }
        // Only scalars reach `Rvalue::Binary`: `==` on objects has no lowering.
        let scalar = |t| matches!(self.tcx.data(self.tcx.ref_inner(t).unwrap_or(t)), crate::ty::TyData::Prim(_));
        if !scalar(lhs.ty) || !scalar(rhs.ty) {
            return Err(BuildError::unsupported(Capability::ObjectEquality, span));
        }
        let l = self.expr(lhs)?;
        let r = self.expr(rhs)?;
        // `unit` has one value: both sides ran for their effects, the comparison is a constant.
        if self.is_unit(lhs.ty) {
            return match op {
                BinOp::Eq | BinOp::Ne => Ok(Operand::Const(Const::Bool(matches!(op, BinOp::Eq)))),
                _ => Err(BuildError::Internal(format!("operator {op:?} on `unit` operands"))),
            };
        }
        if matches!(op, BinOp::Div) && self.tcx.is_integer(e.ty) {
            // Same guards as `guard_int_div` in the LLVM emitter: `/ 0`, and for signed types `MIN / -1`.
            let abort = self.new_block();
            let eq = |b: &mut Self, v: &Operand, c: i64| {
                b.assign_temp_of(b.bool_ty, Rvalue::Binary(BinOp::Eq, v.clone(), Operand::Const(Const::Int(c))), span)
            };
            let zero = eq(self, &r, 0);
            let cont = self.new_block();
            self.terminate(TermKind::Switch { value: zero, cases: vec![(1, abort)], otherwise: cont }, span, Some(e.id));
            self.cur = cont;
            if let Some(min) = signed_min(self.tcx.data(e.ty)) {
                let (neg1_bb, cont) = (self.new_block(), self.new_block());
                let neg1 = eq(self, &r, -1);
                self.terminate(TermKind::Switch { value: neg1, cases: vec![(1, neg1_bb)], otherwise: cont }, span, Some(e.id));
                self.cur = neg1_bb;
                let is_min = eq(self, &l, min);
                self.terminate(TermKind::Switch { value: is_min, cases: vec![(1, abort)], otherwise: cont }, span, Some(e.id));
                self.cur = cont;
            }
            let after = self.cur;
            self.cur = abort;
            self.terminate(TermKind::Abort(AbortReason::Binop), span, Some(e.id));
            self.cur = after;
        }
        Ok(self.assign_temp(e, Rvalue::Binary(op.clone(), l, r)))
    }

    fn assign_temp_of(&mut self, ty: crate::ty::TyId, rvalue: Rvalue, span: Span) -> Operand {
        let temp = self.temp(ty);
        self.stmt(StmtKind::Assign(Place::local(temp), rvalue), span, None);
        Operand::Copy(Place::local(temp))
    }

    /// `a && b` / `a || b`: the right side only runs when the left does not decide the result.
    fn logical(&mut self, e: &HirExpr, is_and: bool, lhs: &HirExpr, rhs: &HirExpr) -> Res<Operand> {
        let span = span_of(e);
        let result = self.temp(self.bool_ty);
        let l = self.expr(lhs)?;
        let (eval_rhs, short, end) = (self.new_block(), self.new_block(), self.new_block());
        // `&&` continues on true, `||` on false.
        let (cases, otherwise) = if is_and { (vec![(1, eval_rhs)], short) } else { (vec![(0, eval_rhs)], short) };
        self.terminate(TermKind::Switch { value: l, cases, otherwise }, span, Some(e.id));
        self.cur = eval_rhs;
        let r = self.expr(rhs)?;
        self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(r)), span, Some(e.id));
        self.goto(end, span);
        self.cur = short;
        self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(Operand::Const(Const::Bool(!is_and)))), span, Some(e.id));
        self.goto(end, span);
        self.cur = end;
        Ok(Operand::Copy(Place::local(result)))
    }

    fn unary(&mut self, e: &HirExpr, op: &UnaryOp, inner: &HirExpr) -> Res<Operand> {
        match op {
            UnaryOp::Not => {
                let v = self.expr(inner)?;
                Ok(self.assign_temp(e, Rvalue::Unary(MirUnOp::Not, v)))
            }
            UnaryOp::NotNullAssert => self.not_null_assert(e, inner),
            UnaryOp::Borrow { rw } if matches!(&inner.kind, HirExprKind::Index { receiver, .. } if self.is_vec_class_ty(receiver.ty)) => {
                let HirExprKind::Index { receiver, index, .. } = &inner.kind else { return Err(BuildError::unsupported(Capability::FieldAccess, span_of(e))) };
                self.vec_class_view(e, receiver, index, *rw)
            }
            UnaryOp::Borrow { rw } => {
                let src = self.place_of(inner)?;
                let dst = self.temp(e.ty);
                self.stmt(StmtKind::Borrow { dst: Place::local(dst), src, rw: *rw }, span_of(e), Some(e.id));
                Ok(Operand::Copy(Place::local(dst)))
            }
        }
    }

    fn call(&mut self, e: &HirExpr, callee: &HirExpr, args: &[HirExpr]) -> Res<Operand> {
        let span = span_of(e);
        let HirExprKind::Ident { name, use_kind } = &callee.kind else {
            // A closure stored in a field (`holder.on()`): the callee is a value.
            if self.tcx.func_sig(self.tcx.base(callee.ty)).is_none() {
                return Err(BuildError::unsupported(Capability::IndirectCall, span));
            }
            // INV-3.9: evaluate callee expression BEFORE args (strict left-to-right).
            // Materialize a non-bare field place into a temp before impure args so mutations/side effects
            // in args cannot change the callee; pure args (e.g. `c.value.value(n)`) stay unwrapped because
            // LLVM loads `env`/`code` before reading arg operands, preserving nested-field provenance in `mir::lease`.
            let raw_callee = self.with_sink(ArenaTarget::Current, |b| b.expr(callee))?;
            let callee_op = if !args.is_empty()
                && !args.iter().all(|a| crate::typeck::is_pure_arg(self.tcx, a))
                && raw_callee.place().is_some_and(|p| !p.is_bare())
            {
                let was_move = matches!(raw_callee, Operand::Move(_));
                let tmp = self.temp(callee.ty);
                self.stmt(StmtKind::Assign(Place::local(tmp), Rvalue::Use(raw_callee)), span, Some(callee.id));
                if was_move {
                    Operand::Move(Place::local(tmp))
                } else {
                    Operand::Copy(Place::local(tmp))
                }
            } else {
                raw_callee
            };
            let ops = self.with_sink(ArenaTarget::Current, |b| b.exprs(args))?;
            return Ok(self.call_closure(e, callee_op, ops));
        };
        let through_value = *use_kind == UseKind::Copy;
        if through_value {
            if self.tcx.func_sig(self.tcx.base(callee.ty)).is_none() {
                return Err(BuildError::unsupported(Capability::IndirectCall, span));
            }
            let local = self.lookup(name, span)?;
            let local_ty = self.locals[local.0 as usize].ty;
            let is_once = self.tcx.is_fnonce(local_ty) || self.tcx.is_fnonce(callee.ty);
            let raw_callee = if is_once {
                Operand::Move(Place::local(local))
            } else {
                Operand::Copy(Place::local(local))
            };
            // INV-3.9: materialize callee BEFORE evaluating `args` so moves/reassignments in `args` see left-to-right order.
            let callee_op = if args.is_empty() {
                raw_callee
            } else {
                let tmp = self.temp(local_ty);
                self.stmt(StmtKind::Assign(Place::local(tmp), Rvalue::Use(raw_callee)), span, Some(callee.id));
                if is_once {
                    Operand::Move(Place::local(tmp))
                } else {
                    Operand::Copy(Place::local(tmp))
                }
            };
            let ops = self.with_sink(ArenaTarget::Current, |b| b.exprs(args))?;
            return Ok(self.call_closure(e, callee_op, ops));
        }
        // `Buf.cap` is matched by name: a user class `Buf` with its own `cap` must not take the intrinsic path.
        let buf_cap = matches!(name.as_str(), "Buf.cap" | "SegBuf.cap") && args.first().is_some_and(|recv| self.tcx.any_buf_elem(recv.ty).is_some());
        if !through_value && (builtins::is_buf_primitive(name) || buf_cap) {
            return self.buf_primitive(e, name, args);
        }
        // Arguments are gathered without the assignment's sink (only `print` keeps it), so nested
        // temporaries do not land in the destination's arena (`call_gathers_without_sink`).
        let arg_sink = if !through_value && builtins::is_print(name) { self.sink.clone() } else { ArenaTarget::Current };
        // A closure passed to a method of the Bork `Vec` has its environment allocated in the vector's arena, so it outlives
        // the pushing scope (as `vec_op_expr` does for the compiler `Vec`).
        let vec_home = match args.first().map(|r| match &r.kind {
            HirExprKind::Unary { expr, .. } => &**expr,
            _ => r,
        }) {
            Some(HirExpr { kind: HirExprKind::Ident { name: recv, .. }, .. }) if self.prelude_vec_method(name, args).is_some() => Some(ArenaTarget::Home(self.lookup(recv, span)?)),
            _ => None,
        };
        let ops = match vec_home {
            Some(home) => {
                let mut ops = Vec::with_capacity(args.len());
                for (i, a) in args.iter().enumerate() {
                    let sink = if i > 0 && self.tcx.is_callable(a.ty) { home.clone() } else { arg_sink.clone() };
                    ops.push(self.with_sink(sink, |b| b.expr(a))?);
                }
                ops
            }
            None => self.with_sink(arg_sink, |b| b.exprs(args))?,
        };
        if let Some(abi) = self.abi_of(name).filter(|_| !through_value) {
            let mut hidden = Vec::new();
            if abi.caller_parent {
                hidden.push(ArenaTarget::Current);
            }
            if abi.result_sink {
                let target = if is_vec_factory_call_of(self.tcx, name, e.ty) { self.sink.clone() } else { self.call_result_sink(e.id, e.ty) };
                hidden.push(self.given(e, target, span));
            }
            let dest = self.temp(e.ty);
            let target = self.new_block();
            // Only the final build reads the plan; the neutral builds that feed the planner never claim freshness.
            let ret_origin = if self.neutral() { RetOrigin::Unknown } else { self.mono.memory_plan.result_origins.get(name).copied().unwrap_or_default() };
            self.terminate(
                TermKind::Call { callee: name.clone(), args: ops, hidden, dest: Place::local(dest), target: Some(target), ret_borrows: Vec::new(), vec_method: self.prelude_vec_method(name, args), ret_origin },
                span,
                Some(e.id),
            );
            self.cur = target;
            return Ok(if self.is_unit(e.ty) { Operand::Const(Const::Unit) } else { Operand::Copy(Place::local(dest)) });
        }
        if !through_value && builtins::is_print(name) {
            let newline = name == "println";
            let text = args.first().is_some_and(|a| self.tcx.is_text(a.ty));
            let op = match (newline, text) {
                (false, false) => IntrinsicOp::PrintInt,
                (true, false) => IntrinsicOp::PrintlnInt,
                (false, true) => IntrinsicOp::PrintStr,
                (true, true) => IntrinsicOp::PrintlnStr,
            };
            self.stmt(StmtKind::Intrinsic { dst: None, op, args: ops, arena: None }, span, Some(e.id));
            return Ok(Operand::Const(Const::Unit));
        }
        if !through_value && builtins::is_ref_count(name) {
            return Ok(self.ref_count(e, name == "weakCount", &ops));
        }
        if !through_value && builtins::is_string_alloc(name) {
            let op = if builtins::is_concat(name) { IntrinsicOp::Concat } else { IntrinsicOp::StringFromUtf8 };
            let dst = self.temp(e.ty);
            let arena = Some(self.sink.clone());
            self.stmt(StmtKind::Intrinsic { dst: Some(Place::local(dst)), op, args: ops, arena }, span, Some(e.id));
            return Ok(Operand::Copy(Place::local(dst)));
        }
        // Not a user function and not a builtin: a call through a closure value.
        if self.tcx.func_sig(self.tcx.base(callee.ty)).is_some() {
            if let Ok(local) = self.lookup(name, span) {
                return Ok(self.call_closure(e, Operand::Copy(Place::local(local)), ops));
            }
        }
        Err(BuildError::unsupported(Capability::IndirectCall, span))
    }

    /// Where a call's result is allocated. A function with a result sink sends every call result there, so one made in a
    /// loop body piled up per iteration (a `filter` rejecting many items). A value only reaches the caller through
    /// `return`, which copies it into the result sink (`materialize`), so inside a loop it stays in the loop's own
    /// arena whatever the callee does with it, provided it is a type `return` copies whole (`copies_on_escape`) (#338);
    /// any other handle result stays in the result sink unless `local_loop_calls` showed it never leaves the iteration (#327).
    pub(super) fn call_result_sink(&self, id: crate::hir::NodeId, ty: crate::ty::TyId) -> ArenaTarget {
        if self.returned.contains(&id) {
            return ArenaTarget::ResultSink;
        }
        // The object that takes the result, or what is in it, by its handle keeps the arena it is built in (#604). A `Vec`
        // is copied into the holder instead. The planner's input never makes this choice.
        if !self.neutral() && self.moves_handle(ty) && !self.tcx.is_vec(ty) {
            if let Some(holder) = self.holder_sink(id) {
                return holder;
            }
        }
        // Planned `Local` by `sinks::local_loop_calls`: only called or matched, so it never leaves the iteration (#327).
        let local = self.planned_sinks.get(&id) == Some(&super::sinks::Sink::Local);
        // Outside any loop nothing resets the region before the caller sees the result; inside one a result `return`
        // cannot copy out whole (a class object, a plain enum) may be handed out as is, so it keeps the result sink.
        let may_be_returned = (self.moves_handle(ty) || self.tcx.is_callable(ty)) && !self.copies_on_escape(ty, 0) && !local;
        if self.abi.result_sink && (self.loops.is_empty() || may_be_returned) { ArenaTarget::ResultSink } else { self.sink.clone() }
    }

    /// A call through the closure value `callee`; the result goes where the surrounding expression allocates.
    fn call_closure(&mut self, e: &HirExpr, callee: Operand, args: Vec<Operand>) -> Operand {
        let abi = super::abi_for_return(self.tcx, e.ty);
        let mut hidden = Vec::new();
        if abi.caller_parent {
            hidden.push(ArenaTarget::Current);
        }
        if abi.result_sink {
            let target = self.call_result_sink(e.id, e.ty);
            hidden.push(self.given(e, target, span_of(e)));
        }
        let dest = self.temp(e.ty);
        let target = self.new_block();
        self.terminate(TermKind::CallClosure { callee, args, hidden, dest: Place::local(dest), target: Some(target) }, span_of(e), Some(e.id));
        self.cur = target;
        if self.is_unit(e.ty) { Operand::Const(Const::Unit) } else { Operand::Copy(Place::local(dest)) }
    }

    /// Whether `l` is a captured variable this closure body holds by address or in its environment. The captures are the
    /// first parameters, right after the return local.
    pub(super) fn holds_captured(&self, l: Local) -> bool {
        let k = (l.0 as usize).checked_sub(1);
        k.is_some_and(|k| self.function.env_modes.get(k).is_some_and(|m| *m != crate::hir::CaptureMode::ByValue))
    }

    /// Where an environment goes for the surrounding expression: the result sink for a returned closure (`return`, or a `val`
    /// that is returned: `sinks::result_hoists`), the current region otherwise.
    pub(super) fn env_arena(&self) -> ArenaTarget {
        match &self.sink {
            // A closure value does not name its variable's arena (as an object handle does): use the region the variable was declared in,
            // or `ResultSink` when the owner binding was itself placed in `ResultSink` (e.g. a returned `Vec<()->T>`).
            // A `&rw Vec` parameter's arena is the caller's: read it from the object at run time.
            ArenaTarget::Home(h) if matches!(self.decl_sinks.get(h), Some(super::SinkKey::Other(ArenaTarget::ResultSink))) => ArenaTarget::ResultSink,
            ArenaTarget::Home(h) if self.is_vec_class_ty(self.locals[h.0 as usize].ty) && (self.locals[h.0 as usize].kind == LocalKind::Arg || self.tcx.is_ref(self.locals[h.0 as usize].ty)) => ArenaTarget::ObjectArena(*h),
            // A captured variable's arena is its owner's, not a region of this body (#565): lowering reads it from the environment.
            ArenaTarget::Home(h) if self.holds_captured(*h) => ArenaTarget::Home(*h),
            ArenaTarget::Home(h) => ArenaTarget::Region(self.locals[h.0 as usize].region),
            other => other.clone(),
        }
    }

    /// A closure value (RFC 0007): each capture enters the environment according to its own [`CaptureMode`] (D1).
    fn make_closure(&mut self, e: &HirExpr, function: &str, captures: &[HirExpr], modes: &[crate::hir::CaptureMode], is_move: bool) -> Res<Operand> {
        use crate::hir::CaptureMode;
        let has_in_place = modes.contains(&CaptureMode::InPlace);
        let arena = if (is_move || has_in_place) && !captures.is_empty() { self.env_arena() } else { ArenaTarget::Current };
        if !captures.is_empty() {
            self.note_opening(e.id);
        }
        let mut operands = Vec::with_capacity(captures.len());
        for (c, &mode) in captures.iter().zip(modes) {
            if mode == CaptureMode::ByAddress {
                // The environment keeps this variable's address, so the closure updates the variable itself.
                let HirExprKind::Ident { name, .. } = &c.kind else {
                    return Err(BuildError::Internal("a closure capture is a name".into()));
                };
                let local = self.lookup(name, span_of(c))?;
                if let Some(elem) = self.tcx.array_elem(c.ty) {
                    self.note_captured_array(function, name, local, elem, span_of(c))?;
                }
                operands.push(Operand::Copy(Place::local(local)));
            } else {
                // Owned / by-value captures are materialized in the environment's arena.
                let op = self.with_sink(arena.clone(), |b| b.expr(c))?;
                operands.push(op);
            }
        }
        // INV-2.2: `owned_refs[i]` is true only for direct managed refs (`Ref`/`ArenaRef`) in `InPlace`.
        let owned_refs: Vec<bool> = captures
            .iter()
            .zip(modes)
            .map(|(c, &mode)| mode == CaptureMode::InPlace && self.tcx.is_managed_ref(c.ty))
            .collect();
        // The environment stores its own handle: the captured variable keeps (and later releases) the original.
        for ((op, owned), hir) in operands.iter_mut().zip(&owned_refs).zip(captures) {
            if *owned {
                let dst = self.temp(hir.ty);
                self.stmt(StmtKind::Ref(RefOp::Clone { dst: Place::local(dst), src: op.clone() }), span_of(e), Some(e.id));
                *op = Operand::Move(Place::local(dst));
            }
        }
        let arena = self.together_arena(e.id, span_of(e))?.map_or(arena, |(_, together)| together);
        Ok(self.assign_temp(e, Rvalue::Closure { function: function.to_string(), captures: operands, modes: modes.to_vec(), owned_refs, arena }))
    }

    fn if_expr(&mut self, e: &HirExpr, cond: &HirExpr, then_block: &HirBlock, else_block: Option<&HirBlock>) -> Res<Operand> {
        let span = span_of(e);
        self.note_leaves(e);
        let c = self.expr(cond)?;
        let result = (!self.is_unit(e.ty)).then(|| self.temp(e.ty));
        let then_b = self.new_block();
        let else_b = else_block.map(|_| self.new_block());
        let merge = self.new_block();
        self.terminate(TermKind::Switch { value: c, cases: vec![(1, then_b)], otherwise: else_b.unwrap_or(merge) }, span, Some(e.id));
        self.cur = then_b;
        self.branch(RegionSite::IfThen, then_block, result, merge, span)?;
        if let (Some(b), Some(block)) = (else_b, else_block) {
            self.cur = b;
            self.branch(RegionSite::IfElse, block, result, merge, span)?;
        }
        self.cur = merge;
        Ok(result.map_or(Operand::Const(Const::Unit), |r| Operand::Copy(Place::local(r))))
    }

    /// One arm of an `if`: a region whose trailing value (if any) goes to `result`.
    fn branch(&mut self, site: RegionSite, block: &HirBlock, result: Option<Local>, merge: BlockId, span: Span) -> Res<()> {
        let sink = result.map(|r| self.locals[r.0 as usize].ty).filter(|&ty| self.owning(ty)).map(|_| self.outer_sink());
        let (peeled, _, _) = self.enter_region(site, block, false, None, span)?;
        match sink {
            Some(s) => self.with_sink(s, |b| b.block_value(peeled, result))?,
            None => self.block_value(peeled, result)?,
        }
        self.exit_region(span)?;
        self.goto(merge, span);
        Ok(())
    }

    /// Lowers `block`; with `result`, the last expression statement is its value.
    pub(super) fn block_value(&mut self, block: &HirBlock, result: Option<Local>) -> Res<()> {
        self.block_value_in(block, result, None)
    }

    /// As [`Self::block_value`]; with `rehome` a `Ref` result is moved, and an array or `String` result copied, into that arena first
    /// (a presence arm's value must outlive the arm's region and its observation, as `emit_presence_arm` does; an array or `String` read
    /// from the observed payload would otherwise alias memory only the released observation protects, #473).
    pub(super) fn block_value_in(&mut self, block: &HirBlock, result: Option<Local>, rehome: Option<&ArenaTarget>) -> Res<()> {
        let Some(result) = result else { return self.stmts(block) };
        let Some((last, prefix)) = block.stmts.split_last() else { return Ok(()) };
        for (i, s) in prefix.iter().enumerate() {
            self.stmt_of(s, block.statement_spans.get(i).copied().unwrap_or_default())?;
        }
        match last {
            HirStmt::Expr(value) => {
                let mut v = self.expr(value)?;
                v = self.settle(value, v)?;
                if let Some(arena) = rehome.filter(|_| self.tcx.is_array(value.ty) || self.tcx.is_string(value.ty)) {
                    v = self.materialize(v, value.ty, arena, span_of(value))?;
                }
                self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(v)), span_of(value), Some(value.id));
                Ok(())
            }
            other => self.stmt_of(other, block.statement_spans.get(prefix.len()).copied().unwrap_or_default()),
        }
    }
}

/// Smallest value of a signed integer type, the dividend that overflows on `/ -1`.
fn signed_min(data: &crate::ty::TyData) -> Option<i64> {
    use crate::hir::Prim;
    let bits = match data {
        crate::ty::TyData::Prim(Prim::I8) => 8,
        crate::ty::TyData::Prim(Prim::I16) => 16,
        crate::ty::TyData::Prim(Prim::I32) => 32,
        crate::ty::TyData::Prim(Prim::I64) => 64,
        _ => return None,
    };
    Some(i64::MIN >> (64 - bits))
}
