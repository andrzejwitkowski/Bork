//! Pattern checking for `when`: each pattern is checked against the type of the value it matches.
//!
//! Binding mode: over a place (or a `&T`, such as `this`) a bound name is a borrow, `&T`, except
//! for `Copy` scalars, which bind by value, and `ArenaRef<T>` payloads, which bind as a counted copy (the
//! same as reading a `Ref` field of a class), so the name can go through `if val`. Over a
//! temporary it binds by move. Nothing moves out of a place.

use std::collections::HashSet;

use std::rc::Rc;

use crate::ast::{BindingKind, MatchArm, PatLit, Pattern};
use crate::hir::{HirArm, HirPat, HirPatKind, Prim};
use crate::span::{Span, SpannedName};
use crate::ty::{TyData, TyId};

use super::super::env::{EnumInfo, Env};
use super::super::exhaustive::{self, Ctor, Pat, Sig};
use super::object::instantiate_field;

/// How a pattern binds the payloads of its scrutinee: by value, or as borrows of it. A borrow of
/// an `&rw` scrutinee is itself `&rw` (RFC 0003 section 5).
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Binds {
    Value,
    Shared,
    Rw,
}

pub(super) fn check_pat(
    pat: &Pattern,
    ty: TyId,
    by_borrow: Binds,
    names: &mut HashSet<String>,
    env: &mut Env<'_>,
) -> HirPat {
    let ty = env.settle(ty);
    let span = pat.span();
    let kind = match pat {
        Pattern::Wildcard { .. } => HirPatKind::Wildcard,
        Pattern::Binding(name) => match named_variant(&name.name, ty, env) {
            Some((e, index)) if e.variants[index].fields.is_empty() => {
                HirPatKind::Variant { enum_name: e.name, variant: name.name.clone(), index, fields: Vec::new() }
            }
            Some((e, index)) => {
                let arity = e.variants[index].fields.len();
                env.error(format!("variant `{}.{}` has {arity} field(s); write `{}(..)`", e.name, name.name, name.name), Some(span));
                HirPatKind::Wildcard
            }
            None => bind(name, ty, by_borrow, names, env),
        },
        Pattern::Literal { value, .. } => literal(value, ty, span, env),
        Pattern::Variant { .. } => return check_variant(pat, ty, by_borrow, names, env),
        Pattern::Some { inner, .. } if is_enum_with_variant(ty, "Some", env) => {
            let variant = SpannedName { name: "Some".into(), span, id: crate::span::AstId::DUMMY };
            let pat = Pattern::Variant { enum_name: None, name: variant, args: vec![(**inner).clone()], span };
            return check_pat(&pat, ty, by_borrow, names, env);
        }
        Pattern::None { .. } if is_enum_with_variant(ty, "None", env) => {
            let variant = SpannedName { name: "None".into(), span, id: crate::span::AstId::DUMMY };
            return check_pat(&Pattern::Binding(variant), ty, by_borrow, names, env);
        }
        Pattern::Some { inner, .. } => {
            let (inner_ty, inner_borrow) = match env.tcx.managed_ref_inner(ty) {
                Some(target) => (target, Binds::Shared),
                None => {
                    if !env.tcx.is_unknown(ty) {
                        env.error(format!("`Some` pattern requires `ArenaRef<T>`, `Ref<T>` or an enum with a `Some` variant, got {}", env.show(ty)), Some(span));
                    }
                    (env.tcx.error(), Binds::Value)
                }
            };
            HirPatKind::Some(Box::new(check_pat(inner, inner_ty, inner_borrow, names, env)))
        }
        Pattern::None { .. } => {
            if !env.tcx.is_managed_ref(ty) && !env.tcx.is_unknown(ty) {
                env.error(format!("`None` pattern requires `ArenaRef<T>`, `Ref<T>` or an enum with a `None` variant, got {}", env.show(ty)), Some(span));
            }
            HirPatKind::None
        }
    };
    HirPat { kind, ty, span }
}

/// Whether `ty` is an enum with a variant called `variant`: `Some` / `None` patterns then name it.
fn is_enum_with_variant(ty: TyId, variant: &str, env: &Env<'_>) -> bool {
    has_variants(ty, &[variant], env)
}

/// Whether `ty` is an enum (not a nullable one) that has every variant in `variants`.
pub(super) fn has_variants(ty: TyId, variants: &[&str], env: &Env<'_>) -> bool {
    let Some((def, _)) = env.tcx.enum_args(ty) else { return false };
    env.enums.get(&def).is_some_and(|e| variants.iter().all(|want| e.variants.iter().any(|v| v.name == *want)))
}

/// A bare name that spells a variant of the matched enum is that variant, not a binding.
fn named_variant(name: &str, ty: TyId, env: &Env<'_>) -> Option<(EnumInfo, usize)> {
    let (def, _) = env.tcx.enum_args(ty)?;
    let e = env.enums.get(&def)?;
    let index = e.variants.iter().position(|v| v.name == name)?;
    Some((e.clone(), index))
}

/// Binding mode, not a capability: a pattern binds `unit` by borrow even though it is trivially
/// copy (changing it alters the arena report, see `tests/golden/arena_report.txt`).
fn binds_by_value(ty: TyId, env: &Env<'_>) -> bool {
    env.tcx.is_trivially_copy(ty) && !matches!(env.tcx.data(ty), TyData::Prim(Prim::Unit))
}

fn bind(
    name: &crate::span::SpannedName,
    ty: TyId,
    by_borrow: Binds,
    names: &mut HashSet<String>,
    env: &mut Env<'_>,
) -> HirPatKind {
    if !names.insert(name.name.clone()) {
        env.error(format!("duplicate pattern binding '{}'", name.name), Some(name.span));
    }
    let borrowed = by_borrow != Binds::Value && !binds_by_value(ty, env) && !env.tcx.is_handle_clone(ty) && !env.tcx.is_unknown(ty);
    let binding_ty = if borrowed { env.tcx.ref_to_flag(ty, by_borrow == Binds::Rw) } else { ty };
    env.node_tys.insert(name.id.numbered(), binding_ty);
    env.bind(name.name.clone(), BindingKind::Val, binding_ty, borrowed);
    HirPatKind::Bind { name: name.clone(), binding_ty }
}

fn literal(value: &PatLit, ty: TyId, span: Span, env: &mut Env<'_>) -> HirPatKind {
    // shortcut: a literal against a still-unresolved integer variable is not range checked, add when a ticket needs it.
    if let (PatLit::Int(v), crate::ty::TyData::Prim(prim)) = (value, env.tcx.data(ty)) {
        if prim.is_integer() && !crate::constants::fits(*v, *prim) {
            env.error(format!("integer literal {v} is out of range for {}", env.show(ty)), Some(span));
        }
    }
    let found = match value {
        PatLit::Int(_) if env.tcx.is_integer(ty) || env.is_literal_var(ty, crate::infer::VarKind::Int) => ty,
        PatLit::Int(_) => env.tcx.i32(),
        PatLit::Bool(_) => env.tcx.bool(),
        PatLit::Str(_) => env.tcx.string(false),
    };
    env.mismatch("literal pattern", found, ty, Some(span));
    HirPatKind::Lit(value.clone())
}

fn check_variant(pat: &Pattern, ty: TyId, by_borrow: Binds, names: &mut HashSet<String>, env: &mut Env<'_>) -> HirPat {
    let Pattern::Variant { enum_name, name, args, span } = pat else { unreachable!("caller matched a variant pattern") };
    let (enum_name, span) = (enum_name.as_ref(), *span);
    let rejected = |args: &[Pattern], names: &mut HashSet<String>, env: &mut Env<'_>| {
        // Sub-patterns still bind their names, so their uses in the arm do not cascade.
        let unknown = env.tcx.error();
        for arg in args {
            check_pat(arg, unknown, Binds::Value, names, env);
        }
        HirPat { kind: HirPatKind::Wildcard, ty: unknown, span }
    };
    if env.tcx.is_unknown(ty) {
        return rejected(args, names, env);
    }
    let Some((def, type_args)) = env.tcx.enum_args(ty).map(|(def, a)| (def, a.to_vec())) else {
        env.error(format!("pattern `{}` is an enum variant, but the value has type {}", name.name, env.show(ty)), Some(span));
        return rejected(args, names, env);
    };
    let e: EnumInfo = env.enums.get(&def).expect("an enum type has a table entry").clone();
    if let Some(written) = enum_name.filter(|written| written.name != e.name) {
        env.error(format!("pattern names enum `{}`, but the value has type {}", written.name, env.show(ty)), Some(written.span));
        return rejected(args, names, env);
    }
    let Some(index) = e.variants.iter().position(|v| v.name == name.name) else {
        env.error(format!("enum `{}` has no variant `{}`", e.name, name.name), Some(name.span));
        return rejected(args, names, env);
    };
    let variant = &e.variants[index];
    if args.len() != variant.fields.len() {
        env.error(
            format!("variant `{}.{}` has {} field(s), the pattern has {}", e.name, name.name, variant.fields.len(), args.len()),
            Some(span),
        );
        return rejected(args, names, env);
    }
    let mut fields = Vec::with_capacity(args.len());
    for (field, arg) in variant.fields.iter().zip(args) {
        let field_ty = instantiate_field(field.ty, &type_args, &e.name, arg.span(), env);
        fields.push(check_pat(arg, field_ty, by_borrow, names, env));
    }
    HirPat {
        kind: HirPatKind::Variant { enum_name: e.name.clone(), variant: name.name.clone(), index, fields },
        ty,
        span,
    }
}

/// Reports a `when` that leaves a value unmatched, and each arm no value can reach.
pub(super) fn check_coverage(arms: &[HirArm], source: &[MatchArm], span: Span, env: &mut Env<'_>) {
    let rows: Vec<Vec<Pat>> = arms.iter().map(|arm| vec![lower(&arm.pat, env)]).collect();
    let missing = exhaustive::witnesses(&rows, 1);
    if !missing.is_empty() {
        let shown: Vec<String> = missing.iter().take(3).map(|w| format!("`{}`", exhaustive::show(&w[0]))).collect();
        let more = if missing.len() > 3 { " and more" } else { "" };
        env.error(format!("non-exhaustive `when`: missing {}{more}", shown.join(", ")), Some(span));
    }
    for (i, arm) in source.iter().enumerate() {
        if !exhaustive::useful(&rows[..i], &rows[i]) {
            env.error("unreachable pattern: earlier arms already match every value it could", Some(arm.pat.span()));
        }
    }
}

fn lower(pat: &HirPat, env: &Env<'_>) -> Pat {
    let ctor = |ctor, sig: Sig, args| Pat::Ctor { ctor, sig: Rc::new(sig), args };
    match &pat.kind {
        HirPatKind::Wildcard | HirPatKind::Bind { .. } => Pat::Wild,
        HirPatKind::Lit(PatLit::Bool(b)) => ctor(Ctor::Bool(*b), Sig::Bool, Vec::new()),
        HirPatKind::Lit(lit) => ctor(Ctor::Lit(lit.clone()), Sig::Infinite, Vec::new()),
        HirPatKind::Some(inner) => ctor(Ctor::Some, Sig::Option, vec![lower(inner, env)]),
        HirPatKind::None => ctor(Ctor::None, Sig::Option, Vec::new()),
        HirPatKind::Variant { index, fields, .. } => {
            let (def, _) = env.tcx.enum_args(pat.ty).expect("a checked variant pattern has an enum type");
            let info = &env.enums[&def];
            let variants = info.variants.iter().map(|v| (v.name.clone(), v.fields.len())).collect();
            ctor(Ctor::Variant(*index), Sig::Enum { name: info.name.clone(), variants }, fields.iter().map(|f| lower(f, env)).collect())
        }
    }
}
