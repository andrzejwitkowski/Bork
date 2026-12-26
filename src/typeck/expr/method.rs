//! Method calls: `recv.m(args)` and bare `m(args)` inside a method.

use crate::ast::{Expr, UnaryOp};
use crate::hir::{HirExpr, HirExprKind, UseKind};
use crate::span::{AstId, Span};
use crate::defs::DefId;
use crate::ty::{FnSig, Predicate, TraitRef, TyId};

use super::super::env::{Checked, Env, PendingCall};
use super::super::MemberRef;
use super::call::{finish_call, fresh_params, subst_sig, CallSite, CallTarget};
use super::{check_ident, synthesize};

/// `receiver.method(args)`; the receiver is borrowed for the call.
pub(super) fn check_method_call(
    receiver: &Expr,
    method: &str,
    safe: bool,
    id: AstId,
    site: CallSite<'_>,
    env: &mut Env<'_>,
) -> Checked {
    check_method_call_on(receiver, method, safe, id, site, None, env)
}

/// `check_method_call`; with `checked_temp` (the receiver already checked) a non-place receiver (`make()[i]`) is allowed:
/// MIR lowers the borrow of an rvalue into a temporary, evaluated once where the expression stands. The receiver is not
/// checked a second time, so its errors and inference variables are not duplicated.
pub(super) fn check_method_call_on(
    receiver: &Expr,
    method: &str,
    safe: bool,
    id: AstId,
    site: CallSite<'_>,
    checked_temp: Option<Checked>,
    env: &mut Env<'_>,
) -> Checked {
    let CallSite { span, args, return_ty, .. } = site;
    if checked_temp.is_none() && !is_place(receiver) {
        env.error(
            "method receiver must be a named value; bind it to a `val` first",
            Some(span),
        );
        return poisoned(args, span, return_ty, env);
    }
    let checked = match checked_temp {
        Some(checked) => checked,
        None => synthesize(receiver, return_ty, env),
    };
    if env.tcx.is_unknown(checked.ty) {
        return poisoned(args, span, return_ty, env);
    }
    if env.tcx.is_managed_ref(checked.ty) {
        env.error(format!("method call on `{}` requires `if val` or `when`", env.show(checked.ty)), Some(span));
        return poisoned(args, span, return_ty, env);
    }
    if env.tcx.is_nullable(checked.ty) || safe {
        env.error("method call on a nullable receiver", Some(span));
        return poisoned(args, span, return_ty, env);
    }
    // An inherent method shadows a trait method of the same name.
    // `Buf<T>` is intrinsic, so not a record, but its prelude `intrinsic fun cap()` is an inherent method.
    let buf = env.tcx.buf_elem(checked.ty).and(env.tcx.buf_def()).or(env.tcx.segbuf_elem(checked.ty).and(env.tcx.segbuf_def()));
    let mut inherent = env.tcx.record_def(checked.ty).or(buf).filter(|&class| env.defs.lookup_method(class, method).is_some());
    // `trait_candidates` allocates inference variables, so it is asked at most once per call.
    let mut has_trait_method = None;
    // A prelude-private helper is invisible to user code, so a trait method of the same name wins over it.
    if let Some(class) = inherent.filter(|_| !env.in_prelude && id != AstId::DUMMY) {
        let private = env.defs.lookup_method(class, method).is_some_and(|def| env.class(class).is_some_and(|c| c.unsafe_methods.contains(&def)));
        if private {
            let hit = !trait_candidates(env.tcx.ref_inner(checked.ty).unwrap_or(checked.ty), method, env).is_empty();
            has_trait_method = Some(hit);
            if hit {
                inherent = None;
            }
        }
    }
    let Some(class) = inherent else {
        if let Some(field_ty) = callable_field(checked.ty, method, env).filter(|_| !has_trait_method.unwrap_or_else(|| !trait_candidates(env.tcx.ref_inner(checked.ty).unwrap_or(checked.ty), method, env).is_empty())) {
            return check_field_call(receiver, checked.ty, (method, field_ty), id, id, site, env);
        }
        return check_trait_method_call(receiver, checked, method, id, site, env);
    };
    // `pop` of a `Ref` element is the `Ref` itself, as for the compiler `Vec` (a `Ref` already has its own `None`).
    let written = method;
    let method = if method == "pop" && env.defs.is_vec_def(class) && env.tcx.vec_elem(checked.ty).is_some_and(|e| env.tcx.is_managed_ref(e)) { "popRef" } else { method };
    let class_name = env.tcx.class_name(class).to_string();
    let method_def = env.defs.lookup_method(class, method);
    // Only a call the user wrote: `assignFrom` comes from `outer = promote inner` (no source node), `popRef` from a `pop` rewrite.
    if !env.in_prelude && id != AstId::DUMMY && written == method && method_def.is_some_and(|def| env.class(class).is_some_and(|c| c.unsafe_methods.contains(&def))) {
        env.error(format!("`{class_name}.{method}` is an `unsafe` method private to the prelude"), Some(span));
        return poisoned(args, span, return_ty, env);
    }
    let (Some(sig), Some(signature)) = (
        method_def.and_then(|def| env.fun_sigs.get(&def)).cloned(),
        method_def.and_then(|def| env.class(class)?.methods.get(&def).cloned()),
    ) else {
        env.error(format!("class `{class_name}` has no method `{method}`"), Some(span));
        return poisoned(args, span, return_ty, env);
    };
    // Hover shows the instantiated receiver (`Vec<ArenaRef<Node>>.push`), not the generic `T`.
    let signature = match env.tcx.vec_elem(checked.ty).filter(|_| env.defs.is_vec_def(class)) {
        Some(elem) => format!("{class_name}<{}>.{written}", env.show(elem)),
        None => signature,
    };
    // A call synthesized by `v[i]` on `Vec` has no source node to hover over.
    if id != AstId::DUMMY {
        env.members.insert(
            id.numbered(),
            MemberRef::Method {
                class: class_name.clone(),
                name: method.to_string(),
                signature,
            },
        );
    }
    let name = format!("{class_name}.{method}");
    let Some((params, ret)) = instantiate_method(&name, class, &sig, &checked, span, env) else {
        return poisoned(args, span, return_ty, env);
    };
    let is_vec = env.defs.is_vec_def(class);
    if is_vec && matches!(method, "push" | "pop" | "popRef" | "set" | "clear") {
        super::vec::reject_immutable(receiver, env, span);
    }
    let receiver_expr = receiver;
    let receiver = if env.tcx.is_ref(sig.params[0]) {
        borrow(checked, env)
    } else {
        consume(receiver_expr, checked, span, env)
    };
    let result = finish_call(name, CallTarget::Direct, params, ret, Some(receiver), site, env);
    if is_vec && matches!(method, "push" | "set") {
        super::vec::check_stored_closure(receiver_expr, &result, span, env);
    }
    result
}

/// The type of the function-typed (possibly nullable) field `name` of the class `receiver_ty`, if there is one.
fn callable_field(receiver_ty: TyId, name: &str, env: &mut Env<'_>) -> Option<TyId> {
    let field_ty = env.class(env.tcx.record_def(receiver_ty)?)?.fields.iter().find(|f| f.name == name)?.ty;
    // The class arguments are substituted first: `on: F` of a `Holder<closure>` is callable.
    let field_ty = env.member_ty(receiver_ty, field_ty);
    let field_ty = env.settle(field_ty);
    super::call::callable_sig(env.tcx.base(field_ty), env).map(|_| field_ty)
}

/// `recv.field(args)` where `field` holds a closure: the call goes through the field's value.
/// `call_id` is the AST id of the call's callee (even for a bare field call `f(args)` where `member_id` is `DUMMY`).
fn check_field_call(receiver: &Expr, receiver_ty: TyId, (field, field_ty): (&str, TyId), call_id: AstId, member_id: AstId, site: CallSite<'_>, env: &mut Env<'_>) -> Checked {
    let CallSite { span, return_ty, .. } = site;
    if env.tcx.is_nullable(field_ty) {
        env.record_call(call_id, PendingCall::Poisoned);
        env.error(format!("field `{field}` is nullable; check it for presence before calling it"), Some(span));
        return poisoned(site.args, span, return_ty, env);
    }
    let access = Expr::Field { receiver: Box::new(receiver.clone()), name: field.to_string(), safe: false, span, id: member_id };
    let callee = synthesize(&access, return_ty, env);
    let callee_ty = env.settle(callee.ty);
    let Some((params, ret)) = super::call::callable_sig(env.tcx.base(callee_ty), env) else { unreachable!("the field was checked to be callable") };
    env.record_call(call_id, PendingCall::Value { callee_ty, param_tys: params.clone(), is_field: true });
    let class = env.tcx.record_def(env.tcx.ref_inner(receiver_ty).unwrap_or(receiver_ty)).map(|c| env.tcx.class_name(c).to_string()).unwrap_or_default();
    // The callee is the field's value, put in below: the name is for diagnostics, and it is no function's.
    let mut call = finish_call(format!("{class}.{field}"), CallTarget::Local, params, ret, None, site, env);
    if let HirExprKind::Call { callee: slot, .. } = &mut call.hir.kind {
        **slot = callee.hir;
    }
    call
}

/// `f(args)` in a method, where `f` is a field of the class: `this.f(args)`. If the field cannot be called, nothing else of that name is looked for.
pub(super) fn check_bare_field_call(this: &Expr, field: &str, id: AstId, site: CallSite<'_>, env: &mut Env<'_>) -> Checked {
    let CallSite { span, args, return_ty } = site;
    let this_ty = synthesize(this, return_ty, env).ty;
    // Recorded as a bare field, so that sema does not look for a function of that name either.
    let ty = env.resolve_bare_field(field, id).expect("the caller found the field");
    if let Some(field_ty) = callable_field(this_ty, field, env) {
        // shortcut: `this.f(args)` is accepted, as it always was, though nothing shows that it runs only once (#555). Goes when the call of an `FnOnce` field uses up an object that
        // is proven to be owned; then both ways to write it get the same rule.
        if env.callable_kind(env.tcx.base(field_ty)) == crate::ty::ClosureKind::FnOnce {
            env.record_call(id, PendingCall::Poisoned);
            env.error(format!("calling the `FnOnce` field `{field}` by its bare name is not supported yet: a call uses it up, and a field cannot be moved out of `this`"), Some(span));
            return poisoned(args, span, return_ty, env);
        }
        return check_field_call(this, this_ty, (field, field_ty), id, AstId::DUMMY, site, env);
    }
    env.record_call(id, PendingCall::Poisoned);
    let ty = env.member_ty(this_ty, ty);
    env.error(format!("field `{field}` is not callable (has type {})", env.show(ty)), Some(span));
    poisoned(args, span, return_ty, env)
}

/// A trait that provides the method being called, with the trait arguments of the bound or impl.
struct TraitCandidate {
    trait_id: DefId,
    args: Vec<TyId>,
}

/// `recv.m(args)` where `m` is not an inherent method: a trait method from the receiver's bounds
/// (type parameter) or from an impl (class or enum), compiled to a call of `Trait.m`.
fn check_trait_method_call(
    receiver_expr: &Expr,
    checked: Checked,
    method: &str,
    id: AstId,
    site: CallSite<'_>,
    env: &mut Env<'_>,
) -> Checked {
    let CallSite { span, args, return_ty, .. } = site;
    let self_ty = env.tcx.ref_inner(checked.ty).unwrap_or(checked.ty);
    let candidates = trait_candidates(self_ty, method, env);
    let [candidate] = candidates.as_slice() else {
        report_unresolved_method(&checked, self_ty, method, &candidates, span, env);
        return poisoned(args, span, return_ty, env);
    };
    let trait_id = candidate.trait_id;
    let trait_name = env.defs.get(trait_id).name.clone();
    let Some((name, params, ret)) = trait_method_sig(trait_id, method, self_ty, &candidate.args, span, env) else {
        return poisoned(args, span, return_ty, env);
    };
    let required = Predicate { self_ty, trait_ref: TraitRef { trait_id, args: candidate.args.clone() } };
    super::super::solve::require(env, required, span, &name);
    let shown: Vec<String> = params[1..].iter().map(|&p| env.show(p).to_string()).collect();
    let signature = format!("fun {name}({}): {}", shown.join(", "), env.show(ret));
    env.members.insert(id.numbered(), MemberRef::Method { class: trait_name, name: method.to_string(), signature });
    let receiver_move = env.traits[&trait_id].methods.iter().any(|m| m.name == method && m.receiver_move);
    let receiver = if receiver_move { consume(receiver_expr, checked, span, env) } else { borrow(checked, env) };
    finish_call(name, CallTarget::Direct, params, ret, Some(receiver), site, env)
}

/// `Trait.method` instantiated for `self_ty`: its name, parameters (receiver first) and return type.
/// `None` when the instantiation is unusable (reported).
pub(super) fn trait_method_sig(
    trait_id: DefId,
    method: &str,
    self_ty: TyId,
    trait_args: &[TyId],
    span: Span,
    env: &mut Env<'_>,
) -> Option<(String, Vec<TyId>, TyId)> {
    let name = format!("{}.{method}", env.defs.get(trait_id).name);
    let tm = env.traits[&trait_id].methods.iter().find(|m| m.name == method).expect("the trait declares the method");
    let (own_names, mut sig_params, sig_ret, receiver_move) = (tm.generic_names.clone(), tm.params.clone(), tm.ret, tm.receiver_move);
    let this_ty = env.tcx.param(crate::ty::ParamIdx(0));
    sig_params.insert(0, super::super::traits::receiver_ty(env.tcx, this_ty, receiver_move));
    // `Self`, the trait's arguments, then the method's own parameters, as the signature was lowered.
    let mut subst_args = vec![self_ty];
    subst_args.extend(trait_args);
    subst_args.extend(fresh_params(&own_names, &name, span, env));
    let (params, ret) = subst_sig(&name, span, &FnSig::new(sig_params, sig_ret), &subst_args, env)?;
    Some((name, params, ret))
}

/// A hint for `recv.name` without a call when `name` is a method of the receiver.
pub(super) fn method_hint(ty: TyId, name: &str, env: &mut Env<'_>) -> String {
    let self_ty = env.tcx.ref_inner(ty).unwrap_or(ty);
    let inherent = env.tcx.record_def(ty).is_some_and(|class| env.defs.lookup_method(class, name).is_some());
    if inherent || !trait_candidates(self_ty, name, env).is_empty() {
        format!("; `{name}` is a method, call it as `{name}()`")
    } else {
        String::new()
    }
}

/// The traits that could provide `method` for `self_ty`, in a stable order.
fn trait_candidates(self_ty: TyId, method: &str, env: &mut Env<'_>) -> Vec<TraitCandidate> {
    let mut candidates = Vec::new();
    if env.is_param(self_ty) {
        for bound in env.param_env.iter().filter(|p| p.self_ty == self_ty) {
            if env.traits[&bound.trait_ref.trait_id].methods.iter().any(|m| m.name == method) {
                candidates.push(TraitCandidate { trait_id: bound.trait_ref.trait_id, args: bound.trait_ref.args.clone() });
            }
        }
        return candidates;
    }
    if !env.tcx.is_object_type(self_ty) {
        return candidates;
    }
    let mut trait_ids: Vec<DefId> = env.traits.keys().copied().collect();
    trait_ids.sort_by(|a, b| env.defs.get(*a).name.cmp(&env.defs.get(*b).name));
    for trait_id in trait_ids {
        let info = &env.traits[&trait_id];
        if !info.methods.iter().any(|m| m.name == method) {
            continue;
        }
        let arity = info.generics.len();
        let impls = env.impls;
        let applies = impls.get(&trait_id).is_some_and(|all| all.iter().any(|imp| super::super::solve::impl_applies(env, imp, self_ty)));
        if applies {
            let args = (0..arity).map(|_| env.infcx.new_var(env.tcx, crate::infer::VarKind::General)).collect();
            candidates.push(TraitCandidate { trait_id, args });
        }
    }
    candidates
}

fn report_unresolved_method(
    checked: &Checked,
    self_ty: TyId,
    method: &str,
    candidates: &[TraitCandidate],
    span: Span,
    env: &mut Env<'_>,
) {
    if candidates.len() > 1 {
        let names: Vec<String> = candidates.iter().map(|c| format!("`{}`", env.defs.get(c.trait_id).name)).collect();
        env.error(format!("ambiguous method `{method}`: it is provided by the traits {}", names.join(", ")), Some(span));
    } else if env.is_param(self_ty) && env.param_env.iter().any(|p| p.self_ty == self_ty) {
        let bounds: Vec<String> = env
            .param_env
            .iter()
            .filter(|p| p.self_ty == self_ty)
            .map(|p| format!("`{}`", env.defs.get(p.trait_ref.trait_id).name))
            .collect();
        env.error(
            format!("type parameter `{}` has no method `{method}`; its bounds are: {}", env.show(self_ty), bounds.join(", ")),
            Some(span),
        );
    } else if let Some(class) = env.tcx.record_def(checked.ty) {
        env.error(format!("class `{}` has no method `{method}`", env.tcx.class_name(class)), Some(span));
    } else {
        let hint = env.bounds_hint(&[self_ty]);
        env.error(format!("only named functions can be called{hint}"), Some(span));
    }
}

/// The signature of a call to the method `sig` of `class`: the receiver fixes the class parameters
/// (they come first in `sig.generics`), and the method's own parameters are fresh variables that
/// the arguments and the expected type fix. `None` when the instantiation is unusable (reported).
fn instantiate_method(
    name: &str,
    class: DefId,
    sig: &FnSig<TyId>,
    receiver: &Checked,
    span: Span,
    env: &mut Env<'_>,
) -> Option<(Vec<TyId>, TyId)> {
    if sig.generics.is_empty() {
        return Some((sig.params.clone(), sig.ret));
    }
    let class_arity = env.class(class).map_or(0, |info| info.generics.len());
    let mut args = env.tcx.class_args(receiver.ty).map(|(_, args)| args.to_vec()).unwrap_or_default();
    args.extend(fresh_params(&sig.generic_names[class_arity..], name, span, env));
    subst_sig(name, span, sig, &args, env)
}

/// `name(.field)*` — something that has an address the method can borrow.
pub(super) fn is_place(expr: &Expr) -> bool {
    match expr {
        Expr::Ident { .. } => true,
        Expr::Field {
            receiver,
            safe: false,
            ..
        } => is_place(receiver),
        _ => false,
    }
}

/// The receiver of a `this: Self` method: the named value is moved into the call. A borrow, a field or
/// any other place cannot be moved out of.
fn consume(receiver_expr: &Expr, checked: Checked, span: Span, env: &mut Env<'_>) -> Checked {
    match receiver_expr {
        Expr::Ident { name, id, .. } if env.reject_bare_field(name, span, *id, "cannot call a `this: Self` method on a field; fields are reached through the `this` borrow").is_some() => checked,
        Expr::Ident { name, id, .. } if !env.tcx.is_ref(checked.ty) => check_ident(name, span, *id, UseKind::Move, env),
        Expr::Ident { .. } => {
            env.error("cannot call a `this: Self` method through a borrow", Some(span));
            checked
        }
        _ => {
            env.error("cannot call a `this: Self` method on a field or other place; move it into a `val` first", Some(span));
            checked
        }
    }
}

pub(super) fn borrow(receiver: Checked, env: &mut Env<'_>) -> Checked {
    let ty = if env.tcx.is_ref(receiver.ty) {
        receiver.ty
    } else {
        env.tcx.ref_to(receiver.ty)
    };
    let span = receiver.hir.span;
    let receiver = match receiver.hir.kind {
        HirExprKind::Ident { name, .. } => HirExpr {
            kind: HirExprKind::Ident {
                name,
                use_kind: UseKind::Borrow,
            },
            ..receiver.hir
        },
        _ => receiver.hir,
    };
    Checked {
        hir: HirExpr {
            id: crate::hir::NodeId::DUMMY,
            kind: HirExprKind::Unary {
                op: UnaryOp::Borrow { rw: false },
                expr: Box::new(receiver),
            },
            ty,
            span,
        },
        ty,
    }
}

pub(super) fn poisoned(args: &[Expr], span: Span, return_ty: TyId, env: &mut Env<'_>) -> Checked {
    for arg in args {
        synthesize(arg, return_ty, env);
    }
    let unknown = env.tcx.error();
    env.expr_at(HirExprKind::None, unknown, span)
}

/// Bare `name` inside a method that names a field of the enclosing class: `this.name`.
pub(super) fn implicit_field(name: &str, span: Span, id: AstId, return_ty: TyId, env: &mut Env<'_>) -> Option<Checked> {
    env.resolve_bare_field(name, id)?;
    let this = Expr::Ident {
        name: "this".to_string(),
        span,
        id,
    };
    // The bare name already has its own `MemberRef::Field` entry at `id`.
    Some(super::field::check_field(&this, name, false, (span, AstId::DUMMY), return_ty, env))
}
