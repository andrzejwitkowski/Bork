mod assign;

use crate::ast::{BindingKind, Block, Stmt};
use crate::hir::{HirBlock, HirStmt};
use crate::ty::TyId;

use super::env::Env;
use super::expr;

pub(super) fn check_block(
    block: &Block,
    return_ty: TyId,
    env: &mut Env<'_>,
    nested: bool,
) -> HirBlock {
    if nested {
        env.enter_scope();
    }
    env.unsafe_depth += usize::from(block.unsafe_);

    let stmts = block
        .stmts
        .iter()
        .map(|stmt| check(stmt, return_ty, env))
        .collect();

    env.unsafe_depth -= usize::from(block.unsafe_);
    if nested {
        env.exit_scope();
    }

    HirBlock { stmts, span: block.span, statement_spans: block.statement_spans.clone(), unsafe_: block.unsafe_ }
}

pub(super) fn block_always_returns(block: &HirBlock) -> bool {
    block.stmts.iter().any(stmt_always_returns)
}

fn stmt_always_returns(stmt: &HirStmt) -> bool {
    match stmt {
        HirStmt::Return { .. } => true,
        HirStmt::Block(body) | HirStmt::MoveBlock { body, .. } => block_always_returns(body),
        HirStmt::Expr(expr) => expr_always_returns(expr),
        HirStmt::VarDecl { .. }
        | HirStmt::Assign { .. }
        | HirStmt::For { .. }
        | HirStmt::While { .. }
        | HirStmt::Break { .. }
        | HirStmt::Continue { .. } => false,
    }
}

fn expr_always_returns(expr: &crate::hir::HirExpr) -> bool {
    match &expr.kind {
        crate::hir::HirExprKind::If {
            then_block,
            else_block: Some(else_block),
            ..
        } => block_always_returns(then_block) && block_always_returns(else_block),
        // Exhaustiveness is checked separately, so every input takes one of the arms.
        crate::hir::HirExprKind::Match { arms, .. } => {
            !arms.is_empty() && arms.iter().all(|arm| block_always_returns(&arm.body))
        }
        _ => false,
    }
}

pub(super) fn check(stmt: &Stmt, return_ty: TyId, env: &mut Env<'_>) -> HirStmt {
    match stmt {
        Stmt::Block(block) => HirStmt::Block(check_block(block, return_ty, env, true)),
        Stmt::VarDecl {
            kind,
            name,
            name_span,
            id,
            ty,
            value,
        } => {
            let decl = VarDecl { kind: *kind, name, name_span: *name_span, id: *id, ty: ty.as_ref(), value };
            check_var_decl(decl, return_ty, env)
        }
        Stmt::Assign { target, value } => assign::check(target, value, return_ty, env),
        Stmt::Return(value) => check_return(value.as_ref(), return_ty, env),
        Stmt::Expr(value) => HirStmt::Expr(expr::synthesize(value, return_ty, env).hir),
        Stmt::For { name, iter, body } => check_for(&name.name, iter, body, return_ty, env),
        Stmt::While { cond, body } => check_while(cond, body, return_ty, env),
        Stmt::Break { span } => {
            if env.loop_depth == 0 {
                env.error("`break` outside of a loop", Some(*span));
            }
            HirStmt::Break { span: *span }
        }
        Stmt::Continue { span } => {
            if env.loop_depth == 0 {
                env.error("`continue` outside of a loop", Some(*span));
            }
            HirStmt::Continue { span: *span }
        }
        Stmt::MoveBlock { captures, body } => {
            if captures.is_none() {
                env.has_implicit_move = true;
            }
            HirStmt::MoveBlock {
                captures: captures.as_ref().map(|names| {
                    env.reject_field_captures(names);
                    names
                        .iter()
                        .map(|capture| capture.name.clone())
                        .collect::<Vec<_>>()
                }),
                body: check_block(body, return_ty, env, true),
            }
        }
    }
}

/// The parts of a `val` / `var` declaration the check reads.
struct VarDecl<'a> {
    kind: BindingKind,
    name: &'a str,
    name_span: crate::span::Span,
    id: crate::span::AstId,
    ty: Option<&'a crate::ast::Type>,
    value: &'a crate::ast::Expr,
}

fn check_var_decl(decl: VarDecl<'_>, return_ty: TyId, env: &mut Env<'_>) -> HirStmt {
    let VarDecl { kind, name, name_span, id, ty, value } = decl;
    let declared_ty = ty.map(|ty| env.lower(ty, Some(name_span)));
    // An untyped literal gets a variable that later uses fix; defaulted at the end of the body.
    let literal_kind = match value {
        crate::ast::Expr::Int(_) => Some(crate::infer::VarKind::Int),
        crate::ast::Expr::Float(_) => Some(crate::infer::VarKind::Float),
        // A `when` initializer is a value, so its arms must agree even without an annotation.
        crate::ast::Expr::Match { .. } => Some(crate::infer::VarKind::General),
        _ => None,
    };
    let hint = match (declared_ty, literal_kind) {
        (None, Some(kind)) => Some(env.infcx.new_var(env.tcx, kind)),
        _ => declared_ty,
    };
    let value = expr::dispatch(value, hint, return_ty, env);
    // Bind whatever type we can settle on, even after a bad initializer,
    // so later uses of `name` are not reported as unknown bindings.
    let declared_ty = declared_ty.unwrap_or(value.ty);
    if env.tcx.is_ref(declared_ty) && kind == BindingKind::Var {
        env.error(
            format!("cannot bind `var` `{name}` to a reference type; use `val`"),
            Some(name_span),
        );
    }
    env.mismatch(&format!("initializer for `{name}`"), value.ty, declared_ty, Some(name_span));
    if kind == BindingKind::Var {
        env.reject_stored_view_closure(&value, &format!("`var` `{name}`"), Some(name_span));
    }
    let explicit_ref = ty.is_some() && env.tcx.is_ref(declared_ty);
    env.node_tys.insert(id.numbered(), declared_ty);
    let view_closure = env.is_view_closure_value(&value);
    let maybe_view = env.is_maybe_view_alias(&value.hir);
    env.bind(name.to_string(), kind, declared_ty, explicit_ref);
    if view_closure {
        env.mark_view_closure(name);
    } else if maybe_view {
        env.mark_maybe_view(name);
    }
    if name == "?it" {
        require_iterator(declared_ty, name_span, env);
    }
    HirStmt::VarDecl {
        kind,
        name: name.to_string(),
        ty: declared_ty,
        value: value.hir,
    }
}

/// `for` over a non-range desugars to `var ?it = iter` (`Expr::for_in`): the iterable must
/// implement `Iterator`, else an inherent `next()` would pass for one.
fn require_iterator(ty: TyId, span: crate::span::Span, env: &mut Env<'_>) {
    if env.tcx.is_unknown(ty) {
        return;
    }
    match env.defs.lookup_trait("Iterator") {
        Some(trait_id) => {
            let predicate = crate::ty::Predicate { self_ty: ty, trait_ref: crate::ty::TraitRef { trait_id, args: Vec::new() } };
            super::solve::require(env, predicate, span, "for-loop iterator");
        }
        None => env.error("for-loop iterator must be a range or implement `Iterator`", Some(span)),
    }
}

fn check_return(
    value: Option<&crate::ast::Expr>,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> HirStmt {
    let checked = match value {
        Some(value) => {
            let value = expr::check(value, return_ty, return_ty, env);
            env.mismatch("return value", value.ty, return_ty, value.span);
            if env.is_view_closure_value(&value) {
                env.error("cannot return a closure that borrows its captures; make it `move`", value.span);
            }
            Some(value.hir)
        }
        None => {
            let unit = env.tcx.unit();
            env.mismatch("empty return", unit, return_ty, None);
            None
        }
    };
    HirStmt::Return { value: checked }
}

fn check_for(
    name: &str,
    iter: &crate::ast::Expr,
    body: &Block,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> HirStmt {
    let iter = expr::synthesize(iter, return_ty, env);
    // the parser only leaves a literal `a..b` here, which always types as `Range<i32>`
    let elem = env.tcx.range_elem(iter.ty).unwrap_or_else(|| env.tcx.error());
    env.loop_depth += 1;
    env.enter_scope();
    env.bind(name.to_string(), BindingKind::Val, elem, false);
    let body = check_block(body, return_ty, env, false);
    env.exit_scope();
    env.loop_depth -= 1;
    HirStmt::For {
        name: name.to_string(),
        iter: iter.hir,
        body,
    }
}

fn check_while(
    cond: &crate::ast::Expr,
    body: &Block,
    return_ty: TyId,
    env: &mut Env<'_>,
) -> HirStmt {
    let bool_ty = env.tcx.bool();
    let cond = expr::check(cond, bool_ty, return_ty, env);
    env.mismatch("while condition", cond.ty, bool_ty, cond.span);
    env.loop_depth += 1;
    let body = check_block(body, return_ty, env, true);
    env.loop_depth -= 1;
    HirStmt::While { cond: cond.hir, body }
}
