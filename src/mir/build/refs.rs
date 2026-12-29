//! Ownership: moves and promotes, the `Ref` protocol, `if val` and drop registration.

use super::expr::span_of;
use super::{BuildError, FnBuilder, Res, SinkKey};
use crate::hir::{HirBlock, HirConditionalBindings, HirExpr, UseKind};
use crate::mir::body::*;
use crate::mir::capability::Capability;
use crate::region_walk::RegionSite;
use crate::span::Span;
use crate::ty::TyId;

impl<'a> FnBuilder<'a> {
    /// Whether a value of `ty` is allocated in its consumer's arena (so branches must allocate in the outer one).
    pub(super) fn owning(&self, ty: TyId) -> bool {
        self.tcx.owns_result(ty) || self.tcx.uses_arena_storage(ty)
    }

    /// The arena a value must survive in when it is produced inside a region that is about to close.
    pub(super) fn outer_sink(&self) -> ArenaTarget {
        if self.sink != ArenaTarget::Current {
            return self.sink.clone();
        }
        self.innermost_pushed().map_or(ArenaTarget::Current, ArenaTarget::Region)
    }

    /// Local holding the value of `op`, for ops that name an arena through a local.
    pub(super) fn operand_local(&mut self, op: Operand, ty: TyId, span: Span) -> Local {
        let place = self.operand_place(op, ty, span);
        if place.is_bare() {
            return place.local;
        }
        let temp = self.temp(ty);
        self.stmt(StmtKind::Assign(Place::local(temp), Rvalue::Use(Operand::Copy(place))), span, None);
        temp
    }

    /// A class object, or an enum (also behind `T?`): a handle into the arena that holds it. Copying it would leave its
    /// fields pointing into the source arena, so a `move` passes the handle instead.
    pub(super) fn moves_handle(&self, ty: TyId) -> bool {
        let t = self.tcx;
        let payload = if t.is_nullable(ty) { t.enum_args(ty).and_then(|(_, a)| a.first().copied()).unwrap_or(ty) } else { ty };
        t.enum_args(payload).is_some() || (t.record_def(ty).is_some() && !t.is_managed_ref(ty))
    }

    /// Whether the arena `decl` is not freed before the arena `dest` names: the same region, an enclosing one, or one
    /// that outlives every region (the caller's result arena).
    fn outlives(&self, decl: &SinkKey, dest: &SinkKey) -> bool {
        let region_of = |key: &SinkKey| match key {
            SinkKey::Region(r) => Some(*r),
            // An object's arena is the one its owner was declared in.
            SinkKey::Other(ArenaTarget::Home(h)) => Some(self.locals[h.0 as usize].region),
            SinkKey::Other(_) => None,
        };
        match (decl, region_of(decl), region_of(dest)) {
            (SinkKey::Other(ArenaTarget::ResultSink | ArenaTarget::CallerParent | ArenaTarget::Root), ..) => true,
            (_, Some(d), Some(r)) => std::iter::successors(Some(r), |r| self.regions[r.0 as usize].parent).any(|r| r == d),
            _ => decl == dest,
        }
    }

    /// `move x` of an object: the handle is passed on, which is only sound when `x` was allocated in an arena that
    /// outlives its new owner. `mir::build::sinks` allocates the initialiser there for `outer = move inner` (next statement) and
    /// `return move a`; anywhere else the object would die with its region, so the move is reported instead.
    /// Whether the handle in `place` may be passed on as is: it was allocated in an arena that outlives the sink's.
    pub(super) fn handle_move_ok(&self, place: &Place, arena: &ArenaTarget) -> bool {
        let dest = self.sink_key(arena);
        match self.decl_sinks.get(&place.local) {
            Some(decl) => self.outlives(decl, &dest),
            // A parameter lives in the caller's arena, which outlives this call and every region in it. Any other
            // local without a recorded declaration (a temporary, a binding) has no known arena: reject it.
            None => self.locals[place.local.0 as usize].kind == LocalKind::Arg && !matches!(&dest, SinkKey::Other(ArenaTarget::Home(h)) if self.locals[h.0 as usize].kind == LocalKind::Arg),
        }
    }

    /// Where `move` of a closure has to leave its environment; `None`: the destination takes the handle, as before (#583).
    /// An object is not a destination: a copy would hide from `mir::escape` what the environment holds (#573). A raw
    /// `ResultSink` is `materialize_returned_local`'s.
    fn move_env_arena(&self) -> Option<ArenaTarget> {
        match &self.sink {
            ArenaTarget::ObjectArena(_) | ArenaTarget::ResultSink => None,
            ArenaTarget::Home(h) if self.moves_handle(self.locals[h.0 as usize].ty) => None,
            _ => Some(self.env_arena()),
        }
    }

    /// Whether the environment a local declared in `src`'s region holds is shown to live as long as `arena`.
    fn env_stays(&self, src: Local, arena: &ArenaTarget) -> bool {
        let dest = self.sink_key(arena);
        // The arena of another parameter or captured variable is not ordered with this one, though both sit in the root region.
        let foreign_home = matches!(&dest, SinkKey::Other(ArenaTarget::Home(h)) if *h != src && self.locals[h.0 as usize].kind == LocalKind::Arg);
        !foreign_home && self.outlives(&SinkKey::Region(self.locals[src.0 as usize].region), &dest)
    }

    fn move_handle(&mut self, place: Place, span: Span) -> Res<Operand> {
        let ok = self.handle_move_ok(&place, &self.sink.clone());
        if !ok {
            let captured = |l: Local| (l.0 as usize).checked_sub(1).is_some_and(|k| k < self.function.env_modes.len());
            let between = captured(place.local) && matches!(self.sink, ArenaTarget::Home(h) if self.holds_captured(h));
            let capability = if between { Capability::CaptureOrderUnknown } else { Capability::MoveEscapesArena };
            return Err(BuildError::unsupported(capability, span));
        }
        Ok(Operand::Move(place))
    }

    pub(super) fn ident_moved(&mut self, e: &HirExpr, place: Place, use_kind: UseKind) -> Res<Operand> {
        let span = span_of(e);
        match use_kind {
            UseKind::RefMove => {
                let dst = self.temp(e.ty);
                self.stmt(StmtKind::Ref(RefOp::MoveOut { dst: Place::local(dst), src: place }), span, Some(e.id));
                Ok(Operand::Copy(Place::local(dst)))
            }
            UseKind::RefCopy => {
                let dst = self.temp(e.ty);
                self.stmt(StmtKind::Ref(RefOp::Clone { dst: Place::local(dst), src: Operand::Copy(place) }), span, Some(e.id));
                Ok(Operand::Copy(Place::local(dst)))
            }
            _ => {
                let t = self.tcx;
                // Trivially copy values (`Prim`) are never consumed; lower explicit `move n` as `Copy`
                // so `mir::verify`'s per-operation duplicate-move check applies strictly to consuming values.
                if t.is_trivially_copy(e.ty) {
                    return Ok(Operand::Copy(place));
                }
                // A closure is a handle to its environment: copied when the destination may outlive it (#583).
                // An `FnMut` has one owner (RFC 0007 3.5), so nothing observes whether it was copied.
                if t.is_callable(e.ty) && !t.is_nullable(e.ty) {
                    if let Some(arena) = self.move_env_arena().filter(|a| !place.is_bare() || !self.env_stays(place.local, a)) {
                        let moved = self.temp(e.ty);
                        self.stmt(StmtKind::Move { dst: Place::local(moved), src: place }, span, Some(e.id));
                        return Ok(self.copy_into(Operand::Move(Place::local(moved)), e.ty, &arena, span));
                    }
                    return Ok(Operand::Move(place));
                }
                // A `Vec` that cannot be passed on as a handle (it would die before its new owner) is copied instead; so is
                // one for a captured variable, whose arena is no region of this body.
                let captured = matches!(self.sink, ArenaTarget::Home(h) if self.holds_captured(h));
                if self.moves_handle(e.ty) && !(t.is_vec(e.ty) && (captured || !self.handle_move_ok(&place, &self.sink.clone()))) {
                    return self.move_handle(place, span);
                }
                if !(t.is_nullable(e.ty) || t.is_string(e.ty) || t.is_array(e.ty) || t.is_vec(e.ty)) {
                    return Ok(Operand::Move(place));
                }
                // These are copied into the sink arena; the source is marked moved by the `Move`.
                let moved = self.temp(e.ty);
                self.stmt(StmtKind::Move { dst: Place::local(moved), src: place }, span, Some(e.id));
                let arena = self.sink.clone();
                self.materialize(Operand::Move(Place::local(moved)), e.ty, &arena, span)
            }
        }
    }

    /// `RefCreate(object)`: a handle from the sink arena to the object's own arena.
    pub(super) fn ref_create(&mut self, e: &HirExpr, inner: &HirExpr) -> Res<Operand> {
        let span = span_of(e);
        let obj = self.expr(inner)?;
        let object = self.operand_local(obj, inner.ty, span);
        let dst = self.temp(e.ty);
        let source = self.sink.clone();
        self.stmt(
            StmtKind::Ref(RefOp::Create {
                dst: Place::local(dst),
                source,
                target: ArenaTarget::ObjectArena(object),
                object: Operand::Copy(Place::local(object)),
                adaptive: self.tcx.is_adap_ref(e.ty),
            }),
            span,
            Some(e.id),
        );
        Ok(Operand::Copy(Place::local(dst)))
    }

    pub(super) fn ref_count(&mut self, e: &HirExpr, weak: bool, args: &[Operand]) -> Operand {
        let dst = self.temp(e.ty);
        let value = args.first().cloned().unwrap_or(Operand::Const(Const::Unit));
        self.stmt(StmtKind::Ref(RefOp::Count { dst: Place::local(dst), value, weak }), span_of(e), Some(e.id));
        Operand::Copy(Place::local(dst))
    }

    /// Registers the release of a `Ref` local with its home arena.
    pub(super) fn register_ref_local(&mut self, local: Local, ty: TyId, span: Span) {
        if self.tcx.is_managed_ref(ty) {
            self.stmt(StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: Place::local(local), glue: DropGlue::RefSlot }, span, None);
        }
    }

    /// `if val a = x, b = y { .. } else { .. }`: each source is observed; any absence takes the `else` path.
    pub(super) fn presence(
        &mut self,
        e: &HirExpr,
        bindings: &HirConditionalBindings,
        some_block: &HirBlock,
        none_block: Option<&HirBlock>,
    ) -> Res<Operand> {
        let span = span_of(e);
        self.note_leaves(e);
        let result = (!self.is_unit(e.ty)).then(|| self.temp(e.ty));
        let outer = self.mark();
        let sink = self.owning(e.ty).then(|| self.outer_sink());
        let (merge, none_b) = (self.new_block(), self.new_block());
        let some_b = self.new_block();
        let head = bindings.head.as_ref();
        let (obj, absent) = self.observe(&head.value, head.binding_ty, span, e)?;
        self.terminate(TermKind::Switch { value: Operand::Copy(Place::local(absent)), cases: vec![(1, none_b)], otherwise: some_b }, span, Some(e.id));
        self.cur = some_b;
        let (peeled, _, _) = self.enter_region(RegionSite::PresenceSome, some_block, false, None, span)?;
        self.stmt(StmtKind::ObservationRegister { arena: ArenaTarget::Current, obs: obj.0 }, span, None);
        self.declare(&head.name.name, obj.1);
        let cleanup = (!bindings.tail.is_empty()).then(|| self.new_block());
        for tail in &bindings.tail {
            let (o, a) = self.observe(&tail.value, tail.binding_ty, span, e)?;
            let next = self.new_block();
            let on_absent = cleanup.expect("created for a non-empty tail");
            self.terminate(TermKind::Switch { value: Operand::Copy(Place::local(a)), cases: vec![(1, on_absent)], otherwise: next }, span, Some(e.id));
            self.cur = next;
            self.stmt(StmtKind::ObservationRegister { arena: ArenaTarget::Current, obs: o.0 }, span, None);
            self.declare(&tail.name.name, o.1);
        }
        if let Some(cleanup) = cleanup {
            // A failed tail guard leaves the `Some` region and takes the absent path.
            let body_start = self.cur;
            self.cur = cleanup;
            self.exit_to(outer, span);
            self.goto(none_b, span);
            self.cur = body_start;
        }
        match &sink {
            Some(s) => self.with_sink(s.clone(), |b| b.block_value_in(peeled, result, Some(s)))?,
            None => self.block_value(peeled, result)?,
        }
        self.exit_region(span)?;
        self.goto(merge, span);
        self.cur = none_b;
        if let Some(block) = none_block {
            match &sink {
                Some(s) => self.with_sink(s.clone(), |b| b.presence_none(block, result, span, Some(s)))?,
                None => self.presence_none(block, result, span, None)?,
            }
        }
        self.goto(merge, span);
        self.cur = merge;
        Ok(result.map_or(Operand::Const(Const::Unit), |r| Operand::Copy(Place::local(r))))
    }

    fn presence_none(&mut self, block: &HirBlock, result: Option<Local>, span: Span, rehome: Option<&ArenaTarget>) -> Res<()> {
        let (peeled, _, _) = self.enter_region(RegionSite::PresenceNone, block, false, None, span)?;
        self.block_value_in(peeled, result, rehome)?;
        self.exit_region(span)
    }

    /// Observes a `Ref` source: `(observation, object)` locals and the `absent` flag; the temporary
    /// `Ref` is released at once, as the observation pins the target.
    fn observe(&mut self, source: &HirExpr, binding_ty: TyId, span: Span, e: &HirExpr) -> Res<((Local, Local), Local)> {
        let value = self.expr(source)?;
        let obs = self.temp(self.unit);
        let object = self.new_local(binding_ty, LocalKind::Val, None);
        let absent = self.temp(self.bool_ty);
        self.stmt(StmtKind::Observe { obs, object, absent, value: as_copy(&value) }, span, Some(e.id));
        self.stmt(StmtKind::Ref(RefOp::Drop(value)), span, Some(e.id));
        Ok(((obs, object), absent))
    }
}

/// The same value, read without consuming it.
pub(super) fn as_copy(op: &Operand) -> Operand {
    match op {
        Operand::Move(p) => Operand::Copy(p.clone()),
        other => other.clone(),
    }
}
