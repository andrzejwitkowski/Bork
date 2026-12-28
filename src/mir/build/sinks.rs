//! Where a `val`/`var` initialiser must be allocated so that it outlives its region (RFC 0006 3.3): the arena of the
//! outer binding it is moved into on the next statement, or the caller's result arena when it is returned. Computed
//! on the monomorphic HIR, one decision per declaration keyed by its initialiser's node id.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::hir::{HirAssignTarget, HirBlock, HirExpr, HirExprKind, HirFunction, HirStmt, NodeId, UseKind};
use crate::ty::TyCtx;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Sink {
    /// The caller's result arena.
    Result,
    /// The arena of this outer binding.
    Outer(String),
    /// The current region: a callable call result bound in a loop and only ever called, so it cannot outlive the
    /// iteration (#327).
    Local,
}

pub(crate) fn decl_sinks(function: &HirFunction, tcx: &TyCtx) -> HashMap<NodeId, Sink> {
    let mut sinks = HashMap::new();
    let visible: HashSet<String> = function.params.iter().map(|p| p.name.clone()).collect();
    outer_hoists(&function.body, &visible, &mut sinks);
    // Without a result arena there is nothing to hoist into: `return s!!` of a scalar would ask for one.
    if super::call_abi(function, tcx).result_sink {
        result_hoists(&function.body, tcx, &mut sinks);
    }
    local_loop_calls(&function.body, tcx, &callee_only_decls(&function.body), false, &mut sinks);
    sinks
}

/// `val f = call()` in a loop body whose result is callable or moves a handle stays in the iteration's region when every
/// mention of `f` in the function is the callee of a call or a `when`/`if val` scrutinee: nothing can carry the value
/// out of the iteration (`return f` would hand out the loop slot, which `materialize` does not copy).
/// A `val q = f` alias counts when `q` is itself callee/scrutinee-only (`callee_only_decls`, which resolves uses by scope).
fn local_loop_calls(block: &HirBlock, tcx: &TyCtx, safe: &HashSet<NodeId>, in_loop: bool, out: &mut HashMap<NodeId, Sink>) {
    for stmt in &block.stmts {
        if let HirStmt::VarDecl { value, .. } = stmt {
            let called = matches!(value.kind, HirExprKind::Call { .. }) && (tcx.is_callable(value.ty) || moves_handle(tcx, value.ty));
            if in_loop && called && !out.contains_key(&value.id) && safe.contains(&value.id) {
                out.insert(value.id, Sink::Local);
            }
        }
        // `when (call())` in a loop: the arms bind clones, so the scrutinee itself never leaves the iteration.
        if let (true, HirStmt::Expr(e)) = (in_loop, stmt) {
            if let HirExprKind::Match { scrutinee, .. } = &e.kind {
                let call = matches!(scrutinee.kind, HirExprKind::Call { .. });
                if call && (tcx.is_callable(scrutinee.ty) || moves_handle(tcx, scrutinee.ty)) {
                    out.entry(scrutinee.id).or_insert(Sink::Local);
                }
            }
        }
        let inner_loop = in_loop || matches!(stmt, HirStmt::For { .. } | HirStmt::While { .. });
        for inner in nested_blocks(stmt) {
            local_loop_calls(inner, tcx, safe, inner_loop, out);
        }
        // `val x = if (c) { val w = call() ... }`: the initializer's blocks are not statements of this block.
        if let HirStmt::VarDecl { value, .. } = stmt {
            for inner in expr_blocks(value) {
                local_loop_calls(inner, tcx, safe, inner_loop, out);
            }
        }
    }
}

/// Mirrors `Builder::moves_handle`.
fn moves_handle(t: &TyCtx, ty: crate::ty::TyId) -> bool {
    let payload = if t.is_nullable(ty) { t.enum_args(ty).and_then(|(_, a)| a.first().copied()).unwrap_or(ty) } else { ty };
    t.enum_args(payload).is_some() || (t.record_def(ty).is_some() && !t.is_managed_ref(ty))
}

/// Initialiser ids of the declarations in `block` whose every use is a callee, a match scrutinee, or a `val` alias that is
/// itself such. Uses resolve to the innermost visible binding, so shadowed and reused names are told apart exactly.
fn callee_only_decls(block: &HirBlock) -> HashSet<NodeId> {
    use crate::hir::{ChildMut, HirPat, HirPatKind};
    /// A binding we do not track (pattern, `for`, closure parameter): it only shadows.
    const UNTRACKED: usize = usize::MAX;
    struct Decl {
        id: NodeId,
        depth: usize,
        escapes: bool,
        aliases: Vec<usize>,
    }
    struct Walk {
        scopes: Vec<HashMap<String, usize>>,
        decls: Vec<Decl>,
        /// Closure / `move` nesting: a use from deeper than the declaration is captured, so it escapes.
        depth: usize,
    }
    impl Walk {
        fn lookup(&self, name: &str) -> Option<usize> {
            self.scopes.iter().rev().find_map(|s| s.get(name)).copied().filter(|&d| d != UNTRACKED)
        }
        fn escape(&mut self, name: &str) {
            if let Some(d) = self.lookup(name) {
                self.decls[d].escapes = true;
            }
        }
        /// A callee or scrutinee use.
        fn plain_use(&mut self, name: &str) {
            if let Some(d) = self.lookup(name) {
                self.decls[d].escapes |= self.decls[d].depth != self.depth;
            }
        }
        fn bind(&mut self, name: &str, d: usize) {
            self.scopes.last_mut().unwrap().insert(name.to_string(), d);
        }
        fn pat(&mut self, p: &HirPat) {
            match &p.kind {
                HirPatKind::Bind { name, .. } => self.bind(&name.name, UNTRACKED),
                HirPatKind::Variant { fields, .. } => fields.iter().for_each(|f| self.pat(f)),
                HirPatKind::Some(inner) => self.pat(inner),
                _ => {}
            }
        }
        fn stmts(&mut self, b: &mut HirBlock) {
            b.stmts.iter_mut().for_each(|s| self.stmt(s));
        }
        fn block(&mut self, b: &mut HirBlock) {
            self.scopes.push(HashMap::new());
            self.stmts(b);
            self.scopes.pop();
        }
        fn child(&mut self, c: ChildMut<'_>) {
            match c {
                ChildMut::Block(b) => self.block(b),
                ChildMut::Expr(e) => self.expr(e),
            }
        }
        /// The name of `e` when it is a bare identifier.
        fn ident(e: &HirExpr) -> Option<String> {
            if let HirExprKind::Ident { name, .. } = &e.kind { Some(name.clone()) } else { None }
        }
        fn stmt(&mut self, s: &mut HirStmt) {
            match s {
                HirStmt::VarDecl { kind, name, value, .. } => {
                    // `val q = w` is an alias: `w` stays safe only if `q` does. Resolved before `q` is in scope.
                    let alias = Self::ident(value)
                        .filter(|_| *kind == crate::ast::BindingKind::Val)
                        .filter(|_| !matches!(value.kind, HirExprKind::Ident { use_kind: UseKind::Move, .. }))
                        .and_then(|n| self.lookup(&n));
                    match alias {
                        Some(t) => self.decls[t].escapes |= self.decls[t].depth != self.depth,
                        None => self.expr(value),
                    }
                    let d = self.decls.len();
                    self.decls.push(Decl { id: value.id, depth: self.depth, escapes: false, aliases: Vec::new() });
                    if let Some(t) = alias {
                        self.decls[t].aliases.push(d);
                    }
                    self.bind(name, d);
                }
                HirStmt::For { name, iter, body } => {
                    self.expr(iter);
                    self.scopes.push(HashMap::from([(name.clone(), UNTRACKED)]));
                    self.stmts(body);
                    self.scopes.pop();
                }
                HirStmt::MoveBlock { captures, body } => {
                    captures.iter().flatten().for_each(|n| self.escape(n));
                    self.depth += 1;
                    self.block(body);
                    self.depth -= 1;
                }
                HirStmt::Assign { target, .. } => {
                    // `children_mut` omits a `Name` target: the write must be seen, the binding now holds a value this analysis did not place.
                    if let Some(name) = target.binding_name() {
                        self.escape(name);
                    }
                    s.children_mut().into_iter().for_each(|c| self.child(c));
                }
                _ => s.children_mut().into_iter().for_each(|c| self.child(c)),
            }
        }
        fn expr(&mut self, e: &mut HirExpr) {
            match &mut e.kind {
                HirExprKind::Ident { name, .. } => self.escape(name),
                HirExprKind::Call { callee, args } => {
                    match Self::ident(callee) {
                        Some(n) => self.plain_use(&n),
                        None => self.expr(callee),
                    }
                    args.iter_mut().for_each(|a| self.expr(a));
                }
                HirExprKind::Match { scrutinee, arms } => {
                    match Self::ident(scrutinee) {
                        Some(n) => self.plain_use(&n),
                        None => self.expr(scrutinee),
                    }
                    for arm in arms {
                        self.scopes.push(HashMap::new());
                        self.pat(&arm.pat);
                        self.stmts(&mut arm.body);
                        self.scopes.pop();
                    }
                }
                HirExprKind::PresenceMatch { bindings, some_block, none_block } => {
                    // shortcut: only a single-binding `if val` counts its bare-ident initializer as a scrutinee use (kept from the
                    // name-based analysis); a chained one escapes, which is safe, just not optimal. Relax with a test if it matters.
                    let single = bindings.tail.is_empty();
                    let mut bound = 0;
                    for b in std::iter::once(&mut *bindings.head).chain(&mut bindings.tail) {
                        match Self::ident(&b.value) {
                            Some(n) if single => self.plain_use(&n),
                            _ => self.expr(&mut b.value),
                        }
                        // A later initializer can use the names bound before it.
                        self.scopes.push(HashMap::from([(b.name.name.clone(), UNTRACKED)]));
                        bound += 1;
                    }
                    self.block(some_block);
                    (0..bound).for_each(|_| drop(self.scopes.pop()));
                    none_block.iter_mut().for_each(|b| self.block(b));
                }
                HirExprKind::Closure { params, body, captures, .. } => {
                    captures.iter().for_each(|c| self.escape(&c.name));
                    self.depth += 1;
                    self.scopes.push(params.iter().map(|p| (p.name.clone(), UNTRACKED)).collect());
                    self.stmts(body);
                    self.scopes.pop();
                    self.depth -= 1;
                }
                _ => e.children_mut().into_iter().for_each(|c| self.child(c)),
            }
        }
    }
    let mut walk = Walk { scopes: vec![HashMap::new()], decls: Vec::new(), depth: 0 };
    walk.stmts(&mut block.clone());
    // An alias is declared after its target, so a reverse pass sees every alias's verdict first.
    let mut safe = vec![false; walk.decls.len()];
    for d in (0..safe.len()).rev() {
        safe[d] = !walk.decls[d].escapes && walk.decls[d].aliases.iter().all(|&a| safe[a]);
    }
    (0..safe.len()).filter(|&d| safe[d]).map(|d| walk.decls[d].id).collect()
}

fn outer_hoists(block: &HirBlock, outer: &HashSet<String>, out: &mut HashMap<NodeId, Sink>) {
    let mut local = HashSet::new();
    for (index, stmt) in block.stmts.iter().enumerate() {
        if let (Some(name), HirStmt::VarDecl { value, .. }) = (hoist_target(stmt, block.stmts.get(index + 1), outer, &local), stmt) {
            out.insert(value.id, Sink::Outer(name));
        }
        match stmt {
            HirStmt::Block(inner) | HirStmt::MoveBlock { body: inner, .. } | HirStmt::For { body: inner, .. } | HirStmt::While { body: inner, .. } => {
                let mut nested = outer.clone();
                nested.extend(local.iter().cloned());
                outer_hoists(inner, &nested, out);
            }
            HirStmt::VarDecl { name, .. } => {
                local.insert(name.clone());
            }
            _ => {}
        }
    }
}

/// `val inner = <init>` immediately followed by `outer = move inner`, with `outer` already in scope.
fn hoist_target(decl: &HirStmt, next: Option<&HirStmt>, outer: &HashSet<String>, local: &HashSet<String>) -> Option<String> {
    let HirStmt::VarDecl { name: inner, value, .. } = decl else { return None };
    let HirStmt::Assign { target: HirAssignTarget::Name { name: outer_name }, value: rhs } = next? else { return None };
    if !value_may_hoist(value) || !assign_moves_ident(rhs, inner) {
        return None;
    }
    (outer.contains(outer_name) || local.contains(outer_name)).then(|| outer_name.clone())
}

fn value_may_hoist(value: &HirExpr) -> bool {
    matches!(
        value.kind,
        HirExprKind::Str { .. } | HirExprKind::Call { .. } | HirExprKind::ObjectConstruct { .. } | HirExprKind::EnumConstruct { .. }
    )
}

fn assign_moves_ident(value: &HirExpr, name: &str) -> bool {
    matches!(&value.kind, HirExprKind::Ident { name: rhs, use_kind: UseKind::Move } if rhs == name)
}

/// A `val` stored in (or returned as) any `return` of the function, at any depth, is allocated in the result sink, so
/// it outlives the function with its owner. Declarations inside loop bodies are skipped.
fn result_hoists(body: &HirBlock, tcx: &TyCtx, out: &mut HashMap<NodeId, Sink>) {
    let mut returns = Vec::new();
    collect_returns(body, &mut returns);
    let mut decls = Vec::new();
    collect_decls(body, &mut decls);
    // Locals declared in this body that actually hold a callable (or an object/call wrapping one).
    // Only these are hoisted through non-callable `Call` arguments, leaving plain data arguments like
    // `Node` in `return wrap(n)` to the memory planner's existing promotion rules.
    let mut callable_locals = BTreeSet::new();
    loop {
        let mut changed = false;
        for (name, value) in &decls {
            if callable_locals.contains(name) {
                continue;
            }
            if tcx.is_callable(value.ty) || expr_mentions_callable(value, tcx, &callable_locals) {
                changed |= callable_locals.insert(name.clone());
            }
        }
        if !changed {
            break;
        }
    }
    let mut used = BTreeSet::new();
    let mut trace_calls = BTreeSet::new();
    let mut tails: Vec<&HirExpr> = Vec::new();
    for ret in &returns {
        collect_result_tails(tcx, ret, &mut tails);
    }
    let record_tail = |t: &HirExpr, used: &mut BTreeSet<String>, trace_calls: &mut BTreeSet<String>| -> bool {
        let mut changed = false;
        if let HirExprKind::Ident { name, .. } = &t.kind {
            if decls.iter().any(|(n, v)| n == name && is_result_construct(tcx, v)) {
                changed |= used.insert(name.clone());
            } else if tcx.is_callable(t.ty) || callable_locals.contains(name) {
                changed |= trace_calls.insert(name.clone());
            }
        } else {
            let mut add = BTreeSet::new();
            seed_tail_rec(t, tcx, &callable_locals, &mut add);
            for n in add {
                changed |= used.insert(n);
            }
        }
        changed
    };
    for ret in &tails {
        // Only a construct: a call's result may own bytes (a `String?`) that this does not move.
        record_tail(ret, &mut used, &mut trace_calls);
    }
    let mut vec_pushes = Vec::new();
    collect_vec_pushes(body, tcx, &mut vec_pushes);
    loop {
        let mut changed = false;
        for (recv, args) in &vec_pushes {
            if used.contains(recv) {
                for arg in *args {
                    let mut atails = Vec::new();
                    collect_result_tails(tcx, arg, &mut atails);
                    for at in atails {
                        // Only trace values that actually carry a callable so plain Vec elements
                        // (scalars, copied Strings, managed refs, or plain records like `Row(s)` behind `if`)
                        // are not hoisted blindly into the caller's result arena.
                        if !expr_mentions_callable(at, tcx, &callable_locals) {
                            continue;
                        }
                        changed |= record_tail(at, &mut used, &mut trace_calls);
                    }
                }
            }
        }
        for (name, value) in &decls {
            if used.contains(name) {
                let mut vtails = Vec::new();
                collect_result_tails(tcx, value, &mut vtails);
                let mut add = BTreeSet::new();
                for vt in vtails {
                    if let HirExprKind::Ident { name: inner, .. } = &vt.kind {
                        add.insert(inner.clone());
                    } else {
                        seed_tail_rec(vt, tcx, &callable_locals, &mut add);
                    }
                }
                for n in add {
                    changed |= used.insert(n);
                }
            } else if trace_calls.contains(name) {
                let mut vtails = Vec::new();
                collect_result_tails(tcx, value, &mut vtails);
                for vt in vtails {
                    changed |= record_tail(vt, &mut used, &mut trace_calls);
                }
            }
        }
        if !changed {
            break;
        }
    }
    let used_vec: Vec<String> = used.into_iter().collect();
    mark_decls(body, tcx, &used_vec, false, out);
}

fn can_hold_object(tcx: &TyCtx, ty: crate::ty::TyId) -> bool {
    let mut inner = tcx.deref_ty(ty);
    while let crate::ty::TyData::ArenaRef(t) | crate::ty::TyData::AdapRef(t) = tcx.data(tcx.base(inner)) {
        inner = *t;
    }
    !is_copied_closure_capture(tcx, inner) && (tcx.record_def(inner).is_some() || tcx.enum_args(inner).is_some())
}

fn expr_mentions_callable(e: &HirExpr, tcx: &TyCtx, callable_locals: &BTreeSet<String>) -> bool {
    if tcx.is_callable(e.ty) {
        return true;
    }
    match &e.kind {
        HirExprKind::Ident { name, .. } => callable_locals.contains(name),
        HirExprKind::MakeClosure { .. } | HirExprKind::Closure { .. } => true,
        HirExprKind::ObjectConstruct { fields, .. } | HirExprKind::EnumConstruct { fields, .. } => {
            fields.iter().any(|f| expr_mentions_callable(f, tcx, callable_locals))
        }
        HirExprKind::Some(inner)
        | HirExprKind::RefCreate(inner)
        | HirExprKind::ArenaToRef(inner)
        | HirExprKind::RefToArena(inner)
        | HirExprKind::Unary { expr: inner, .. } => {
            expr_mentions_callable(inner, tcx, callable_locals)
        }
        HirExprKind::Call { args, .. } => can_hold_object(tcx, e.ty) && args.iter().any(|a| expr_mentions_callable(a, tcx, callable_locals)),
        HirExprKind::Binary { op: crate::ast::BinOp::Elvis, lhs, rhs } => {
            expr_mentions_callable(lhs, tcx, callable_locals) || expr_mentions_callable(rhs, tcx, callable_locals)
        }
        HirExprKind::If { then_block, else_block, .. } => {
            std::iter::once(then_block).chain(else_block.iter()).any(|b| {
                matches!(b.stmts.last(), Some(HirStmt::Expr(t)) if expr_mentions_callable(t, tcx, callable_locals))
            })
        }
        HirExprKind::Match { arms, .. } => arms.iter().any(|arm| {
            matches!(arm.body.stmts.last(), Some(HirStmt::Expr(t)) if expr_mentions_callable(t, tcx, callable_locals))
        }),
        HirExprKind::PresenceMatch { some_block, none_block, .. } => {
            std::iter::once(some_block).chain(none_block.iter()).any(|b| {
                matches!(b.stmts.last(), Some(HirStmt::Expr(t)) if expr_mentions_callable(t, tcx, callable_locals))
            })
        }
        _ => false,
    }
}

/// Captures that `Rvalue::Closure` always copies via `materialize`/`copy_into`, so hoisting them into `ResultSink`
/// would only allocate them twice in the caller's arena.
fn is_copied_closure_capture(tcx: &TyCtx, ty: crate::ty::TyId) -> bool {
    tcx.is_string(ty)
        || tcx.is_array(ty)
        || (tcx.is_nullable(ty)
            && tcx.enum_args(ty).and_then(|(_, a)| a.first()).is_some_and(|&inner| tcx.is_string(inner) || tcx.is_array(inner)))
}

fn seed_tail_rec(ret: &HirExpr, tcx: &TyCtx, callable_locals: &BTreeSet<String>, used: &mut BTreeSet<String>) {
    match &ret.kind {
        HirExprKind::RefCreate(inner) | HirExprKind::ArenaToRef(inner) | HirExprKind::RefToArena(inner) => {
            seed_tail_rec(inner, tcx, callable_locals, used);
        }
        HirExprKind::ObjectConstruct { fields, .. } | HirExprKind::EnumConstruct { fields, .. } => {
            collect_idents_set(fields, tcx, callable_locals, used);
        }
        HirExprKind::MakeClosure { captures, .. } => {
            for cap in captures {
                if !is_copied_closure_capture(tcx, cap.ty) {
                    collect_idents_set(std::slice::from_ref(cap), tcx, callable_locals, used);
                }
            }
        }
        HirExprKind::Closure { captures, .. } => {
            for cap in captures {
                if !is_copied_closure_capture(tcx, cap.ty) {
                    used.insert(cap.name.clone());
                }
            }
        }
        HirExprKind::Call { args, .. } if tcx.is_callable(ret.ty) || (can_hold_object(tcx, ret.ty) && expr_mentions_callable(ret, tcx, callable_locals)) => {
            for arg in args {
                if tcx.is_callable(ret.ty) || expr_mentions_callable(arg, tcx, callable_locals) {
                    collect_idents_set(std::slice::from_ref(arg), tcx, callable_locals, used);
                }
            }
        }
        _ => {}
    }
}

/// Collects `(vec_name, args)` for `Vec.push` / `Vec.set` calls so captures pushed into a
/// returned `Vec` are hoisted into `ResultSink` together with the vector's closures.
fn collect_vec_pushes<'a>(block: &'a HirBlock, tcx: &TyCtx, out: &mut Vec<(String, &'a [HirExpr])>) {
    for stmt in &block.stmts {
        if let HirStmt::Expr(e) = stmt {
            if let HirExprKind::Call { callee, args } = &e.kind {
                let is_store = callee.direct_callee().is_some_and(|name| matches!(name, "push" | "set") || name.starts_with("Vec.push") || name.starts_with("Vec.set"));
                if is_store && args.len() > 1 {
                    let recv = match &args[0].kind {
                        HirExprKind::Unary { expr, .. } => expr.as_ref(),
                        _ => &args[0],
                    };
                    if let HirExprKind::Ident { name: vname, .. } = &recv.kind {
                        if tcx.is_vec(tcx.deref_ty(recv.ty)) {
                            out.push((vname.clone(), &args[1..]));
                        }
                    }
                }
            }
        }
        for inner in nested_blocks(stmt) {
            collect_vec_pushes(inner, tcx, out);
        }
    }
}

/// A reference read out of an `Option` by `!!` or `?:` is a lease of its own, so the `Option` is no part of the result.
fn collect_result_tails<'a>(tcx: &TyCtx, expr: &'a HirExpr, out: &mut Vec<&'a HirExpr>) {
    let mut raw = Vec::new();
    value_tails_through(expr, &mut raw, &|whole, operand| tcx.is_managed_ref(operand.ty) || !tcx.is_managed_ref(whole.ty));
    for t in raw {
        if let HirExprKind::Some(inner) = &t.kind {
            out.push(t);
            collect_result_tails(tcx, inner, out);
        } else {
            out.push(t);
        }
    }
}

fn is_result_construct(tcx: &TyCtx, expr: &HirExpr) -> bool {
    let mut tails = Vec::new();
    collect_result_tails(tcx, expr, &mut tails);
    tails.into_iter().any(|t| {
        matches!(
            t.kind,
            HirExprKind::ObjectConstruct { .. }
                | HirExprKind::EnumConstruct { .. }
                | HirExprKind::MakeClosure { .. }
                | HirExprKind::Some(_)
        ) || is_vec_factory_call(tcx, t)
    })
}

/// A declaration inside a loop body is left alone: hoisting would allocate in the caller's arena on every iteration and
/// never free it.
fn mark_decls(block: &HirBlock, tcx: &TyCtx, used: &[String], in_loop: bool, out: &mut HashMap<NodeId, Sink>) {
    for stmt in &block.stmts {
        match stmt {
            HirStmt::VarDecl { name, value, .. } => {
                let constructs = matches!(value.kind, HirExprKind::Call { .. }) || is_result_construct(tcx, value);
                if constructs && !in_loop && used.contains(name) {
                    out.entry(value.id).or_insert(Sink::Result);
                }
            }
            HirStmt::Block(b) | HirStmt::MoveBlock { body: b, .. } => mark_decls(b, tcx, used, in_loop, out),
            HirStmt::For { body: b, .. } | HirStmt::While { body: b, .. } => mark_decls(b, tcx, used, true, out),
            HirStmt::Expr(e) => expr_blocks(e).into_iter().for_each(|b| mark_decls(b, tcx, used, in_loop, out)),
            _ => {}
        }
    }
}

/// `vecNew()` / `vecWithCapacity(n)`: a construct for `result_hoists` (the vector is allocated where it is declared).
fn is_vec_factory_call(tcx: &TyCtx, e: &HirExpr) -> bool {
    matches!(&e.kind, HirExprKind::Call { callee, .. } if callee.direct_callee().is_some_and(|name| super::expr::is_vec_factory_call_of(tcx, name, e.ty)))
}

pub(crate) fn nested_blocks(stmt: &HirStmt) -> Vec<&HirBlock> {
    match stmt {
        HirStmt::Block(b) | HirStmt::MoveBlock { body: b, .. } | HirStmt::For { body: b, .. } | HirStmt::While { body: b, .. } => vec![b],
        HirStmt::Expr(e) => expr_blocks(e),
        _ => vec![],
    }
}

pub(crate) fn expr_blocks(e: &crate::hir::HirExpr) -> Vec<&HirBlock> {
    match &e.kind {
        HirExprKind::If { then_block, else_block, .. } => std::iter::once(then_block).chain(else_block.iter()).collect(),
        HirExprKind::Match { arms, .. } => arms.iter().map(|arm| &arm.body).collect(),
        HirExprKind::PresenceMatch { some_block, none_block, .. } => std::iter::once(some_block).chain(none_block.iter()).collect(),
        _ => vec![],
    }
}

pub(crate) fn collect_returns<'a>(block: &'a HirBlock, out: &mut Vec<&'a crate::hir::HirExpr>) {
    for stmt in &block.stmts {
        if let HirStmt::Return { value: Some(v) } = stmt {
            out.push(v);
        }
        for inner in nested_blocks(stmt) {
            collect_returns(inner, out);
        }
    }
}

pub(crate) fn collect_decls<'a>(block: &'a HirBlock, out: &mut Vec<(String, &'a crate::hir::HirExpr)>) {
    for stmt in &block.stmts {
        if let HirStmt::VarDecl { name, value, .. } = stmt {
            out.push((name.clone(), value));
        }
        for inner in nested_blocks(stmt) {
            collect_decls(inner, out);
        }
    }
}

/// The expressions a returned value can actually be: itself, or for an `if`/`when`/`if val`,
/// Elvis (`?:`), or `!!`, the tail expressions recursively. `return if (f) { A(p) } else { A(q) }`
/// stores `p` or `q`; `return o ?: A(P(17))` may return `o` or `A(P(17))`.
pub(crate) fn value_tails<'a>(expr: &'a crate::hir::HirExpr, out: &mut Vec<&'a crate::hir::HirExpr>) {
    value_tails_through(expr, out, &|_, _| true)
}

/// [`value_tails`] that goes into the operand of `!!`, or the left side of `?:`, only where `through(whole, operand)` says so.
fn value_tails_through<'a>(expr: &'a HirExpr, out: &mut Vec<&'a HirExpr>, through: &dyn Fn(&HirExpr, &HirExpr) -> bool) {
    match &expr.kind {
        HirExprKind::If { then_block, else_block, .. } => {
            for block in std::iter::once(then_block).chain(else_block.iter()) {
                if let Some(HirStmt::Expr(tail)) = block.stmts.last() {
                    value_tails_through(tail, out, through);
                }
            }
        }
        HirExprKind::Match { arms, .. } => {
            for arm in arms {
                if let Some(HirStmt::Expr(tail)) = arm.body.stmts.last() {
                    value_tails_through(tail, out, through);
                }
            }
        }
        HirExprKind::PresenceMatch { some_block, none_block, .. } => {
            for block in std::iter::once(some_block).chain(none_block.iter()) {
                if let Some(HirStmt::Expr(tail)) = block.stmts.last() {
                    value_tails_through(tail, out, through);
                }
            }
        }
        HirExprKind::Binary { op: crate::ast::BinOp::Elvis, lhs, rhs } => {
            if through(expr, lhs) {
                value_tails_through(lhs, out, through);
            }
            value_tails_through(rhs, out, through);
        }
        HirExprKind::Unary { op: crate::ast::UnaryOp::NotNullAssert, expr: operand } => {
            if through(expr, operand) {
                value_tails_through(operand, out, through);
            }
        }
        _ => out.push(expr),
    }
}

fn collect_idents_set(fields: &[crate::hir::HirExpr], tcx: &TyCtx, callable_locals: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    for field in fields {
        match &field.kind {
            HirExprKind::Ident { name, .. } => {
                out.insert(name.clone());
            }
            HirExprKind::ObjectConstruct { fields, .. } | HirExprKind::EnumConstruct { fields, .. } => {
                collect_idents_set(fields, tcx, callable_locals, out)
            }
            HirExprKind::Some(inner)
            | HirExprKind::RefCreate(inner)
            | HirExprKind::ArenaToRef(inner)
            | HirExprKind::RefToArena(inner) => collect_idents_set(std::slice::from_ref(inner.as_ref()), tcx, callable_locals, out),
            HirExprKind::MakeClosure { captures, .. } => {
                for cap in captures {
                    if !is_copied_closure_capture(tcx, cap.ty) {
                        collect_idents_set(std::slice::from_ref(cap), tcx, callable_locals, out);
                    }
                }
            }
            HirExprKind::Closure { captures, .. } => {
                for cap in captures {
                    if !is_copied_closure_capture(tcx, cap.ty) {
                        out.insert(cap.name.clone());
                    }
                }
            }
            HirExprKind::Call { args, .. } if tcx.is_callable(field.ty) || expr_mentions_callable(field, tcx, callable_locals) => {
                for arg in args {
                    if tcx.is_callable(field.ty) || expr_mentions_callable(arg, tcx, callable_locals) {
                        collect_idents_set(std::slice::from_ref(arg), tcx, callable_locals, out);
                    }
                }
            }
            // `local.n` stored in the result still points into `local`'s arena.
            // Only when the field is itself an object handle: a scalar read copies the value.
            HirExprKind::ObjectField { receiver, .. } | HirExprKind::Field { receiver, .. }
                if tcx.holds_object(field.ty) =>
            {
                collect_idents_set(std::slice::from_ref(receiver.as_ref()), tcx, callable_locals, out)
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono_fn(src: &str, name: &str) -> (HirFunction, TyCtx) {
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize_unchecked(&hir, &mut checked.tcx, &report).unwrap();
        let func = mono.hir.functions.into_iter().find(|f| f.name == name).unwrap();
        (func, checked.tcx)
    }

    fn decl_value_id(func: &HirFunction, name: &str) -> NodeId {
        let mut decls = Vec::new();
        collect_decls(&func.body, &mut decls);
        decls.into_iter().find(|(n, _)| n == name).map(|(_, v)| v.id).unwrap()
    }

    /// Rewrites the last argument of the first `Vec.push` / `Vec.set` statement in `func` to `new_arg`.
    fn rewrite_vec_store_arg(func: &mut HirFunction, method_prefix: &str, new_arg: HirExpr) {
        for stmt in &mut func.body.stmts {
            if let HirStmt::Expr(HirExpr { kind: HirExprKind::Call { callee, args }, .. }) = stmt {
                if matches!(&callee.kind, HirExprKind::Ident { name, .. } if name.starts_with(method_prefix)) {
                    *args.last_mut().unwrap() = new_arg;
                    return;
                }
            }
        }
        panic!("no call starting with {method_prefix} in {}", func.name);
    }

    fn ident_expr(name: &str, ty: crate::ty::TyId, id: u32) -> HirExpr {
        HirExpr { kind: HirExprKind::Ident { name: name.to_string(), use_kind: UseKind::Move }, ty, span: None, id: NodeId::synthetic(id) }
    }

    #[test]
    fn vec_store_traces_ident_alias_call_and_wrapper_without_blind_hoisting() {
        let base_src = r#"
class P { v: i32 }
class Q { v: i32 }
fun mk_cl(p: P): () -> i32 { return move (p) { -> p.v } }
fun mk(): Vec<() -> i32> {
    val p = P(7)
    val q = Q(99)
    val g: () -> i32 = move (p) { -> p.v }
    val g2 = move g
    var v: Vec<() -> i32> = vecNew()
    v.push({ -> 0 })
    println(q.v)
    return v
}
"#;
        // 1. Local closure variable passed by Ident to Vec.push.
        let (mut f, tcx) = mono_fn(base_src, "mk");
        let p_id = decl_value_id(&f, "p");
        let q_id = decl_value_id(&f, "q");
        let g_id = decl_value_id(&f, "g");
        let g_ty = {
            let mut decls = Vec::new();
            collect_decls(&f.body, &mut decls);
            decls.into_iter().find(|(n, _)| n == "g").unwrap().1.ty
        };
        rewrite_vec_store_arg(&mut f, "Vec.push", ident_expr("g", g_ty, 9001));
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&p_id), Some(&Sink::Result), "capture p of pushed local closure must hoist");
        assert_eq!(sinks.get(&g_id), Some(&Sink::Result), "pushed local closure must hoist");
        assert_eq!(sinks.get(&q_id), None, "unrelated q must not hoist");

        // 2. Alias of local closure passed by Ident to Vec.push.
        let (mut f, tcx) = mono_fn(base_src, "mk");
        let p_id = decl_value_id(&f, "p");
        let q_id = decl_value_id(&f, "q");
        let g_id = decl_value_id(&f, "g");
        rewrite_vec_store_arg(&mut f, "Vec.push", ident_expr("g2", g_ty, 9002));
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&p_id), Some(&Sink::Result), "capture p of aliased closure must hoist");
        assert_eq!(sinks.get(&g_id), Some(&Sink::Result), "original closure g behind alias must hoist");
        assert_eq!(sinks.get(&q_id), None, "unrelated q must not hoist");

        // 3. Local closure variable passed by Ident to Vec.set.
        let set_src = r#"
class P { v: i32 }
class Q { v: i32 }
fun mk(): Vec<() -> i32> {
    val p = P(7)
    val q = Q(99)
    val g: () -> i32 = move (p) { -> p.v }
    var v: Vec<() -> i32> = vecNew()
    v.push({ -> 0 })
    v.set(0, { -> 0 })
    println(q.v)
    return v
}
"#;
        let (mut f, tcx) = mono_fn(set_src, "mk");
        let p_id = decl_value_id(&f, "p");
        let q_id = decl_value_id(&f, "q");
        let g_id = decl_value_id(&f, "g");
        rewrite_vec_store_arg(&mut f, "Vec.set", ident_expr("g", g_ty, 9003));
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&p_id), Some(&Sink::Result), "capture p of Vec.set local closure must hoist");
        assert_eq!(sinks.get(&g_id), Some(&Sink::Result), "Vec.set local closure must hoist");
        assert_eq!(sinks.get(&q_id), None, "unrelated q must not hoist");

        // 4. Function call returning a closure passed directly and via local variable.
        let call_src = r#"
class P { v: i32 }
class Q { v: i32 }
fun mk_cl(p: P): () -> i32 { return move (p) { -> p.v } }
fun mk(): Vec<() -> i32> {
    val p = P(7)
    val q = Q(99)
    val gc = mk_cl(p)
    var v: Vec<() -> i32> = vecNew()
    v.push({ -> 0 })
    println(q.v)
    return v
}
"#;
        let (mut f, tcx) = mono_fn(call_src, "mk");
        let p_id = decl_value_id(&f, "p");
        let q_id = decl_value_id(&f, "q");
        let gc_expr = {
            let mut decls = Vec::new();
            collect_decls(&f.body, &mut decls);
            decls.into_iter().find(|(n, _)| n == "gc").unwrap().1.clone()
        };
        rewrite_vec_store_arg(&mut f, "Vec.push", ident_expr("gc", gc_expr.ty, 9004));
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&p_id), Some(&Sink::Result), "capture p of call-returned local gc must hoist");
        assert_eq!(sinks.get(&q_id), None, "unrelated q must not hoist");

        let (mut f, tcx) = mono_fn(call_src, "mk");
        let p_id = decl_value_id(&f, "p");
        let q_id = decl_value_id(&f, "q");
        rewrite_vec_store_arg(&mut f, "Vec.push", gc_expr.clone());
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&p_id), Some(&Sink::Result), "capture p of direct call result must hoist");
        assert_eq!(sinks.get(&q_id), None, "unrelated q must not hoist");

        // 5. `if` wrapper containing a closure local passed to Vec.push.
        let (mut f, tcx) = mono_fn(base_src, "mk");
        let p_id = decl_value_id(&f, "p");
        let q_id = decl_value_id(&f, "q");
        let g_id = decl_value_id(&f, "g");
        let wrapper = HirExpr {
            kind: HirExprKind::If {
                cond: Box::new(HirExpr { kind: HirExprKind::Bool { value: true }, ty: g_ty, span: None, id: NodeId::synthetic(9005) }),
                then_block: HirBlock {
                    stmts: vec![HirStmt::Expr(ident_expr("g", g_ty, 9006))],
                    span: None,
                    statement_spans: vec![],
                    unsafe_: false,
                },
                else_block: Some(HirBlock {
                    stmts: vec![HirStmt::Expr(ident_expr("missing", g_ty, 9007))],
                    span: None,
                    statement_spans: vec![],
                    unsafe_: false,
                }),
            },
            ty: g_ty,
            span: None,
            id: NodeId::synthetic(9008),
        };
        rewrite_vec_store_arg(&mut f, "Vec.push", wrapper);
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&p_id), Some(&Sink::Result), "capture p inside if-wrapped closure must hoist");
        assert_eq!(sinks.get(&g_id), Some(&Sink::Result), "closure g inside if wrapper must hoist");
        assert_eq!(sinks.get(&q_id), None, "unrelated q must not hoist");

        // 6. Copied String capture inside a pushed local closure must NOT be hoisted (avoids double allocation).
        let str_cap_src = r#"
fun mk_s(): String { return "hello" }
fun use_s(x: String): i32 { return 1 }
fun mk(): Vec<() -> i32> {
    val s = mk_s()
    val g: () -> i32 = move (s) { -> use_s(s) }
    var v: Vec<() -> i32> = vecNew()
    v.push({ -> 0 })
    return v
}
"#;
        let (mut f, tcx) = mono_fn(str_cap_src, "mk");
        let s_id = decl_value_id(&f, "s");
        rewrite_vec_store_arg(&mut f, "Vec.push", ident_expr("g", g_ty, 9009));
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&s_id), None, "copied String capture must not be hoisted");

        // 7. Plain non-callable Vec elements (String, ArenaRef<P>) are NOT hoisted by Vec.push.
        let ref_src = r#"
class P { v: i32 }
fun mk(): Vec<ArenaRef<P>> {
    val p: ArenaRef<P> = P(7)
    var v: Vec<ArenaRef<P>> = vecNew()
    v.push(p)
    return v
}
"#;
        let (f, tcx) = mono_fn(ref_src, "mk");
        let p_id = decl_value_id(&f, "p");
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&p_id), None, "ArenaRef element in Vec.push must not be blindly hoisted by sinks");

        let str_src = r#"
fun mk(): Vec<String> {
    val s = "hello"
    var v: Vec<String> = vecNew()
    v.push(s)
    return v
}
"#;
        let (f, tcx) = mono_fn(str_src, "mk");
        let s_id = decl_value_id(&f, "s");
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&s_id), None, "String element in Vec.push must not be blindly hoisted by sinks");

        // 8. Non-returned Vec must NOT hoist pushed closures or their captures.
        let unret_src = r#"
class P { v: i32 }
fun mk(): i32 {
    val p = P(7)
    val g: () -> i32 = move (p) { -> p.v }
    var v: Vec<() -> i32> = vecNew()
    v.push({ -> 0 })
    return 0
}
"#;
        let (mut f, tcx) = mono_fn(unret_src, "mk");
        let p_id = decl_value_id(&f, "p");
        let g_id = decl_value_id(&f, "g");
        rewrite_vec_store_arg(&mut f, "Vec.push", ident_expr("g", g_ty, 9010));
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&p_id), None, "unreturned Vec must not hoist capture p");
        assert_eq!(sinks.get(&g_id), None, "unreturned Vec must not hoist closure g");

        // 9. Plain record constructed behind `if` (`if (true) { Row(s) } else { Row(s) }`) passed to
        //    `Vec.push` must NOT hoist the copied `String` buffer `s` into `ResultSink`.
        let row_src = r#"
class Row { name: String }
fun mk_s(): String { return "hello" }
fun mk(): Vec<() -> i32> {
    val s = mk_s()
    val r = Row(s)
    var v: Vec<() -> i32> = vecNew()
    v.push({ -> 0 })
    println(r.name)
    return v
}
"#;
        let (mut f, tcx) = mono_fn(row_src, "mk");
        let s_id = decl_value_id(&f, "s");
        let r_expr = {
            let mut decls = Vec::new();
            collect_decls(&f.body, &mut decls);
            decls.into_iter().find(|(n, _)| n == "r").unwrap().1.clone()
        };
        let row_if = HirExpr {
            kind: HirExprKind::If {
                cond: Box::new(HirExpr { kind: HirExprKind::Bool { value: true }, ty: r_expr.ty, span: None, id: NodeId::synthetic(9011) }),
                then_block: HirBlock {
                    stmts: vec![HirStmt::Expr(r_expr.clone())],
                    span: None,
                    statement_spans: vec![],
                    unsafe_: false,
                },
                else_block: Some(HirBlock {
                    stmts: vec![HirStmt::Expr(r_expr.clone())],
                    span: None,
                    statement_spans: vec![],
                    unsafe_: false,
                }),
            },
            ty: r_expr.ty,
            span: None,
            id: NodeId::synthetic(9012),
        };
        rewrite_vec_store_arg(&mut f, "Vec.push", row_if);
        let sinks = decl_sinks(&f, &tcx);
        assert_eq!(sinks.get(&s_id), None, "plain Row(s) behind `if` in Vec.push must not hoist s");
    }
}

