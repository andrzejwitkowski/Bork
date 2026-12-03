use std::collections::HashSet;

use crate::ast::{BindingKind, Block, ConditionalBinding, ConditionalBindings, Expr, MatchArm, Pattern, Stmt};
use crate::hir::{
    HirArm, HirBlock, HirConditionalBinding, HirConditionalBindings, HirExprKind, HirStmt,
};
use crate::span::Span;
use crate::ty::TyId;

use super::super::env::{Checked, Env};
use super::super::stmt;
use super::pat::Binds;
use super::{check, dispatch, synthesize};

pub(super) fn check_if(
    cond: &Expr,
    then_block: &Block,
    else_block: Option<&Block>,
    expected: Option<TyId>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> Checked {
    let bool_ty = env.tcx.bool();
    let cond = check(cond, bool_ty, return_ty, env);
    env.mismatch("if condition", cond.ty, bool_ty, cond.span);
    let (then_block, then_ty) = check_value_block(then_block, expected, return_ty, env);
    let else_block = else_block.map(|block| check_value_block(block, expected, return_ty, env));

    let result_ty = match (&else_block, expected) {
        (Some((_, else_ty)), _) if *else_ty == then_ty => then_ty,
        (Some((_, else_ty)), Some(_)) => {
            env.mismatch("else branch", *else_ty, then_ty, None);
            then_ty
        }
        (Some(_), None) => env.tcx.unit(),
        (None, Some(_)) => {
            env.error(
                "value-producing if expression requires an else branch",
                None,
            );
            then_ty
        }
        (None, None) => env.tcx.unit(),
    };

    env.expr(
        HirExprKind::If {
            cond: Box::new(cond.hir),
            then_block,
            else_block: else_block.map(|(block, _)| block),
        },
        result_ty,
    )
}

pub(super) fn check_presence(
    bindings: &ConditionalBindings,
    some_block: &Block,
    none_block: Option<&Block>,
    expected: Option<TyId>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> Checked {
    let head_start = env.diagnostics.len();
    let head_value = synthesize(&bindings.head.value, return_ty, env);
    let head_errors = env.diagnostics.len() - head_start;
    // `when x { Some(v) => a  None => b }` parses as `if val`; over an `Option` it is a plain `when`.
    // shortcut: no rewrite without `else` (the region walk wants an arm region per arm), so that still needs a `ArenaRef<T>`.
    if let (true, Some(none_block), None, true) = (
        bindings.tail.is_empty(),
        none_block,
        env.tcx.managed_ref_inner(head_value.ty),
        super::pat::has_variants(env.tcx.deref_ty(head_value.ty), &["Some", "None"], env),
    ) {
        let head = &bindings.head;
        let span = head.name.span;
        env.option_if_vals.insert(head.name.id.numbered());
        let arms = [
            MatchArm {
                pat: Pattern::Some { inner: Box::new(Pattern::Binding(head.name.clone())), span },
                body: some_block.clone(),
            },
            MatchArm { pat: Pattern::None { span }, body: none_block.clone() },
        ];
        let scrutinee = Scrutinee { expr: &head.value, hir: head_value, errors: head_errors };
        return match_arms(scrutinee, &arms, head.value_span, expected, return_ty, env);
    }
    env.enter_scope();
    let mut names = HashSet::new();
    let head = check_conditional_binding(&bindings.head, head_value, &mut names, env);
    let tail = bindings
        .tail
        .iter()
        .map(|binding| {
            let value = synthesize(&binding.value, return_ty, env);
            check_conditional_binding(binding, value, &mut names, env)
        })
        .collect();
    let binding_span = head.name.span;
    let (some_block, some_ty) =
        check_value_block_in_current_scope(some_block, expected, return_ty, env);
    env.exit_scope();
    let none_block = none_block.map(|block| check_value_block(block, expected, return_ty, env));

    let result_ty = match (&none_block, expected) {
        (Some((_, none_ty)), _) if *none_ty == some_ty => some_ty,
        (Some((_, none_ty)), Some(_)) => {
            env.mismatch("None branch", *none_ty, some_ty, Some(binding_span));
            some_ty
        }
        (Some(_), None) => env.tcx.unit(),
        (None, Some(_)) => {
            env.error(
                "value-producing `if val` requires an else branch",
                Some(binding_span),
            );
            some_ty
        }
        (None, None) => env.tcx.unit(),
    };

    env.expr_at(
        HirExprKind::PresenceMatch {
            bindings: HirConditionalBindings {
                head: Box::new(head),
                tail,
            },
            some_block,
            none_block: none_block.map(|(block, _)| block),
        },
        result_ty,
        binding_span,
    )
}

/// `when scrutinee { pattern => block ... }`. Patterns over a place bind by borrow; see
/// [`pat::check_pat`]. Arms must agree in type when the result is used.
pub(super) fn check_match(
    scrutinee: &Expr,
    arms: &[MatchArm],
    span: Span,
    expected: Option<TyId>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> Checked {
    let scrutinee_start = env.diagnostics.len();
    let scrutinee_hir = synthesize(scrutinee, return_ty, env);
    let scrutinee_errors = env.diagnostics.len() - scrutinee_start;
    match_arms(Scrutinee { expr: scrutinee, hir: scrutinee_hir, errors: scrutinee_errors }, arms, span, expected, return_ty, env)
}

/// A `when` scrutinee that is already checked, with the diagnostics that checking produced.
struct Scrutinee<'a> {
    expr: &'a Expr,
    hir: Checked,
    errors: usize,
}

/// The arms of a `when` whose scrutinee is already checked, so `if val` over an `Option` does not check it twice.
fn match_arms(
    Scrutinee { expr: scrutinee, hir: scrutinee_hir, errors: scrutinee_errors }: Scrutinee<'_>,
    arms: &[MatchArm],
    span: Span,
    expected: Option<TyId>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> Checked {
    let by_borrow = if env.tcx.is_rw_ref(scrutinee_hir.ty) {
        Binds::Rw
    } else if super::method::is_place(scrutinee) || env.tcx.is_ref(scrutinee_hir.ty) {
        Binds::Shared
    } else {
        Binds::Value
    };
    let ty = env.tcx.deref_ty(scrutinee_hir.ty);
    let mut pattern_errors = 0;
    let mut checked_arms = Vec::with_capacity(arms.len());
    let mut join = ArmTypes::default();
    for arm in arms {
        let checked = check_arm(arm, ty, by_borrow, expected, return_ty, env);
        pattern_errors += checked.pattern_errors;
        if !stmt::block_always_returns(&checked.arm.body) {
            join.add(checked.body_ty, arm, expected, env);
        }
        checked_arms.push(checked.arm);
    }
    // A broken pattern or an already-unknown scrutinee would only cascade into bogus coverage errors.
    if scrutinee_errors == 0 && pattern_errors == 0 && !env.tcx.is_unknown(ty) {
        super::pat::check_coverage(&checked_arms, arms, span, env);
    }
    let result_ty = join.result(expected, env);
    env.expr_at(HirExprKind::Match { scrutinee: Box::new(scrutinee_hir.hir), arms: checked_arms }, result_ty, span)
}

struct CheckedArm {
    arm: HirArm,
    body_ty: TyId,
    pattern_errors: usize,
}

/// Checks one arm's pattern and body in their own scope.
fn check_arm(
    arm: &MatchArm,
    ty: TyId,
    by_borrow: Binds,
    expected: Option<TyId>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> CheckedArm {
    env.enter_scope();
    let before = env.diagnostics.len();
    let pat = super::pat::check_pat(&arm.pat, ty, by_borrow, &mut HashSet::new(), env);
    let pattern_errors = env.diagnostics.len() - before;
    let (body, body_ty) = check_value_block_in_current_scope(&arm.body, expected, return_ty, env);
    env.exit_scope();
    CheckedArm { arm: HirArm { pat, body }, body_ty, pattern_errors }
}

/// The types of the arms that can fall through, joined into one result type.
#[derive(Default)]
struct ArmTypes {
    first: Option<TyId>,
    /// Without an expected type, arms that disagree make a statement `when`, typed unit like a plain `if`.
    disagree: bool,
}

impl ArmTypes {
    fn add(&mut self, body_ty: TyId, arm: &MatchArm, expected: Option<TyId>, env: &mut Env<'_>) {
        match self.first {
            None => self.first = Some(body_ty),
            Some(first) if expected.is_some() => {
                env.mismatch("`when` arm", body_ty, first, arm.body.span.or(Some(arm.pat.span())));
            }
            Some(first) => self.disagree |= !env.same(body_ty, first),
        }
    }

    fn result(self, expected: Option<TyId>, env: &mut Env<'_>) -> TyId {
        match self.first {
            Some(ty) if !self.disagree => ty,
            _ => expected.unwrap_or_else(|| env.tcx.unit()),
        }
    }
}

fn check_conditional_binding(
    binding: &ConditionalBinding,
    value: Checked,
    names: &mut HashSet<String>,
    env: &mut Env<'_>,
) -> HirConditionalBinding {
    if !names.insert(binding.name.name.clone()) {
        env.error(
            format!("duplicate conditional binding '{}'", binding.name.name),
            Some(binding.name.span),
        );
    }
    let binding_ty = match env.tcx.managed_ref_inner(value.ty) {
        Some(target) => env.tcx.ref_to(target),
        None => {
            if !env.tcx.is_unknown(value.ty) {
                let hint = if super::pat::has_variants(env.tcx.deref_ty(value.ty), &["Some", "None"], env) {
                    " or add an `else` branch explicitly"
                } else {
                    ""
                };
                env.error(
                    format!("presence matching requires ArenaRef<T> or Ref<T>{hint}, got {}", env.show(value.ty)),
                    Some(binding.value_span),
                );
            }
            env.tcx.error()
        }
    };
    env.node_tys.insert(binding.name.id.numbered(), binding_ty);
    env.bind(
        binding.name.name.clone(),
        BindingKind::Val,
        binding_ty,
        true,
    );
    HirConditionalBinding {
        name: binding.name.clone(),
        value: value.hir,
        binding_ty,
    }
}

fn check_value_block(
    block: &Block,
    expected: Option<TyId>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> (HirBlock, TyId) {
    env.enter_scope();
    let result = check_value_block_in_current_scope(block, expected, return_ty, env);
    env.exit_scope();
    result
}

pub(super) fn check_value_block_in_current_scope(
    block: &Block,
    expected: Option<TyId>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> (HirBlock, TyId) {
    let Some((last, prefix)) = block.stmts.split_last() else {
        let unit = env.tcx.unit();
        return (HirBlock { stmts: Vec::new(), span: block.span, statement_spans: Vec::new(), unsafe_: block.unsafe_ }, unit);
    };

    env.unsafe_depth += usize::from(block.unsafe_);
    let mut stmts = prefix
        .iter()
        .map(|statement| stmt::check(statement, return_ty, env))
        .collect::<Vec<_>>();
    let result_ty = match last {
        Stmt::Expr(value) => {
            let value = dispatch(value, expected, return_ty, env);
            let ty = value.ty;
            stmts.push(HirStmt::Expr(value.hir));
            ty
        }
        statement => {
            stmts.push(stmt::check(statement, return_ty, env));
            env.tcx.unit()
        }
    };
    env.unsafe_depth -= usize::from(block.unsafe_);
    (HirBlock { stmts, span: block.span, statement_spans: block.statement_spans.clone(), unsafe_: block.unsafe_ }, result_ty)
}
