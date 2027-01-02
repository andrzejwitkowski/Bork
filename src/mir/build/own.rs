//! Objects, enums, nullables and `when`: allocation sites, arena choice and `Match`.

use super::expr::span_of;
use super::{BuildError, FnBuilder, Res};
use crate::ast::BinOp;
use crate::hir::{HirArm, HirClassField, HirExpr, HirExprKind, HirPat, HirPatKind, NodeId};
use crate::mir::plan::{ArenaClass, LifetimeDomain};
use crate::mir::body::*;
use crate::mir::capability::Capability;
use crate::region_walk::{pat_binds_owned_ref, RegionSite};
use crate::span::Span;
use crate::ty::TyId;

struct Bound {
    name: String,
    local: Local,
    place: Place,
    ty: TyId,
}

impl<'a> FnBuilder<'a> {
    fn enum_name(&self, ty: TyId, span: Span) -> Res<String> {
        crate::mono::enum_instance_name(self.tcx, ty).ok_or_else(|| BuildError::Internal(format!("no enum instance for type at {span:?}")))
    }

    fn variant_index(&self, enum_name: &str, variant: &str) -> Res<u32> {
        let e = self.mono.hir.enums.iter().find(|e| e.name == enum_name);
        e.and_then(|e| e.variants.iter().position(|v| v.name == variant))
            .map(|i| i as u32)
            .ok_or_else(|| BuildError::Internal(format!("enum `{enum_name}` has no variant `{variant}`")))
    }

    /// Payload type `T` of a nullable `T?`.
    fn nullable_payload(&self, ty: TyId) -> TyId {
        self.tcx.enum_args(ty).and_then(|(_, a)| a.first().copied()).expect("nullable has a payload")
    }

    pub(super) fn make_none(&mut self, ty: TyId, span: Span) -> Res<Operand> {
        if self.tcx.is_managed_ref(ty) {
            return Ok(Operand::Const(Const::None));
        }
        let name = self.enum_name(ty, span)?;
        let variant = self.variant_index(&name, "None")?;
        let dst = self.temp(ty);
        let arena = self.sink.clone();
        self.stmt(StmtKind::Alloc { dst: Place::local(dst), kind: AllocKind::EnumSlot { enum_name: name, variant }, arena }, span, None);
        Ok(Operand::Copy(Place::local(dst)))
    }

    pub(super) fn make_some(&mut self, ty: TyId, inner: Operand, inner_ty: TyId, span: Span) -> Res<Operand> {
        if self.tcx.is_managed_ref(ty) {
            return Ok(inner);
        }
        let name = self.enum_name(ty, span)?;
        let variant = self.variant_index(&name, "Some")?;
        let dst = self.temp(ty);
        let arena = self.sink.clone();
        self.stmt(StmtKind::Alloc { dst: Place::local(dst), kind: AllocKind::EnumSlot { enum_name: name.clone(), variant }, arena: arena.clone() }, span, None);
        let payload = self.materialize(inner, inner_ty, &arena, span)?;
        if self.tcx.is_managed_ref(inner_ty) {
            // A `Ref` payload (`Option<Ref<U>>` from a generic `T = Ref<U>`) goes in through the `Store` protocol and the
            // enum's drop glue, like a constructed `Some(..)` (`enum_construct`).
            let slot = Place { local: dst, proj: vec![Proj::Variant(variant), Proj::Field(0)] };
            self.stmt(StmtKind::Ref(RefOp::Store { slot, owner: arena.clone(), value: payload, fresh: true, adaptive: self.tcx.is_adap_ref(inner_ty) }), span, None);
            if self.enum_has_ref(&name) {
                self.stmt(StmtKind::RegisterDrop { arena, place: Place::local(dst), glue: DropGlue::Enum(name) }, span, None);
            }
            return Ok(Operand::Copy(Place::local(dst)));
        }
        let slot = Place { local: dst, proj: vec![Proj::Some] };
        self.stmt(StmtKind::Assign(slot, Rvalue::Use(payload)), span, None);
        Ok(Operand::Copy(Place::local(dst)))
    }

    /// The arena of the object that takes the value of `id` by its handle, while that object is what the sink names (#604).
    pub(super) fn holder_sink(&self, id: NodeId) -> Option<ArenaTarget> {
        (self.held.contains(&id) && matches!(self.sink, ArenaTarget::Fresh(_) | ArenaTarget::ObjectArena(_))).then(|| self.sink.clone())
    }

    /// The names a construct takes objects by, also through the constructs in its fields.
    fn named_content(&self, values: &[HirExpr], fields: &[HirClassField], out: &mut Vec<Local>) {
        let by_handle = |f: &HirClassField| self.moves_handle(f.ty) && !self.tcx.is_nullable(f.ty) && !self.tcx.is_vec(f.ty);
        for (value, _) in values.iter().zip(fields).filter(|(_, f)| by_handle(f)) {
            match &value.kind {
                HirExprKind::Ident { name, .. } => out.extend(self.lookup(name, span_of(value)).ok().filter(|l| !out.contains(l))),
                HirExprKind::ObjectConstruct { class_name, fields } => {
                    if let Some(class) = self.mono.hir.classes.iter().find(|c| c.name == *class_name) {
                        self.named_content(fields, &class.fields, out);
                    }
                }
                HirExprKind::EnumConstruct { enum_name, variant, fields } => {
                    let decl = self.mono.hir.enums.iter().find(|x| x.name == *enum_name).and_then(|x| x.variants.iter().find(|v| v.name == *variant));
                    if let Some(decl) = decl {
                        self.named_content(fields, &decl.fields, out);
                    }
                }
                _ => {}
            }
        }
    }

    /// The arena of the one `val` whose object a construct takes, when that is the newest free arena (#604). Built in it,
    /// whoever keeps the holder keeps that content too, which no root could do: the content's arena is the older one (I1).
    /// With no dynamic arena made in between, the holder is as old against every other one as an arena of its own would be, so
    /// no reference between them changes between counted and weak. (A block opened in between has an older region arena than
    /// the holder had; a reference it holds may now be weak, which its counters show. The content's arena outlives it.) Anything else (a parameter, a result, a field read, two names, an
    /// arena or a call since the `val`) leaves the holder where it was. Only the named content is covered: whatever else the
    /// holder takes is kept, or not, as before.
    fn beside_content(&self, values: &[HirExpr], fields: &[HirClassField]) -> Option<ArenaTarget> {
        let mut names = Vec::new();
        self.named_content(values, fields, &mut names);
        let [local] = names[..] else { return None };
        let mut arena = self.built_in.get(&local);
        while let Some(ArenaTarget::ObjectArena(of)) = arena {
            arena = self.built_in.get(of);
        }
        matches!(arena, Some(ArenaTarget::Fresh(n)) if self.newest_arena == Some(Local(*n))).then_some(ArenaTarget::ObjectArena(local))
    }

    /// The arena a `Class(..)` / `Enum.V(..)` slot goes into, creating a dynamic one first when the plan says so.
    fn construct_arena(&mut self, e: &HirExpr, values: &[HirExpr], fields: &[HirClassField]) -> ArenaTarget {
        let span = span_of(e);
        self.note_opening(e.id);
        if self.neutral() {
            return self.sink.clone();
        }
        let Some(plan) = self.mono.memory_plan.allocation_at(e.id) else { return self.sink.clone() };
        let sink_or_result = if self.abi.result_sink { ArenaTarget::ResultSink } else { self.sink.clone() };
        match plan.class {
            ArenaClass::Lexical => self.sink.clone(),
            ArenaClass::Dynamic => {
                // A holder that lives in a block ends before older content does; one built into another object goes where
                // that one says.
                if plan.lifetime_domain == LifetimeDomain::Program && !self.held.contains(&e.id) {
                    if let Some(arena) = self.beside_content(values, fields) {
                        return arena;
                    }
                }
                let (owner, parent, scoped) = match (self.holder_sink(e.id), plan.lifetime_domain) {
                    // What an object takes is rooted in its arena, which is older, whatever the plan says of the scope (#604).
                    (Some(holder), _) => (holder, ArenaTarget::Root, false),
                    (None, LifetimeDomain::Program) => (sink_or_result, ArenaTarget::Root, false),
                    (None, LifetimeDomain::LexicalScope(_)) => (ArenaTarget::Current, ArenaTarget::Current, true),
                };
                ArenaTarget::Fresh(self.open_arena(owner, parent, scoped, span, e.id).0)
            }
        }
    }

    /// A new dynamic arena, rooted in `owner`.
    fn open_arena(&mut self, owner: ArenaTarget, parent: ArenaTarget, scoped: bool, span: Span, node: NodeId) -> Local {
        let dst = self.new_local(self.unit, LocalKind::Hidden(HiddenKind::DynamicArena), None);
        self.stmt(StmtKind::ArenaCreateDynamic { dst, parent, scoped }, span, Some(node));
        self.made_with.extend(self.innermost_pushed().map(|r| (dst, r)));
        self.stmt(StmtKind::RegisterStrongRoot { owner, arena: dst }, span, Some(node));
        self.newest_arena = (!scoped).then_some(dst);
        dst
    }

    /// For a holder or a member of its group (`MemoryPlan::together`): the holder's node and the arena the group is made in,
    /// opened at whichever of them comes first (#630).
    pub(super) fn together_arena(&mut self, node: NodeId, span: Span) -> Res<Option<(NodeId, ArenaTarget)>> {
        if self.neutral() {
            return Ok(None);
        }
        let Some(&holder) = self.mono.memory_plan.together.get(&node) else { return Ok(None) };
        let owner = if self.abi.result_sink { ArenaTarget::ResultSink } else { self.sink.clone() };
        let (arena, root) = match self.opened.get(&holder) {
            Some(opened) => opened.clone(),
            None => {
                let arena = self.open_arena(owner.clone(), ArenaTarget::Root, false, span, node);
                self.opened.insert(holder, (arena, owner.clone()));
                (arena, owner.clone())
            }
        };
        // The holder's own rule for the owner must give the one the first member gave.
        if node == holder && owner != root {
            return Err(BuildError::Internal(format!("the holder of a group at {span:?} is rooted in {owner:?}, its first member in {root:?}")));
        }
        Ok(Some((holder, ArenaTarget::Fresh(arena.0))))
    }

    pub(super) fn object_construct(&mut self, e: &HirExpr, class_name: &str, fields: &[HirExpr]) -> Res<Operand> {
        let span = span_of(e);
        let class = self.mono.hir.classes.iter().find(|c| c.name == class_name).ok_or_else(|| BuildError::Internal(format!("no class `{class_name}`")))?;
        let sink = self.sink.clone();
        let together = self.together_arena(e.id, span)?;
        let arena = match &together {
            Some((_, arena)) => arena.clone(),
            None => self.construct_arena(e, fields, &class.fields),
        };
        self.allocated.insert(e.id, arena.clone());
        self.note_held(fields, &class.fields);
        let ops = self.with_sink(arena.clone(), |b| {
            b.arguments_of(e.id, |b| match together {
                // What a member is built from, and a closure a holder takes, are made as without the group (#630).
                Some((holder, _)) => {
                    let value = |(value, field): (&HirExpr, &HirClassField)| {
                        let own = holder != e.id || b.tcx.is_callable(field.ty);
                        if own { b.with_sink(sink.clone(), |b| b.expr(value)) } else { b.expr(value) }
                    };
                    fields.iter().zip(&class.fields).map(value).collect()
                }
                None => b.exprs(fields),
            })
        })?;
        self.opened.remove(&e.id);
        let dst = self.temp(e.ty);
        let construct = DebugLabel { name: class_name.to_string(), ty: e.ty, span, source: self.function.source, declaration: false, argument: None, owner: None, index: None };
        self.stmt_with(StmtKind::Alloc { dst: Place::local(dst), kind: AllocKind::Object { class: class_name.to_string() }, arena: arena.clone() }, span, Some(e.id), Some(construct));
        for (i, (op, field)) in ops.into_iter().zip(&class.fields).enumerate() {
            let slot = Place { local: dst, proj: vec![Proj::Field(i as u32)] };
            self.store_owned(slot, op, field.ty, &arena, true, span, Some((format!("{class_name}.{}", field.name), field)))?;
        }
        Ok(Operand::Copy(Place::local(dst)))
    }

    pub(super) fn enum_construct(&mut self, e: &HirExpr, enum_name: &str, variant: &str, fields: &[HirExpr]) -> Res<Operand> {
        let span = span_of(e);
        let index = self.variant_index(enum_name, variant)?;
        let decl = self.mono.hir.enums.iter().find(|x| x.name == enum_name).expect("variant_index found it");
        let arena = self.construct_arena(e, fields, &decl.variants[index as usize].fields);
        self.allocated.insert(e.id, arena.clone());
        self.note_held(fields, &decl.variants[index as usize].fields);
        let ops = self.with_sink(arena.clone(), |b| b.arguments_of(e.id, |b| b.exprs(fields)))?;
        let dst = self.temp(e.ty);
        // The label marks a source-level construct: its arena is named for the debug registry.
        let construct = DebugLabel { name: enum_name.to_string(), ty: e.ty, span, source: self.function.source, declaration: false, argument: None, owner: None, index: None };
        self.stmt_with(
            StmtKind::Alloc { dst: Place::local(dst), kind: AllocKind::EnumSlot { enum_name: enum_name.to_string(), variant: index }, arena: arena.clone() },
            span,
            Some(e.id),
            Some(construct),
        );
        for (i, (op, field)) in ops.into_iter().zip(&decl.variants[index as usize].fields).enumerate() {
            if field.ty == self.unit {
                continue;
            }
            let slot = Place { local: dst, proj: vec![Proj::Variant(index), Proj::Field(i as u32)] };
            self.store_owned(slot, op, field.ty, &arena, false, span, Some((format!("{enum_name}.{variant}.{}", field.name), field)))?;
        }
        if self.enum_has_ref(enum_name) {
            self.stmt(StmtKind::RegisterDrop { arena, place: Place::local(dst), glue: DropGlue::Enum(enum_name.to_string()) }, span, Some(e.id));
        }
        Ok(Operand::Copy(Place::local(dst)))
    }

    /// A non-nullable enum instance that holds a `Ref` or a closure, directly or through an enum field: `CopyInto` copies
    /// it when it escapes (#338).
    pub(super) fn holds_ref_enum(&self, ty: TyId) -> bool {
        !self.tcx.is_nullable(ty) && self.enum_holds_ref(ty)
    }

    /// Whether a call result of type `ty` can stay in a loop region because `return` copies it out whole: a closure, a
    /// nullable, or an enum holding a `Ref` or closure (`holds_ref_enum`), with every field copied the same way. A class
    /// object or a plain enum is passed by handle, not copied, so a result holding one keeps the result sink (#338).
    pub(super) fn copies_on_escape(&self, ty: TyId, depth: usize) -> bool {
        if self.tcx.is_callable(ty) {
            return true;
        }
        if !(self.tcx.is_nullable(ty) || self.enum_holds_ref(ty)) {
            return false;
        }
        let Some(name) = crate::mono::enum_instance_name(self.tcx, ty).filter(|_| depth < 8) else { return false };
        let Some(decl) = self.mono.hir.enums.iter().find(|e| e.name == name) else { return false };
        let field_ok = |t: TyId| self.tcx.is_managed_ref(t) || self.tcx.is_callable(t) || !self.moves_handle(t) || self.copies_on_escape(t, depth + 1);
        decl.variants.iter().flat_map(|v| &v.fields).all(|f| field_ok(f.ty))
    }

    fn enum_holds_ref(&self, ty: TyId) -> bool {
        crate::mono::enum_holds_ref(self.tcx, &self.mono.hir.enums, ty)
    }

    pub(super) fn enum_has_ref(&self, enum_name: &str) -> bool {
        self.mono
            .hir
            .enums
            .iter()
            .find(|e| e.name == enum_name)
            .is_some_and(|e| e.variants.iter().any(|v| v.fields.iter().any(|f| self.tcx.is_managed_ref(f.ty))))
    }

    pub(super) fn exprs(&mut self, es: &[HirExpr]) -> Res<Vec<Operand>> {
        es.iter().map(|x| self.expr(x)).collect()
    }

    /// Stores `op` into a field slot of `arena`: `Ref`s are stored through the runtime protocol (and, for
    /// object fields, registered for release), other owned values are copied in.
    /// `field` names the slot for the debug registry (`Class.field`, `Enum.Variant.field`) and its declaration site.
    pub(super) fn store_owned(&mut self, slot: Place, op: Operand, ty: TyId, arena: &ArenaTarget, register: bool, span: Span, field: Option<(String, &HirClassField)>) -> Res<()> {
        let label = field.map(|(name, f)| DebugLabel { name, ty, span: f.span, source: f.source, declaration: true, argument: None, owner: Some(arena.clone()), index: None });
        if self.tcx.is_managed_ref(ty) {
            // Object fields (registered) and enum payloads are fresh memory; assignments overwrite a live handle.
            let fresh = register || slot.proj.iter().any(|p| matches!(p, Proj::Variant(_)));
            self.stmt_with(StmtKind::Ref(RefOp::Store { slot: slot.clone(), owner: arena.clone(), value: op, fresh, adaptive: self.tcx.is_adap_ref(ty) }), span, None, label);
            if register {
                self.stmt(StmtKind::RegisterDrop { arena: arena.clone(), place: slot, glue: DropGlue::RefSlot }, span, None);
            }
            return Ok(());
        }
        let v = self.materialize(op, ty, arena, span)?;
        let v = self.materialize_returned_local(v, ty, arena, span)?;
        self.stmt_with(StmtKind::Assign(slot, Rvalue::Use(v)), span, None, label);
        Ok(())
    }

    pub(super) fn object_field(&mut self, e: &HirExpr, receiver: &HirExpr, field_index: usize, safe: bool) -> Res<Operand> {
        let span = span_of(e);
        if safe {
            if self.tcx.is_nullable(e.ty) && self.is_enum_ty(self.nullable_payload(e.ty)) {
                return Err(BuildError::unsupported(Capability::SafeFieldEnum, span));
            }
            if self.tcx.is_managed_ref(self.tcx.deref_ty(receiver.ty)) {
                return self.safe_ref_field(e, receiver, field_index);
            }
            let flatten = Some(self.class_field_ty(self.nullable_payload(receiver.ty), field_index)?);
            return self.safe_navigate(e, receiver, flatten, |_, mut base| {
                base.proj.push(Proj::Field(field_index as u32));
                Ok(Operand::Copy(base))
            });
        }
        let mut place = self.place_of(receiver)?;
        if self.tcx.is_managed_ref(self.tcx.deref_ty(receiver.ty)) {
            place.proj.push(Proj::Deref);
        }
        place.proj.push(Proj::Field(field_index as u32));
        if self.tcx.is_managed_ref(e.ty) {
            let dst = self.temp(e.ty);
            self.stmt(StmtKind::Ref(RefOp::Clone { dst: Place::local(dst), src: Operand::Copy(place) }), span, Some(e.id));
            return Ok(Operand::Copy(Place::local(dst)));
        }
        Ok(Operand::Copy(place))
    }

    /// `r?.f` on a `Ref`: `None` when the target is gone. Otherwise a managed field gives its handle cloned and rehomed
    /// into the sink (the type is the flat field type, no `Option`); an ordinary field gives `Some(f)`.
    fn safe_ref_field(&mut self, e: &HirExpr, receiver: &HirExpr, field_index: usize) -> Res<Operand> {
        let span = span_of(e);
        let target = self.tcx.managed_ref_inner(self.tcx.deref_ty(receiver.ty)).ok_or_else(|| BuildError::Internal("`?.` Ref without a target".into()))?;
        let r = self.expr(receiver)?;
        let obs = self.temp(self.unit);
        let object = self.new_local(target, LocalKind::Val, None);
        let absent = self.temp(self.bool_ty);
        self.stmt(StmtKind::Observe { obs, object, absent, value: super::refs::as_copy(&r) }, span, Some(e.id));
        // A borrowed `&Ref` (a `Vec` element view) is not ours to release.
        if !self.tcx.is_ref(receiver.ty) {
            self.stmt(StmtKind::Ref(RefOp::Drop(r)), span, Some(e.id));
        }
        let result = self.temp(e.ty);
        let (some_b, none_b, end) = (self.new_block(), self.new_block(), self.new_block());
        self.terminate(TermKind::Switch { value: Operand::Copy(Place::local(absent)), cases: vec![(1, none_b)], otherwise: some_b }, span, Some(e.id));
        self.cur = some_b;
        let field = Place { local: object, proj: vec![Proj::Deref, Proj::Field(field_index as u32)] };
        // Whether the field is a handle is a property of its declared type after monomorphization (`T = Ref<U>` makes a
        // generic field one); the type of `r?.f` only decides how the result is represented: the flat handle, or `Some(handle)`.
        let actual = self.class_field_ty(target, field_index)?;
        let wrapped = if self.tcx.is_managed_ref(actual) {
            // Clone, then rehome into the sink before the pin drops: the target arena may die with the observation.
            let dst = self.temp(actual);
            self.stmt(StmtKind::Ref(RefOp::Clone { dst: Place::local(dst), src: Operand::Copy(field) }), span, Some(e.id));
            if self.tcx.is_managed_ref(e.ty) {
                self.materialize(Operand::Move(Place::local(dst)), e.ty, &self.sink.clone(), span)?
            } else {
                self.make_some(e.ty, Operand::Move(Place::local(dst)), actual, span)?
            }
        } else {
            let field_ty = self.nullable_payload(e.ty);
            self.some_or_flatten(e.ty, Operand::Copy(field), field_ty, Some(actual), span)?
        };
        self.stmt(StmtKind::ObservationRelease(obs), span, Some(e.id));
        self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(wrapped)), span, Some(e.id));
        self.goto(end, span);
        self.cur = none_b;
        let none = self.make_none(e.ty, span)?;
        self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(none)), span, Some(e.id));
        self.goto(end, span);
        self.cur = end;
        Ok(Operand::Copy(Place::local(result)))
    }

    fn is_enum_ty(&self, ty: TyId) -> bool {
        self.tcx.enum_args(ty).is_some()
    }

    /// Declared type of field `index` of the class instance `ty`; a miss would wrap a nullable field in a second `Some`.
    fn class_field_ty(&self, ty: TyId, index: usize) -> Res<TyId> {
        let field = crate::mono::class_instance_name(self.tcx, ty)
            .and_then(|name| self.mono.hir.classes.iter().find(|c| c.name == name))
            .and_then(|class| class.fields.get(index));
        field.map(|f| f.ty).ok_or_else(|| BuildError::Internal(format!("no field {index} on the class of a safe field access")))
    }

    /// `Some(value)`, or `value` copied into the sink when its own type `actual` is already nullable.
    fn some_or_flatten(&mut self, ty: TyId, value: Operand, inner_ty: TyId, actual: Option<TyId>, span: Span) -> Res<Operand> {
        match actual.filter(|t| self.tcx.is_nullable(*t)) {
            Some(t) => {
                let arena = self.sink.clone();
                self.materialize(value, t, &arena, span)
            }
            None => self.make_some(ty, value, inner_ty, span),
        }
    }

    /// `recv?.f`: `None` when `recv` is `None`, otherwise `Some(project(recv.some))`.
    /// `flatten` is the type of the projected value when it is already nullable: `a?.f` over `f: T?` is `T?`, not `T??`,
    /// so the value is copied as is instead of wrapped in `Some`.
    pub(super) fn safe_navigate(&mut self, e: &HirExpr, receiver: &HirExpr, flatten: Option<TyId>, project: impl FnOnce(&mut Self, Place) -> Res<Operand>) -> Res<Operand> {
        let span = span_of(e);
        let place = self.place_of(receiver)?;
        let payload_ty = self.nullable_payload(receiver.ty);
        let inner = self.temp(payload_ty);
        let (some_b, none_b, end) = (self.new_block(), self.new_block(), self.new_block());
        let result = self.temp(e.ty);
        self.nullable_match(&place, inner, some_b, none_b, span, e);
        self.cur = some_b;
        let value = project(self, Place::local(inner))?;
        let inner_ty = self.nullable_payload(e.ty);
        let wrapped = self.some_or_flatten(e.ty, value, inner_ty, flatten, span)?;
        self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(wrapped)), span, Some(e.id));
        self.goto(end, span);
        self.cur = none_b;
        let none = self.make_none(e.ty, span)?;
        self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(none)), span, Some(e.id));
        self.goto(end, span);
        self.cur = end;
        Ok(Operand::Copy(Place::local(result)))
    }

    /// `Match` of a nullable into its `Some` (binding `inner`, if there is one, to the payload) and `None` arms.
    fn nullable_match(&mut self, place: &Place, inner: impl Into<Option<Local>>, some_b: BlockId, none_b: BlockId, span: Span, e: &HirExpr) {
        let mut payload = place.clone();
        payload.proj.push(Proj::Some);
        let inner = inner.into();
        let pat = if inner.is_some() { MirPat::Bind } else { MirPat::Wildcard };
        let arms = vec![
            MirArm { pat: MirPat::Some(Box::new(pat)), bindings: inner.map(|l| (l, payload)).into_iter().collect(), target: some_b },
            MirArm { pat: MirPat::None, bindings: Vec::new(), target: none_b },
        ];
        self.terminate(TermKind::Match { scrutinee: place.clone(), arms }, span, Some(e.id));
    }

    /// Branches on `place: Option<ty>` and reads the payload in `some_b`, where lowering goes on. A `Match` binds bits and takes no
    /// lease, so a reference is cloned out of its slot (#552). Such an `Option` is a plain enum, matched and laid out as `when` does.
    #[allow(clippy::too_many_arguments)]
    fn some_payload(&mut self, place: &Place, option: TyId, ty: TyId, some_b: BlockId, none_b: BlockId, span: Span, e: &HirExpr) -> Res<Operand> {
        if !self.tcx.is_managed_ref(ty) {
            let value = self.temp(ty);
            self.nullable_match(place, value, some_b, none_b, span, e);
            self.cur = some_b;
            return Ok(Operand::Copy(Place::local(value)));
        }
        let name = self.enum_name(option, span)?;
        let (some, none) = (self.variant_index(&name, "Some")?, self.variant_index(&name, "None")?);
        let arms = vec![
            MirArm { pat: MirPat::Variant { enum_name: name.clone(), index: some, fields: vec![MirPat::Wildcard] }, bindings: Vec::new(), target: some_b },
            MirArm { pat: MirPat::Variant { enum_name: name, index: none, fields: Vec::new() }, bindings: Vec::new(), target: none_b },
        ];
        self.terminate(TermKind::Match { scrutinee: place.clone(), arms }, span, Some(e.id));
        self.cur = some_b;
        let mut slot = place.clone();
        slot.proj.extend([Proj::Variant(some), Proj::Field(0)]);
        let lease = self.temp(ty);
        self.stmt(StmtKind::Ref(RefOp::Clone { dst: Place::local(lease), src: Operand::Copy(slot) }), span, Some(e.id));
        Ok(Operand::Move(Place::local(lease)))
    }

    /// `x!!`
    pub(super) fn not_null_assert(&mut self, e: &HirExpr, inner: &HirExpr) -> Res<Operand> {
        let span = span_of(e);
        let place = self.place_of(inner)?;
        if self.tcx.is_managed_ref(inner.ty) {
            return Err(BuildError::unlowered("`!!` on a `Ref`", span));
        }
        let (some_b, none_b) = (self.new_block(), self.new_block());
        let value = self.some_payload(&place, inner.ty, e.ty, some_b, none_b, span, e)?;
        self.cur = none_b;
        self.terminate(TermKind::Abort(AbortReason::NullUnwrap), span, Some(e.id));
        self.cur = some_b;
        Ok(value)
    }

    /// `a ?: b`: `b` only runs when `a` is `None`.
    pub(super) fn elvis(&mut self, e: &HirExpr, lhs: &HirExpr, rhs: &HirExpr) -> Res<Operand> {
        let span = span_of(e);
        let result = self.temp(e.ty);
        let (some_b, none_b, end) = (self.new_block(), self.new_block(), self.new_block());
        if self.tcx.is_managed_ref(lhs.ty) {
            let made = self.before_choice(&self.sink);
            let l = self.with_sink(made, |b| b.expr(lhs))?;
            let is_none = self.temp(self.bool_ty);
            self.stmt(StmtKind::Ref(RefOp::IsNone { dst: Place::local(is_none), value: super::refs::as_copy(&l) }), span, Some(e.id));
            self.terminate(TermKind::Switch { value: Operand::Copy(Place::local(is_none)), cases: vec![(1, none_b)], otherwise: some_b }, span, Some(e.id));
            // The None path owns `l` too (an expired Weak still pins arena metadata): release it before the fallback.
            self.cur = none_b;
            self.stmt(StmtKind::Ref(RefOp::Drop(l.clone())), span, Some(e.id));
            self.cur = some_b;
            let l = self.settle(lhs, l)?;
            self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(l)), span, Some(e.id));
        } else {
            let place = self.place_of(lhs)?;
            let value = self.some_payload(&place, lhs.ty, e.ty, some_b, none_b, span, e)?;
            // The choice is made, so the leaf of the whole `?:` says where the value goes.
            let value = self.settle_read(e, Some(lhs), value)?;
            self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(value)), span, Some(e.id));
        }
        self.goto(end, span);
        self.cur = none_b;
        let r = self.expr(rhs)?;
        let r = self.settle(rhs, r)?;
        self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(r)), span, Some(e.id));
        self.goto(end, span);
        self.cur = end;
        Ok(Operand::Copy(Place::local(result)))
    }

    /// `==` / `!=` where a side is a `Ref`, text or nullable.
    pub(super) fn equality(&mut self, e: &HirExpr, is_ne: bool, lhs: &HirExpr, rhs: &HirExpr) -> Res<Operand> {
        let span = span_of(e);
        let t = self.tcx;
        let result = self.temp(self.bool_ty);
        if t.is_managed_ref(lhs.ty) || t.is_managed_ref(rhs.ty) {
            let (l, r) = (self.expr(lhs)?, self.expr(rhs)?);
            self.stmt(StmtKind::Ref(RefOp::Eq { dst: Place::local(result), lhs: l, rhs: r }), span, Some(e.id));
        } else if t.is_nullable(lhs.ty) || t.is_nullable(rhs.ty) || matches!(lhs.kind, HirExprKind::None) || matches!(rhs.kind, HirExprKind::None) {
            let (lp, rp) = (self.place_of(lhs)?, self.place_of(rhs)?);
            // A `None` literal is typed like its peer but has no payload: it only equals a `None`.
            let is_none_literal = |x: &HirExpr| match &x.kind {
                HirExprKind::None => true,
                HirExprKind::EnumConstruct { variant, fields, .. } => variant == "None" && fields.is_empty(),
                _ => false,
            };
            let has_payload = |x: &HirExpr| t.is_nullable(x.ty) && !is_none_literal(x);
            self.nullable_eq(result, (&lp, has_payload(lhs)), (&rp, has_payload(rhs)), lhs.ty, span, e)?;
        } else {
            let (l, r) = (self.expr(lhs)?, self.expr(rhs)?);
            self.stmt(StmtKind::Intrinsic { dst: Some(Place::local(result)), op: IntrinsicOp::StringEq, args: vec![l, r], arena: None }, span, Some(e.id));
        }
        if is_ne {
            return Ok(self.assign_temp(e, Rvalue::Unary(MirUnOp::Not, Operand::Copy(Place::local(result)))));
        }
        Ok(Operand::Copy(Place::local(result)))
    }

    /// Equal when both are `None`, or both `Some` with equal payloads.
    #[allow(clippy::too_many_arguments)]
    fn nullable_eq(&mut self, result: Local, (l, l_is_nullable): (&Place, bool), (r, r_is_nullable): (&Place, bool), lt: TyId, span: Span, e: &HirExpr) -> Res<()> {
        let set = |b: &mut Self, v: bool| b.stmt(StmtKind::Assign(Place::local(result), Rvalue::Use(Operand::Const(Const::Bool(v)))), span, Some(e.id));
        let end = self.new_block();
        let (l_some, l_none) = (self.new_block(), self.new_block());
        // Bound by `Match`; `payload_eq` gives them the payload type once it is known.
        let (lx, rx) = (self.temp(self.unit), self.temp(self.unit));
        match (l_is_nullable, r_is_nullable) {
            (true, true) => {
                self.nullable_match(l, lx, l_some, l_none, span, e);
                self.cur = l_none;
                let (n_some, n_none) = (self.new_block(), self.new_block());
                self.nullable_match(r, rx, n_some, n_none, span, e);
                self.cur = n_some;
                set(self, false);
                self.goto(end, span);
                self.cur = n_none;
                set(self, true);
                self.goto(end, span);
                self.cur = l_some;
                let (s_some, s_none) = (self.new_block(), self.new_block());
                self.nullable_match(r, rx, s_some, s_none, span, e);
                self.cur = s_none;
                set(self, false);
                self.goto(end, span);
                self.cur = s_some;
                let payload = self.nullable_payload(lt);
                self.payload_eq(result, lx, rx, payload, span, e)?;
                self.goto(end, span);
            }
            (true, false) | (false, true) => {
                let nullable = if l_is_nullable { l } else { r };
                // The payload is bound but never read; give the binding its real type (a `unit` payload binds no local).
                let payload = self.nullable_payload(lt);
                if self.is_unit(payload) {
                    return Err(BuildError::unsupported(Capability::UnitPayloadBind, span));
                }
                self.locals[lx.0 as usize].ty = payload;
                // An `FnOnce` is not even bound: that would take it out of the optional (#555).
                let bound = (!self.tcx.is_fnonce(payload)).then_some(lx);
                self.nullable_match(nullable, bound, l_some, l_none, span, e);
                self.cur = l_some;
                set(self, false);
                self.goto(end, span);
                self.cur = l_none;
                set(self, true);
                self.goto(end, span);
            }
            // `None == None`
            (false, false) => set(self, true),
        }
        self.cur = end;
        Ok(())
    }

    fn payload_eq(&mut self, result: Local, l: Local, r: Local, payload: TyId, span: Span, e: &HirExpr) -> Res<()> {
        // Only text and scalar payloads compare: an object has no `==` lowering, and a `unit` payload binds no local.
        let t = self.tcx;
        if self.is_unit(payload) {
            return Err(BuildError::unsupported(Capability::UnitPayloadBind, span));
        }
        if !t.is_text(payload) && !matches!(t.data(t.ref_inner(payload).unwrap_or(payload)), crate::ty::TyData::Prim(_)) {
            return Err(BuildError::unsupported(Capability::ObjectEquality, span));
        }
        // `l`/`r` were bound with a placeholder type; retype them to the payload.
        self.locals[l.0 as usize].ty = payload;
        self.locals[r.0 as usize].ty = payload;
        let (lo, ro) = (Operand::Copy(Place::local(l)), Operand::Copy(Place::local(r)));
        if self.tcx.is_text(payload) {
            self.stmt(StmtKind::Intrinsic { dst: Some(Place::local(result)), op: IntrinsicOp::StringEq, args: vec![lo, ro], arena: None }, span, Some(e.id));
        } else {
            self.stmt(StmtKind::Assign(Place::local(result), Rvalue::Binary(BinOp::Eq, lo, ro)), span, Some(e.id));
        }
        Ok(())
    }

    // --- `when` ---

    pub(super) fn match_expr(&mut self, e: &HirExpr, scrutinee: &HirExpr, arms: &[HirArm]) -> Res<Operand> {
        let span = span_of(e);
        if self.tcx.is_managed_ref(self.tcx.deref_ty(scrutinee.ty)) {
            return Err(BuildError::unsupported(Capability::MatchRef, span));
        }
        self.note_leaves(e);
        let place = self.place_of(scrutinee)?;
        let result = (!self.is_unit(e.ty)).then(|| self.temp(e.ty));
        let merge = self.new_block();
        let mut lowered = Vec::new();
        for arm in arms {
            let mut bound = Vec::new();
            let pat = self.lower_pat(&arm.pat, place.clone(), &mut bound)?;
            lowered.push((pat, bound, self.new_block()));
        }
        let mir_arms = lowered
            .iter()
            .map(|(pat, bound, target)| MirArm {
                pat: pat.clone(),
                bindings: bound.iter().filter(|b| !self.tcx.is_managed_ref(b.ty)).map(|b| (b.local, b.place.clone())).collect(),
                target: *target,
            })
            .collect();
        self.terminate(TermKind::Match { scrutinee: place, arms: mir_arms }, span, Some(e.id));
        let sink = result.map(|r| self.locals[r.0 as usize].ty).filter(|&ty| self.owning(ty)).map(|_| self.outer_sink());
        let matched_in = self.innermost_pushed();
        for (arm, (_, bound, target)) in arms.iter().zip(lowered) {
            self.cur = target;
            let force = pat_binds_owned_ref(self.tcx, &arm.pat);
            let (peeled, _, _) = self.enter_region(RegionSite::MatchArm, &arm.body, force, None, span)?;
            for b in &bound {
                if self.tcx.is_managed_ref(b.ty) {
                    self.stmt(StmtKind::Ref(RefOp::Clone { dst: Place::local(b.local), src: Operand::Copy(b.place.clone()) }), span, None);
                    self.register_ref_local(b.local, b.ty, span);
                }
                self.note_payload(b.local, scrutinee, matched_in);
                self.declare(&b.name, b.local);
            }
            match &sink {
                Some(s) => self.with_sink(s.clone(), |b| b.block_value(peeled, result))?,
                None => self.block_value(peeled, result)?,
            }
            self.exit_region(span)?;
            self.goto(merge, span);
        }
        self.cur = merge;
        Ok(result.map_or(Operand::Const(Const::Unit), |r| Operand::Copy(Place::local(r))))
    }

    fn lower_pat(&mut self, pat: &HirPat, place: Place, bound: &mut Vec<Bound>) -> Res<MirPat> {
        match &pat.kind {
            HirPatKind::Wildcard => Ok(MirPat::Wildcard),
            HirPatKind::Lit(l) => Ok(MirPat::Lit(l.clone())),
            HirPatKind::Bind { name, binding_ty } => {
                // A bound `unit` payload declares no local (RFC 3.2.1).
                // As `bind_pat` does: a payload of `unit` (or a borrow of it) declares no local.
                if self.tcx.deref_ty(*binding_ty) == self.unit {
                    self.unit_binds.insert(name.name.clone());
                } else {
                    let local = self.new_local(*binding_ty, LocalKind::Val, Some(name.name.clone()));
                    bound.push(Bound { name: name.name.clone(), local, place, ty: *binding_ty });
                }
                Ok(MirPat::Bind)
            }
            HirPatKind::Variant { enum_name, index, fields, .. } => {
                let mut subs = Vec::with_capacity(fields.len());
                for (i, f) in fields.iter().enumerate() {
                    let mut p = place.clone();
                    p.proj.push(Proj::Variant(*index as u32));
                    p.proj.push(Proj::Field(i as u32));
                    subs.push(self.lower_pat(f, p, bound)?);
                }
                Ok(MirPat::Variant { enum_name: enum_name.clone(), index: *index as u32, fields: subs })
            }
            HirPatKind::Some(_) | HirPatKind::None => Err(BuildError::unsupported(Capability::PatPresence, pat.span)),
        }
    }
}
