use crate::ast::{AssignTarget, BindingKind, Expr};
use crate::hir::{HirAssignTarget, HirStmt};
use crate::span::{AstId, Span};
use crate::ty::TyId;

use super::super::env::Env;
use super::super::expr;

pub(super) fn check(target: &AssignTarget, value: &Expr, return_ty: TyId, env: &mut Env<'_>) -> HirStmt {
    match target {
        AssignTarget::Name { name, name_span, id } => {
            if name == "this" {
                env.error("cannot assign to `this`", Some(*name_span));
                return HirStmt::Expr(expr::synthesize(value, return_ty, env).hir);
            }
            if env.resolve_bare_field(name, *id).is_some() {
                let this = Expr::Ident {
                    name: "this".to_string(),
                    span: *name_span,
                    id: *id,
                };
                return check_receiver_field(&this, name, *name_span, *id, value, return_ty, env);
            }
            let bound = assign_binding(env, name, *name_span, *id, false);
            // `outer = promote inner` / `outer = move inner` on the Bork `Vec`: `outer` takes a copy of `inner` in its own
            // arena (the prelude method allocates through `arenaOf(this)`); the source is moved by sema, as for any class.
            if let (Expr::Promote { name: src, span, .. } | Expr::Move { name: src, span, .. }, true) =
                (value, bound.is_some_and(|ty| expr::array::is_vec_class(ty, env)))
            {
                let target = Expr::Ident { name: name.clone(), span: *name_span, id: *id };
                let method = Expr::Field { receiver: Box::new(target), name: "assignFrom".to_string(), safe: false, span: *span, id: AstId::DUMMY };
                let source = Expr::Unary { op: crate::ast::UnaryOp::Borrow { rw: false }, expr: Box::new(Expr::Ident { name: src.clone(), span: *span, id: AstId::DUMMY }), span: *span };
                let call = Expr::call(method, Vec::new(), vec![source], None, *span);
                return HirStmt::Expr(expr::synthesize(&call, return_ty, env).hir);
            }
            let value = expr::dispatch(value, bound, return_ty, env);
            if let Some(bound) = bound {
                env.mismatch(&format!("assignment to `{name}`"), value.ty, bound, Some(*name_span));
            }
            env.reject_stored_view_closure(&value, &format!("`{name}`"), Some(*name_span));
            HirStmt::Assign {
                target: HirAssignTarget::Name { name: name.clone() },
                value: value.hir,
            }
        }
        AssignTarget::Index {
            name,
            name_span,
            id,
            index,
            ..
        } => check_index_assign(name, *name_span, *id, index, value, return_ty, env),
        AssignTarget::Field {
            receiver,
            name,
            span,
            id,
        } => check_receiver_field(receiver, name, *span, *id, value, return_ty, env),
    }
}

fn check_index_assign(
    name: &str,
    name_span: Span,
    id: AstId,
    index: &Expr,
    value: &Expr,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> HirStmt {
    let bound = assign_binding(env, name, name_span, id, true);
    if bound.is_some_and(|ty| expr::array::is_vec_class(ty, env)) {
        // `v[i] = x` on the Bork `Vec` is `v.set(i, x)`.
        let receiver = Expr::Ident { name: name.to_string(), span: name_span, id };
        let set = Expr::Field { receiver: Box::new(receiver), name: "set".to_string(), safe: false, span: name_span, id: AstId::DUMMY };
        let call = Expr::call(set, Vec::new(), vec![index.clone(), value.clone()], None, name_span);
        return HirStmt::Expr(expr::synthesize(&call, return_ty, env).hir);
    }
    let elem = bound.and_then(|ty| env.tcx.array_elem(ty).or_else(|| env.tcx.vec_elem(ty)));
    if bound.is_some_and(|ty| {
        !env.tcx.is_unknown(ty) && env.tcx.array_elem(ty).is_none() && env.tcx.vec_elem(ty).is_none()
    }) {
        env.error(
            format!("cannot index-assign `{name}`: expected an array"),
            Some(name_span),
        );
    }
    let i32_ty = env.tcx.i32();
    let index = expr::check(index, i32_ty, return_ty, env);
    env.mismatch("array index", index.ty, i32_ty, index.span.or(Some(name_span)));
    let value = expr::dispatch(value, elem, return_ty, env);
    env.reject_stored_view_closure(&value, "an array element", Some(name_span));
    if let Some(elem) = elem {
        env.mismatch(&format!("assignment to `{name}` element"), value.ty, elem, Some(name_span));
    }
    HirStmt::Assign {
        target: HirAssignTarget::Index {
            name: name.to_string(),
            index: index.hir,
        },
        value: value.hir,
    }
}

fn check_receiver_field(
    receiver: &Expr,
    field: &str,
    field_span: Span,
    field_id: AstId,
    value: &Expr,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> HirStmt {
    let receiver = expr::synthesize(receiver, return_ty, env);
    if env.tcx.is_managed_ref(receiver.ty) {
        env.error(
            format!("`{}` must be unwrapped before assigning one of its fields", env.show(receiver.ty)),
            Some(field_span),
        );
        let value = expr::synthesize(value, return_ty, env);
        return HirStmt::Expr(value.hir);
    }
    let resolved = env.tcx.record_def(receiver.ty).and_then(|class| {
        env.class(class).and_then(|class| {
            class
                .fields
                .iter()
                .enumerate()
                .find(|(_, info)| info.name == field)
                .map(|(field_index, info)| (field_index, info.ty))
        })
    });
    if let (Some(class), true) = (env.tcx.record_def(receiver.ty), resolved.is_some()) {
        env.reject_opaque(class, || format!("field `{field}`"), field_span);
    }
    let resolved = resolved.map(|(index, ty)| (index, env.member_ty(receiver.ty, ty)));
    let Some((field_index, field_ty)) = resolved else {
        if !env.tcx.is_unknown(receiver.ty) {
            env.error(
                format!("unknown writable field `{field}` on type {}", env.show(receiver.ty)),
                Some(field_span),
            );
        }
        let value = expr::synthesize(value, return_ty, env);
        return HirStmt::Expr(value.hir);
    };
    env.node_tys.insert(field_id.numbered(), field_ty);
    let value = expr::check(value, field_ty, return_ty, env);
    env.mismatch(&format!("assignment to field `{field}`"), value.ty, field_ty, Some(field_span));
    env.reject_stored_view_closure(&value, "a field", Some(field_span));
    HirStmt::Assign {
        target: HirAssignTarget::Field {
            receiver: receiver.hir,
            field: field.to_string(),
            field_index,
        },
        value: value.hir,
    }
}

fn assign_binding(
    env: &mut Env<'_>,
    name: &str,
    span: Span,
    id: AstId,
    index_assign: bool,
) -> Option<TyId> {
    let binding = env.binding(name).cloned();
    if binding.is_none() && env.constants.contains_key(name) && env.implicit_field(name).is_none() {
        env.error(format!("cannot assign to constant `{name}`"), Some(span));
        return None;
    }
    if binding.is_none() {
        let field = index_assign
            && env
                .reject_bare_field(name, span, id, &format!("cannot index-assign field `{name}` through `this`"))
                .is_some();
        if !field {
            env.error(format!("unknown binding `{name}`"), Some(span));
        }
    }
    if let Some(b) = binding.as_ref() {
        if b.kind == BindingKind::Val {
            if env.tcx.is_ref(b.ty) {
                if index_assign {
                    let indexable = env.tcx.ref_inner(b.ty).is_some_and(|inner| env.tcx.is_array(inner) || env.tcx.is_vec(inner) || expr::array::is_vec_class(inner, env));
                    let message = match () {
                        _ if !b.explicit_ref => Some(format!("cannot index-assign through inferred view `{name}`")),
                        _ if !indexable => Some(format!("cannot index-assign through borrow `{name}`")),
                        _ if !env.tcx.is_rw_ref(b.ty) => Some(format!(
                            "cannot index-assign through the read-only borrow `{name}`; take it as `&rw` (RFC 0003)"
                        )),
                        _ => None,
                    };
                    if let Some(message) = message {
                        env.error(message, Some(span));
                    }
                } else {
                    env.error(
                        format!("cannot assign to borrow binding `{name}`"),
                        Some(span),
                    );
                }
            } else {
                env.error(
                    format!("cannot assign to immutable `val` binding `{name}`"),
                    Some(span),
                );
            }
        }
    }
    binding.map(|b| b.ty)
}
