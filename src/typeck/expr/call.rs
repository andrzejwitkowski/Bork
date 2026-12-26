use crate::ast::UnaryOp;
use crate::ast::{BindingKind, Closure, Expr, Type};
use crate::builtins::Builtin;
use crate::hir::{HirCapture, HirExpr, HirExprKind, HirParam, Prim, UseKind};
use crate::span::Span;
use crate::infer::VarKind;
use crate::ty::{FnSig, TyCtx, TyId};

use super::super::env::{Checked, Env, PendingCall, PendingParam};
use super::{dispatch, synthesize};
use super::control::check_value_block_in_current_scope;
use super::object::check_construct;

/// What a call calls. The scope or the construct that makes the call decides it, once: `check_call` for a name the program wrote, the caller of
/// `finish_call` for a method, an operator or a factory. It is handed on from there, and no later step asks the name or a type again (RFC 0002, INV-12).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CallTarget {
    /// The value of a local binding, whatever else has its name.
    Local,
    /// The function, method or builtin of that name.
    Direct,
}

impl CallTarget {
    /// The builtin that is called: only a direct call can be one.
    fn builtin(self, name: &str) -> Option<Builtin> {
        (self == CallTarget::Direct).then(|| crate::builtins::resolve(name)).flatten()
    }
}

/// The signature of a value of type `ty` that can be called: a function or closure type, or a
/// type parameter bounded by `Fn*`.
pub(in crate::typeck) fn callable_sig(ty: TyId, env: &Env<'_>) -> Option<(Vec<TyId>, TyId)> {
    env.tcx.func_sig(ty).or_else(|| {
        env.param_env.iter().find_map(|p| {
            let callable = p.self_ty == ty && env.tcx.is_fn_trait(p.trait_ref.trait_id);
            callable.then(|| p.trait_ref.args.first().and_then(|&a| env.tcx.func_sig(a))).flatten()
        })
    })
}

/// A fresh variable per type parameter `names` of `callee`; reported if nothing fixes it.
pub(super) fn fresh_params(names: &[String], callee: &str, span: Span, env: &mut Env<'_>) -> Vec<TyId> {
    names
        .iter()
        .map(|param| {
            let var = env.infcx.new_var(env.tcx, VarKind::General);
            env.pending.push(PendingParam { var, span, callee: callee.to_string(), param: param.clone() });
            var
        })
        .collect()
}

/// The signature of a call to `sig`: its type parameters replaced by the explicit `type_args`, or
/// by fresh variables that the arguments and the expected type fix. `None` when `type_args` are
/// unusable (already reported).
fn instantiate(
    name: &str,
    span: Span,
    sig: &FnSig<TyId>,
    type_args: &[Type],
    env: &mut Env<'_>,
) -> Option<(Vec<TyId>, TyId)> {
    if sig.generics.is_empty() {
        return Some((sig.params.clone(), sig.ret));
    }
    let args: Vec<TyId> = if type_args.is_empty() {
        fresh_params(&sig.generic_names, name, span, env)
    } else if type_args.len() != sig.generics.len() {
        let want = sig.generics.len();
        let plural = if want == 1 { "" } else { "s" };
        env.error(
            format!("`{name}` expects {want} type argument{plural}, got {}", type_args.len()),
            Some(span),
        );
        return None;
    } else {
        let lowered: Vec<TyId> = type_args.iter().map(|ty| env.lower(ty, Some(span))).collect();
        if let Some(arg) = env.tcx.first_borrow_arg(&lowered) {
            env.error(env.tcx.borrow_type_arg_message(arg, name), Some(span));
            return None;
        }
        lowered
    };
    subst_sig(name, span, sig, &args, env)
}

/// `sig` with its type parameters replaced by `args`; `None` (reported) when that makes `T??`.
pub(super) fn subst_sig(
    name: &str,
    span: Span,
    sig: &FnSig<TyId>,
    args: &[TyId],
    env: &mut Env<'_>,
) -> Option<(Vec<TyId>, TyId)> {
    let params: Result<Vec<_>, _> = sig.params.iter().map(|&ty| crate::ty::subst(env.tcx, ty, args)).collect();
    match (params, crate::ty::subst(env.tcx, sig.ret, args)) {
        (Ok(params), Ok(ret)) => {
            super::super::solve::register(env, &sig.predicates, args, span, name);
            let params = params.into_iter().map(|p| super::super::solve::normalize(env, p, Some(span))).collect();
            let ret = super::super::solve::normalize(env, ret, Some(span));
            super::super::solve::register_projections(env, &sig.proj_predicates, args, span);
            Some((params, ret))
        }
        _ => {
            env.error(format!("type arguments of `{name}` would make a nullable of a nullable"), Some(span));
            None
        }
    }
}

fn callee_ast_id(callee: &Expr) -> Option<crate::span::AstId> {
    match callee {
        Expr::Ident { id, .. } | Expr::Field { id, .. } if *id != crate::span::AstId::DUMMY => Some(*id),
        _ => None,
    }
}

pub(super) fn check_call(
    callee: &Expr,
    type_args: &[Type],
    args: &[Expr],
    expected: Option<TyId>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> Checked {
    let before_errs = env.diagnostics.len();
    let checked = check_call_inner(callee, type_args, args, expected, return_ty, env);
    if let Some(id) = callee_ast_id(callee) {
        if !env.pending_calls.contains_key(&id) {
            let entry = if env.diagnostics.len() > before_errs && env.tcx.is_unknown(checked.ty) {
                PendingCall::Poisoned
            } else {
                PendingCall::Direct
            };
            env.record_call(id, entry);
        }
    }
    checked
}

fn check_call_inner(
    callee: &Expr,
    type_args: &[Type],
    args: &[Expr],
    expected: Option<TyId>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> Checked {
    // A name is a local or a parameter first, then a method or a field of the class, then what the top level has (docs/language.md).
    if let Expr::Ident { name, span, id } = callee {
        let site = CallSite { span: *span, args, return_ty };
        if let Some(ty) = env.binding(name).map(|binding| binding.ty) {
            return check_local_call(name, *id, ty, type_args, site, env);
        }
        let method = env.implicit_method(name).is_some();
        if method || env.implicit_field(name).is_some() {
            if !type_args.is_empty() {
                reject_type_args(name, *span, env);
            }
            let this = Expr::Ident { name: "this".to_string(), span: *span, id: *id };
            return if method { super::method::check_method_call(&this, name, false, *id, site, env) } else { super::method::check_bare_field_call(&this, name, *id, site, env) };
        }
    }
    // `Vec::<T>()` / `Vec::<T>(capacity)` (the Bork `Vec`): the factory function builds it.
    if let (Expr::Ident { name, span, .. }, [_]) = (callee, type_args) {
        if env.defs.lookup_class(name).is_some_and(|c| env.defs.is_vec_def(c)) {
            let seg = env.defs.lookup_class(name) == env.defs.segvec_class();
            if args.len() > 1 {
                env.error(format!("`{name}` takes at most one argument, the capacity"), Some(*span));
                return super::method::poisoned(args, *span, return_ty, env);
            }
            // Lower the whole `Vec<T>` so the element rule is enforced in one place.
            let whole = env.lower(&Type::Named { name: name.clone(), args: type_args.to_vec(), nullable: false }, Some(*span));
            if env.tcx.is_error(whole) {
                return super::method::poisoned(args, *span, return_ty, env);
            }
            let factory = match (seg, args.is_empty()) {
                (false, true) => "vecNew",
                (false, false) => "vecWithCapacity",
                (true, true) => "segVecNew",
                (true, false) => "segVecWithCapacity",
            };
            return check_function_call(factory, type_args, CallSite { span: *span, args, return_ty }, expected, env);
        }
    }
    // Before the type-argument check below: `bufAlloc::<T>(..)` is generic though it has no `FunSig`.
    if let Expr::Ident { name, span, .. } = callee {
        if crate::builtins::is_buf_primitive(name) {
            return check_buf_primitive(name, type_args, CallSite { span: *span, args, return_ty }, env);
        }
    }
    let is_variant = matches!(callee, Expr::Field { receiver, safe, .. } if super::object::variant_path(receiver, *safe, env).is_some());
    if !type_args.is_empty() && !is_generic_fn(callee, env) && !is_variant {
        match callee {
            Expr::Ident { name, span, .. } if env.class_named(name).is_some_and(|c| !c.generics.is_empty()) => {
                env.error(
                    format!("explicit type arguments on the constructor `{name}` are not supported yet; annotate the binding instead"),
                    Some(*span),
                );
            }
            Expr::Ident { name, span, .. } => reject_type_args(name, *span, env),
            _ => env.error("only generic functions take explicit type arguments", None),
        }
    }
    if let Expr::Field { receiver, name, safe, span, .. } = callee {
        if let Some(e) = super::object::variant_path(receiver, *safe, env) {
            if !type_args.is_empty() {
                env.error("explicit type arguments on enum variants are not supported yet; annotate the binding instead", Some(*span));
            }
            let site = CallSite { span: *span, args, return_ty };
            return super::object::check_variant(e, name, site, expected, env);
        }
    }
    if let Expr::Field {
        receiver,
        name,
        safe,
        span,
        id,
    } = callee
    {
        let site = CallSite { span: *span, args, return_ty };
        return super::method::check_method_call(receiver, name, *safe, *id, site, env);
    }
    if let Expr::Ident { name, span, .. } = callee {
        if let Some(class) = env.class_named(name).cloned() {
            return check_construct(class, *span, args, expected, return_ty, env);
        }
    }
    if let Expr::Ident { name, span, .. } = callee {
        if crate::builtins::is_ref_count(name) {
            return check_ref_count(name, CallSite { span: *span, args, return_ty }, env);
        }
    }
    if let Expr::Ident { name, span, .. } = callee {
        if crate::builtins::resolve(name) == Some(crate::builtins::Builtin::StringFromUtf8) {
            return check_string_from_utf8(name, CallSite { span: *span, args, return_ty }, env);
        }
    }
    let Expr::Ident { name, span, .. } = callee else {
        env.error("only named functions can be called", None);
        let span = synthesize(callee, return_ty, env).span.unwrap_or_default();
        return super::method::poisoned(args, span, return_ty, env);
    };
    check_function_call(name, type_args, CallSite { span: *span, args, return_ty }, expected, env)
}

fn reject_type_args(name: &str, span: Span, env: &mut Env<'_>) {
    env.error(format!("`{name}` is not generic; it takes no explicit type arguments"), Some(span));
}

/// A call of the local binding `name` of type `ty`. The type says whether it can be called and how; if it cannot, nothing else of that name is looked for.
fn check_local_call(name: &str, id: crate::span::AstId, ty: TyId, type_args: &[Type], site: CallSite<'_>, env: &mut Env<'_>) -> Checked {
    let CallSite { span, args, return_ty } = site;
    let inferred = matches!(env.tcx.data(ty), crate::ty::TyData::Infer(_));
    let ty = env.settle(ty);
    if let Some((params, ret)) = callable_sig(ty, env) {
        // shortcut: nothing counts the calls of an `FnOnce` yet (#555). One whose type is written down may be called twice, as it always could; before #551 an inferred one could not
        // be called at all, and stays so. Goes when the call of an `FnOnce` moves it.
        if inferred && env.callable_kind(ty) == crate::ty::ClosureKind::FnOnce {
            env.record_call(id, PendingCall::Poisoned);
            env.error(format!("calling `{name}` is not supported yet: its inferred type is an `FnOnce`, which a call uses up; annotate the binding with a function type"), Some(span));
            return super::method::poisoned(args, span, return_ty, env);
        }
        if !type_args.is_empty() {
            reject_type_args(name, span, env);
        }
        env.record_call(id, PendingCall::Value { callee_ty: ty, param_tys: params.clone(), is_field: false });
        return finish_call(name.to_string(), CallTarget::Local, params, ret, None, site, env);
    }
    env.record_call(id, PendingCall::Poisoned);
    if env.is_literal_var(ty, VarKind::General) {
        if env.first_unknown_call(name, ty) {
            env.error(format!("cannot call `{name}`: its type is not known here; annotate the binding with a function type"), Some(span));
        }
    } else if !env.tcx.is_unknown(ty) {
        env.error(format!("binding `{name}` is not callable (has type {})", env.show(ty)), Some(span));
    }
    super::method::poisoned(args, span, return_ty, env)
}

/// A call of the function `name` of the top level, which the caller has settled on: a name no local and no member has, or the prelude factory
/// `Vec::<T>(..)` expands to.
fn check_function_call(name: &str, type_args: &[Type], site: CallSite<'_>, expected: Option<TyId>, env: &mut Env<'_>) -> Checked {
    let CallSite { span, args, return_ty } = site;
    let Some(signature) = env.fun_sig(name).cloned() else {
        env.error(format!("unknown function `{name}`"), Some(span));
        return super::method::poisoned(args, span, return_ty, env);
    };
    let Some((params, ret)) = instantiate(name, span, &signature, type_args, env) else {
        return super::method::poisoned(args, span, return_ty, env);
    };
    // The expected type fixes the type parameters before the arguments are read. It is a hint, so a
    // failed unification leaves everything as it was and the caller reports the mismatch.
    // A return type that is still a pending `T::Item` is not a type parameter: only the impl fixes it.
    let pending_projection = env.projections.iter().any(|p| p.var == ret);
    if let Some(expected) = expected.filter(|_| !signature.generics.is_empty() && !pending_projection) {
        env.same(ret, expected);
    }
    finish_call(name.to_string(), CallTarget::Direct, params, ret, None, site, env)
}

/// Whether `callee`, which is no local and no member, names a user function with type parameters (a class of that name comes first).
fn is_generic_fn(callee: &Expr, env: &Env<'_>) -> bool {
    let Expr::Ident { name, .. } = callee else {
        return false;
    };
    env.class_named(name).is_none()
        && env.fun_sig(name).is_some_and(|sig| !sig.generics.is_empty())
}

/// What every call form is checked against: where it is written, its explicit arguments (a trailing
/// closure is the last one), and the return type of the function it appears in (for `return` inside).
#[derive(Clone, Copy)]
pub(super) struct CallSite<'a> {
    pub(super) span: Span,
    pub(super) args: &'a [Expr],
    pub(super) return_ty: TyId,
}

/// Checks explicit `args` against `params` (after the receiver, if any) and builds the call.
pub(super) fn finish_call(
    name: String,
    target: CallTarget,
    params: Vec<TyId>,
    call_return_ty: TyId,
    receiver: Option<Checked>,
    site: CallSite<'_>,
    env: &mut Env<'_>,
) -> Checked {
    let CallSite { span, args, return_ty } = site;
    let errors_before = env.diagnostics.len();
    let explicit = if receiver.is_some() { &params[1..] } else { &params[..] };
    let builtin = target.builtin(&name);
    let is_print = matches!(builtin, Some(Builtin::Print | Builtin::Println));

    // Each argument is checked before the next is read, so an earlier one can fix the type a later closure is checked against.
    let mut checked_args = Vec::with_capacity(args.len());
    for (index, arg) in args.iter().enumerate() {
        let expected = explicit.get(index).copied();
        // print is overloaded (i32 | i64 | String); its declared `i32` must not leak into a generic argument.
        let hint = if is_print { None } else { expected };
        // Earlier arguments may have fixed a type parameter whose projection types the closure's parameters (#323).
        if matches!(arg, Expr::Closure(..)) {
            super::super::solve::select_where_possible(env);
        }
        let checked = dispatch(arg, hint, return_ty, env);
        if let Some(expected) = expected {
            check_argument(&name, builtin, index, &checked, expected, env);
        }
        checked_args.push(checked);
    }

    if checked_args.len() != explicit.len() {
        env.error(
            format!(
                "function `{name}` expects {} arguments, got {}",
                explicit.len(),
                checked_args.len()
            ),
            Some(span),
        );
    }

    // Only for an otherwise clean call, so an arity or type error is not followed by a second one.
    if env.diagnostics.len() == errors_before {
        check_aliased_borrows(&name, receiver.as_ref(), &checked_args, env);
    }
    // The arguments may have fixed the type a returned `T::Item` was waiting for.
    super::super::solve::select_where_possible(env);

    for arg in &checked_args {
        if let HirExprKind::Closure { captures, is_move: false, .. } = &arg.kind {
            check_closure_borrows(&name, receiver.as_ref(), &checked_args, captures, env, arg.span);
        }
    }

    let callee_params = if is_print && checked_args.len() == 1 {
        vec![checked_args[0].ty]
    } else {
        params
    };
    let checked_args: Vec<HirExpr> = receiver
        .into_iter()
        .chain(checked_args)
        .map(|arg| arg.hir)
        .collect();
    let callee_ty = env.tcx.func(callee_params, call_return_ty);

    build_call(
        env,
        name,
        target,
        span,
        callee_ty,
        checked_args,
        call_return_ty,
    )
}

/// Checks argument `index` (0-based) of a call to `name` against its parameter type: borrows
/// must be written `&…`, a borrow cannot fill an owned parameter, and the types must agree
/// (the overloads of the builtins `print` and `concat` aside: `builtin` is what is really called).
fn check_argument(name: &str, builtin: Option<Builtin>, index: usize, argument: &Checked, expected: TyId, env: &mut Env<'_>) {
    // An argument typed by a bound inference variable (`p.b` of a generic `Pair<A, B>`) must be
    // looked at through its binding to match a builtin overload.
    let argument_ty = env.settle(argument.ty);
    let matches_builtin_overload = match builtin {
        Some(Builtin::Print | Builtin::Println) => crate::builtins::supports_print_arg(env.tcx, argument_ty),
        Some(Builtin::Concat) => env.tcx.is_string(argument_ty) && !env.tcx.is_nullable(argument_ty),
        _ => false,
    };
    if env.tcx.is_ref(expected)
        && !matches!(
            &argument.kind,
            HirExprKind::Unary {
                op: UnaryOp::Borrow { .. },
                ..
            }
        )
        && !env.tcx.is_unknown(argument.ty)
    {
        env.error(
            format!(
                "argument {} to `{name}` expects borrow `&…`, got {argument_ty}",
                index + 1,
                argument_ty = env.show(argument.ty)
            ),
            argument.span,
        );
    }
    let borrow_to_owned = env.tcx.is_ref(argument.ty)
        && !env.tcx.is_ref(expected)
        && !env.tcx.is_unknown(argument.ty)
        && !env.tcx.is_unknown(expected);
    if borrow_to_owned {
        env.error(
            format!(
                "argument {} to `{name}` is borrow {argument_ty}; parameter expects owned {expected} (use `move` or take `&…` in the signature)",
                index + 1,
                argument_ty = env.show(argument.ty),
                expected = env.show(expected)
            ),
            argument.span,
        );
    }
    if !borrow_to_owned
        && !env.tcx.is_unknown(argument.ty)
        && !matches_builtin_overload
        && !arg_matches_param(env.tcx, argument.ty, expected)
    {
        env.mismatch(&format!("argument {} to `{name}`", index + 1), argument.ty, expected, argument.span);
    }
}

pub(super) fn build_call(
    env: &Env<'_>,
    name: String,
    target: CallTarget,
    span: Span,
    callee_ty: TyId,
    args: Vec<HirExpr>,
    return_ty: TyId,
) -> Checked {
    // `HirExpr::direct_callee` reads it back.
    let use_kind = match target {
        CallTarget::Local => UseKind::Copy,
        CallTarget::Direct => UseKind::Local,
    };
    let callee = env.expr_at(
        HirExprKind::Ident {
            name,
            use_kind,
        },
        callee_ty,
        span,
    );
    // The span lets a diagnostic raised on the lowered call (a `Vec` mutated under a live view) point at it.
    env.expr_at(
        HirExprKind::Call {
            callee: Box::new(callee.hir),
            args,
        },
        return_ty,
        span,
    )
}

/// The signature a pending `Fn*` bound gives the (inference-variable) type `ty`.
fn fn_bound_sig(ty: TyId, env: &mut Env<'_>) -> Option<(Vec<TyId>, TyId)> {
    let fn_bounds: Vec<(TyId, TyId)> = env
        .infcx
        .obligations()
        .iter()
        .filter(|o| env.tcx.is_fn_trait(o.predicate.trait_ref.trait_id))
        .filter_map(|o| Some((o.predicate.self_ty, *o.predicate.trait_ref.args.first()?)))
        .collect();
    fn_bounds.into_iter().find_map(|(self_ty, arg)| (env.settle(self_ty) == ty).then(|| env.tcx.func_sig(arg)).flatten())
}

pub(super) fn check_closure_expr(closure: &Closure, expected: Option<TyId>, env: &mut Env<'_>) -> Checked {
    let from_bound = expected.and_then(|ty| fn_bound_sig(env.settle(ty), env));
    let (params, ret) = match expected.and_then(|ty| env.tcx.func_sig(env.tcx.base(ty))).or(from_bound) {
        Some((params, ret)) => {
            // `Fn(I::Item)` of a bound: `I` may be known by now (#323).
            let params = params.into_iter().map(|p| super::super::solve::normalize(env, p, None)).collect();
            (params, super::super::solve::normalize(env, ret, None))
        }
        None => {
            let params: Vec<TyId> = closure.params.iter().map(|_| env.infcx.new_var(env.tcx, VarKind::General)).collect();
            // A parameter the body never constrains is reported at the end of the body, not left unresolved.
            for (param, &var) in closure.params.iter().zip(&params) {
                env.pending.push(PendingParam { var, span: param.span, callee: String::new(), param: param.name.clone() });
            }
            (params, env.infcx.new_var(env.tcx, VarKind::General))
        }
    };
    let hir = check_closure_body(closure, &params, ret, env);
    Checked { ty: hir.ty, hir }
}

/// An explicit `move (a, b)` list names exactly the outer bindings the body uses. (`this` is how a bare field
/// is reached and fields are reported elsewhere, so neither is compared.)
fn check_capture_list(listed: &[crate::span::SpannedName], used: &[(String, TyId)], env: &mut Env<'_>) {
    for (name, _) in used.iter().filter(|(n, _)| n != "this") {
        if !listed.iter().any(|l| &l.name == name) {
            let span = listed.first().map(|l| l.span);
            env.error(format!("`{name}` is used by the closure but not listed in its `move (..)` capture list"), span);
        }
    }
    for item in listed {
        let bound = env.binding(&item.name).is_some();
        if bound && item.name != "this" && !used.iter().any(|(n, _)| n == &item.name) {
            env.error(format!("`{}` is listed in the `move (..)` capture list but the closure does not use it", item.name), Some(item.span));
        }
    }
}

fn check_closure_body(
    closure: &Closure,
    param_tys: &[TyId],
    closure_ret: TyId,
    env: &mut Env<'_>,
) -> HirExpr {
    if closure.params.len() != param_tys.len() {
        env.error(
            format!(
                "closure expects {} parameters, got {}",
                param_tys.len(),
                closure.params.len()
            ),
            None,
        );
    }

    if let Some(captures) = &closure.captures {
        env.reject_field_captures(captures);
    }
    env.enter_scope();
    // A closure is its own function: `break` and `continue` do not reach a loop outside it.
    let outer_loops = std::mem::take(&mut env.loop_depth);
    let mut params = Vec::new();
    for (param, &ty) in closure.params.iter().zip(param_tys) {
        let is_ref = env.tcx.is_ref(ty);
        env.node_tys.insert(param.id.numbered(), ty);
        env.bind(param.name.clone(), BindingKind::Val, ty, is_ref);
        env.mark_func_param_view(&param.name, ty);
        params.push(HirParam { kind: BindingKind::Val, name: param.name.clone(), ty });
    }
    let (body, body_ty) =
        check_value_block_in_current_scope(&closure.body, Some(closure_ret), closure_ret, env);
    // The body's last expression is its result, like an explicit `return`.
    if env.block_tail_is_view(&body) {
        env.error("cannot return a closure that borrows its captures; make it `move`", closure.body.span);
    }
    env.exit_scope();
    env.loop_depth = outer_loops;

    env.mismatch("closure body", body_ty, closure_ret, None);
    let analysis = super::super::captures::analyze_detailed(
        closure.is_move,
        &params,
        &body,
        |name| env.binding(name).map(|b| b.ty),
        |ty| env.tcx.is_trivially_copy(ty) || env.is_literal_var(ty, crate::infer::VarKind::Int) || env.is_literal_var(ty, crate::infer::VarKind::Float),
        |ty| env.callable_kind(env.infcx.bound_shallow(env.tcx, ty).unwrap_or(ty)),
        |ty| env.tcx.is_vec(env.tcx.deref_ty(ty)),
        |ty| env.maybe_callable(ty),
    );
    for (name, span) in analysis.ambiguous_errors {
        env.error(
            format!("cannot determine call contract of reassigned callable variable `{name}` across branches or loops inside closure; call each closure directly or bind it in a `val`"),
            span.or(closure.body.span),
        );
    }
    let (used, kind) = (analysis.captures, analysis.kind);
    if let Some(listed) = &closure.captures {
        let names: Vec<(String, TyId)> = used.iter().map(|(n, t, _)| (n.clone(), *t)).collect();
        check_capture_list(listed, &names, env);
    }
    let captures: Vec<HirCapture> = used.into_iter().map(|(name, ty, mode)| HirCapture { name, ty, mode }).collect();
    // Its own closure type, like a positional closure, so a view stays a view and its kind is kept.
    let ty = env.tcx.closure(param_tys.to_vec(), closure_ret, kind, closure.is_move, captures.iter().map(|c| c.ty).collect());
    if let crate::ty::TyData::Closure { id: cid, .. } = *env.tcx.data(ty) {
        env.closure_summaries.push(super::super::captures::ClosureSummary {
            cid,
            ast_id: closure.id,
            span: closure.body.span,
            is_move: closure.is_move,
            old_kind: kind,
            old_modes: captures.iter().map(|c| c.mode).collect(),
            captures: analysis.facts,
            field_calls: analysis.field_calls,
        });
    }
    HirExpr::new(HirExprKind::Closure { id: closure.id, params, body, is_move: closure.is_move, captures }, ty)
}

fn arg_matches_param(tcx: &TyCtx, got: TyId, expected: TyId) -> bool {
    if got == expected {
        return true;
    }
    if let (Some(got_inner), Some(expected_inner)) = (tcx.ref_inner(got), tcx.ref_inner(expected)) {
        // `&T` and `&rw T` are different types (RFC 0003 section 5).
        return got_inner == expected_inner && tcx.is_rw_ref(got) == tcx.is_rw_ref(expected);
    }
    false
}

/// Shared checking for builtins whose parameters are not a fixed `FunSig` (any `ArenaRef<T>`, any
/// `&[u8; N]`). The callee gets the instantiated function type, as `print` does in `finish_call`.
fn check_builtin_call(
    name: &str,
    site: CallSite<'_>,
    env: &mut Env<'_>,
    arity: usize,
    expected: impl Fn(usize) -> Option<TyId>,
    result: TyId,
    validate: impl FnOnce(&[Checked], &mut Env<'_>),
) -> Checked {
    let CallSite { span, args, return_ty } = site;
    let checked: Vec<_> = args
        .iter()
        .enumerate()
        .map(|(index, arg)| dispatch(arg, expected(index), return_ty, env))
        .collect();
    if checked.len() != arity {
        let noun = if arity == 1 { "argument" } else { "arguments" };
        env.error(
            format!("`{name}` expects {arity} {noun}, got {}", checked.len()),
            Some(span),
        );
        let unknown = env.tcx.error();
        return env.expr_at(HirExprKind::None, unknown, span);
    }
    validate(&checked, env);
    let callee_ty = env.tcx.func(checked.iter().map(|arg| arg.ty).collect(), result);
    let args = checked.into_iter().map(|arg| arg.hir).collect();
    build_call(env, name.to_string(), CallTarget::Direct, span, callee_ty, args, result)
}

/// `strongCount(ref): i32` / `weakCount(ref): i32`: the argument is any `ArenaRef<T>`.
fn check_ref_count(name: &str, site: CallSite<'_>, env: &mut Env<'_>) -> Checked {
    let span = site.span;
    let i32_ty = env.tcx.i32();
    check_builtin_call(name, site, env, 1, |_| None, i32_ty, |checked, env| {
        let reference = &checked[0];
        if !env.tcx.is_managed_ref(reference.ty) && !env.tcx.is_unknown(reference.ty) {
            env.error(
                format!("`{name}` expects an `ArenaRef<T>` or `Ref<T>`, got {}", env.show(reference.ty)),
                reference.span.or(Some(span)),
            );
        }
    })
}

/// The buffer primitives (#285), legal only inside `unsafe`: `bufAlloc<T>(a: Arena, cap: i32): Buf<T>`,
/// `slotLoad<T>(&b, i): T`, `slotStore<T>(&b, i, v: T)`, `bufGrow<T>(&b, newCap): Buf<T>`, `abort()`,
/// `arenaOf(this): Arena`. `b` is written `&b` for a `Buf<T>` (or a borrow of one).
fn check_buf_primitive(name: &str, type_args: &[Type], site: CallSite<'_>, env: &mut Env<'_>) -> Checked {
    let span = site.span;
    if !env.in_unsafe() {
        env.error(format!("`{name}` requires an `unsafe` context"), Some(span));
        return super::method::poisoned(site.args, span, site.return_ty, env);
    }
    let builtin = crate::builtins::resolve(name).expect("a buffer primitive is a builtin");
    let generic = matches!(builtin, Builtin::BufAlloc | Builtin::BufEmpty | Builtin::SegEmpty | Builtin::RefNone);
    if !type_args.is_empty() && !(generic && type_args.len() == 1) {
        let want = if generic { "one type argument" } else { "no type arguments" };
        env.error(format!("`{name}` takes {want}"), Some(span));
        return super::method::poisoned(site.args, span, site.return_ty, env);
    }
    let i32_ty = env.tcx.i32();
    let unit = env.tcx.unit();
    let elem = match type_args {
        [elem] => env.lower(elem, Some(span)),
        _ if generic => fresh_params(&["T".to_string()], name, span, env)[0],
        _ => env.infcx.new_var(env.tcx, VarKind::General),
    };
    let buf = env.tcx.buf_of(elem);
    let seg = env.tcx.segbuf_of(elem);
    let arena = env.tcx.arena();
    // Arity, result, and the types of the arguments after the `&b` handle.
    let (arity, result, rest) = match builtin {
        Builtin::BufAlloc => (2, buf, vec![]),
        Builtin::SlotLoad => (2, elem, vec![i32_ty]),
        Builtin::SlotStore => (3, unit, vec![i32_ty, elem]),
        Builtin::SlotDrop => (2, unit, vec![i32_ty]),
        // No `IntrinsicOp::SlotCopy`: `mir/build/buf.rs` lowers `slotCopy` to `IntrinsicOp::SlotStore` (after copying a closure environment into `this`'s arena).
        Builtin::SlotCopy => (3, unit, vec![i32_ty, elem]),
        Builtin::SlotTake => (2, elem, vec![i32_ty]),
        Builtin::RefNone => (0, elem, vec![]),
        Builtin::BufEmpty => (0, buf, vec![]),
        Builtin::BufGrow => (2, buf, vec![i32_ty]),
        Builtin::SegEmpty => (0, seg, vec![]),
        Builtin::SegGrow => (1, seg, vec![]),
        Builtin::Abort => (0, unit, vec![]),
        Builtin::ArenaOf => (1, arena, vec![]),
        _ => unreachable!("not a buffer primitive"),
    };
    if builtin == Builtin::ArenaOf && !matches!(site.args, [Expr::Ident { name, .. }] if name == "this") {
        env.error("`arenaOf` takes `this`, the receiver of the method it is called in", Some(span));
        return super::method::poisoned(site.args, span, site.return_ty, env);
    }
    if builtin == Builtin::ArenaOf && env.binding("this").is_none() {
        env.error("`arenaOf` can only be called inside a method: it names the arena of `this`", Some(span));
        return super::method::poisoned(site.args, span, site.return_ty, env);
    }
    if matches!(builtin, Builtin::BufGrow | Builtin::SegGrow) && env.binding("this").is_none() {
        env.error(format!("`{name}` can only be called inside a method: it allocates in the arena of `this`"), Some(span));
        return super::method::poisoned(site.args, span, site.return_ty, env);
    }
    let expected = |index: usize| match builtin {
        Builtin::BufAlloc => [Some(arena), Some(i32_ty)].get(index).copied().flatten(),
        Builtin::ArenaOf => None,
        _ => index.checked_sub(1).and_then(|i| rest.get(i).copied()),
    };
    check_builtin_call(name, site, env, arity, expected, result, |checked, env| {
        let typed = match builtin {
            Builtin::BufAlloc => vec![(&checked[0], arena), (&checked[1], i32_ty)],
            Builtin::Abort | Builtin::ArenaOf | Builtin::RefNone | Builtin::BufEmpty | Builtin::SegEmpty => Vec::new(),
            _ => {
                let handle = &checked[0];
                let borrowed = matches!(&handle.kind, HirExprKind::Unary { op: UnaryOp::Borrow { .. }, .. });
                // `SegBuf` takes the slot primitives too, but not `bufGrow` (it would treat the table as slots).
                let slots = if builtin == Builtin::BufGrow { env.tcx.buf_elem(handle.ty) } else if builtin == Builtin::SegGrow { env.tcx.segbuf_elem(handle.ty) } else { env.tcx.any_buf_elem(handle.ty) };
                match slots.filter(|_| borrowed) {
                    Some(slot) => {
                        env.same(elem, slot);
                    }
                    None if !env.tcx.is_unknown(handle.ty) => {
                        let shown = env.show(handle.ty);
                        env.error(format!("`{name}` expects a borrowed buffer `&b`, got {shown}"), handle.span.or(Some(span)));
                    }
                    None => {}
                }
                checked[1..].iter().zip(rest.iter().copied()).collect()
            }
        };
        for (index, (argument, want)) in typed.into_iter().enumerate() {
            let position = index + usize::from(!matches!(builtin, Builtin::BufAlloc)) + 1;
            env.mismatch(&format!("`{name}` argument {position}"), argument.ty, want, argument.span.or(Some(span)));
        }
    })
}

/// `stringFromUtf8(&bytes, start, count): String?`: the buffer is any `&[u8; N]`.
fn check_string_from_utf8(name: &str, site: CallSite<'_>, env: &mut Env<'_>) -> Checked {
    let span = site.span;
    let i32_ty = env.tcx.i32();
    let result = env.tcx.string(true);
    let expected = |index| (index > 0).then_some(i32_ty);
    check_builtin_call(name, site, env, 3, expected, result, |checked, env| {
        let [buffer, start, count] = checked else {
            unreachable!("argument count was checked by check_builtin_call");
        };
        let u8_ty = env.tcx.prim(Prim::U8);
        let buffer_is_borrowed_bytes = matches!(
            &buffer.kind,
            HirExprKind::Unary {
                op: UnaryOp::Borrow { .. },
                ..
            }
        ) && env.tcx.is_ref(buffer.ty)
            && env.tcx.array_elem(buffer.ty) == Some(u8_ty);
        if !buffer_is_borrowed_bytes && !env.tcx.is_unknown(buffer.ty) {
            env.error(
                format!(
                    "`{name}` expects a borrowed byte array `&bytes`, got {}",
                    env.show(buffer.ty)
                ),
                buffer.span.or(Some(span)),
            );
        }
        for argument in [start, count] {
            if !env.tcx.is_unknown(argument.ty) && !env.same(argument.ty, i32_ty) {
                env.error(
                    format!(
                        "`{name}` offsets and counts must be `i32`, got {}",
                        env.show(argument.ty)
                    ),
                    argument.span.or(Some(span)),
                );
            }
        }
    })
}

/// The name a borrow expression borrows, and whether it is `&rw` (a method receiver is a shared
/// borrow of the name at the root of its field path).
fn borrowed_root(hir: &HirExpr) -> Option<(&str, bool)> {
    let HirExprKind::Unary { op: UnaryOp::Borrow { rw }, expr } = &hir.kind else { return None };
    let mut root = &**expr;
    while let HirExprKind::Field { receiver, .. } = &root.kind {
        root = receiver;
    }
    match &root.kind {
        HirExprKind::Ident { name, .. } => Some((name, *rw)),
        _ => None,
    }
}

/// A plain closure argument views what it captures (and writes the specific captures taken `ByAddress`),
/// so a capture of a name that another operand of the same call borrows `&rw` (or `&` while that capture is
/// written) is aliased (#288, #558).
fn check_closure_borrows(name: &str, receiver: Option<&Checked>, args: &[Checked], captures: &[HirCapture], env: &mut Env<'_>, span: Option<Span>) {
    for checked in receiver.into_iter().chain(args) {
        let Some((root, rw)) = borrowed_root(&checked.hir) else { continue };
        let Some(cap) = captures.iter().find(|c| c.name == root) else { continue };
        if rw || cap.mode == crate::hir::CaptureMode::ByAddress {
            let mode = if rw { format!("`&rw {root}`") } else { format!("`&{root}`") };
            env.error(format!("the closure passed to `{name}` captures `{root}`, which an operand borrows ({mode})"), span);
            return;
        }
    }
}

/// RFC 0003 section 5: one call cannot borrow a name twice when one of the borrows is `&rw`
/// (`f(&rw a, &a)`, `f(&rw a, &rw a)`); the receiver counts as the first argument. Reported at
/// the later borrow, once per call.
// shortcut: keyed by the borrowed name, so aliasing through another name (`val b = &a; f(&rw a, &b)`)
// is not seen; closing that needs region tracking (#201).
fn check_aliased_borrows(name: &str, receiver: Option<&Checked>, args: &[Checked], env: &mut Env<'_>) {
    let borrows: Vec<(String, &str, bool, Option<Span>)> = receiver
        .into_iter()
        .map(|r| (r, "the receiver".to_string()))
        .chain(args.iter().enumerate().map(|(i, a)| (a, format!("argument {}", i + 1))))
        .filter_map(|(checked, label)| {
            let (root, rw) = borrowed_root(&checked.hir)?;
            Some((label, root, rw, checked.hir.span))
        })
        .collect();
    for (later, (label, root, rw, span)) in borrows.iter().enumerate() {
        let shown = |rw: bool| if rw { format!("`&rw {root}`") } else { format!("`&{root}`") };
        if let Some((earlier_label, _, earlier_rw, _)) =
            borrows[..later].iter().find(|(_, r, earlier_rw, _)| r == root && (*rw || *earlier_rw))
        {
            env.error(
                format!("{earlier_label} ({}) and {label} ({}) of `{name}` borrow `{root}`; `&rw` needs it to itself", shown(*earlier_rw), shown(*rw)),
                *span,
            );
            return;
        }
    }
}
