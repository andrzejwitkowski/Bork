//! What a closure body captures and how it uses it (RFC 0007): the capture list and the kind
//! (`Fn` reads, `FnMut` also assigns, `FnOnce` also moves a capture out).

use std::collections::{BTreeSet, HashSet};

use crate::hir::{HirAssignTarget, HirBlock, HirExpr, HirExprKind, HirParam, HirPat, HirPatKind, HirStmt, UseKind};
use crate::ty::{ClosureKind, TyId};

#[derive(Default)]
struct Scan<'a> {
    /// Whether a receiver type is the prelude's `Vec`: only its mutating methods write what they borrow.
    is_vec: Option<&'a dyn Fn(TyId) -> bool>,
    /// What calling a value of a type asks of its owner, and what of that decides how the owner is captured (`TyCtx::closure_capture_kind`).
    call_kinds: Option<&'a dyn Fn(TyId) -> (ClosureKind, ClosureKind)>,
    declared: HashSet<String>,
    /// Every name read or written.
    used: BTreeSet<String>,
    assigned: HashSet<String>,
    /// Names moved out, with the moved value's type.
    moved: Vec<(String, TyId)>,
    /// Names a `move (..)` block inside the body moves in on entry, which the scan of its body does not show.
    block_moved: Vec<String>,
    /// Names called as a local callable value, calling it is as strong as its kind.
    called: Vec<String>,
    /// Names whose closure, or the closure in a field of which, is an `FnOnce` and is called.
    used_up: HashSet<String>,
    /// `val alias = captured`: calling the alias calls the captured value.
    aliases: std::collections::HashMap<String, String>,
}

/// Names the closure uses from outside (`outer_ty` gives the type of a binding outside it, `None`
/// for any other name), in name order, the strongest kind its body needs, and the kind that decides how it takes its captures.
///
/// The last two differ only where the closure uses up an `FnOnce` held by a field: that makes it an `FnOnce` for everybody who calls it, but an `FnOnce` has copies of its
/// captures today, and what it writes to them is lost (#558). So the captures are taken as if the call were not there.
// shortcut: a stand-in for a way to capture each variable. Goes with #558: then the kind says how often the closure may be called and nothing else.
pub(super) fn analyze(params: &[HirParam], body: &HirBlock, outer_ty: impl Fn(&str) -> Option<TyId>, is_copy: impl Fn(TyId) -> bool, call_kinds: impl Fn(TyId) -> (ClosureKind, ClosureKind), is_vec: impl Fn(TyId) -> bool) -> (Vec<(String, TyId)>, ClosureKind, ClosureKind) {
    let mut scan = Scan { is_vec: Some(&is_vec), call_kinds: Some(&call_kinds), ..Scan::default() };
    scan.declared.extend(params.iter().map(|p| p.name.clone()));
    scan.block(body);
    for name in std::mem::take(&mut scan.block_moved) {
        if let Some(ty) = outer_ty(&name) {
            scan.moved.push((name, ty));
        }
    }
    // The call node carries a plain `Fn` function type; the binding holds the real kind: a closure type, a `Func` written with `FnMut`/`FnOnce`, or a bounded parameter.
    for name in std::mem::take(&mut scan.called) {
        let Some(ty) = outer_ty(&name) else { continue };
        let (kind, capture_kind) = call_kinds(ty);
        if kind == ClosureKind::FnOnce {
            scan.used_up.insert(name.clone());
        }
        match capture_kind {
            ClosureKind::Fn => {}
            ClosureKind::FnMut => {
                scan.assigned.insert(name);
            }
            ClosureKind::FnOnce => scan.moved.push((name, ty)),
        }
    }
    let captures: Vec<(String, TyId)> = scan
        .used
        .iter()
        .filter_map(|name| Some((name.clone(), outer_ty(name)?)))
        .collect();
    let captured = |name: &String| captures.iter().any(|(c, _)| c == name);
    // Moving a Copy value out of its binding only copies it, which is a read.
    let capture_kind = if scan.moved.iter().any(|(n, t)| captured(n) && !is_copy(*t)) {
        ClosureKind::FnOnce
    } else if scan.assigned.iter().any(captured) {
        ClosureKind::FnMut
    } else {
        ClosureKind::Fn
    };
    let kind = if scan.used_up.iter().any(captured) { ClosureKind::FnOnce } else { capture_kind };
    (captures, kind, capture_kind)
}

/// The name at the start of a path of fields.
fn root(e: &HirExpr) -> Option<&str> {
    match &e.kind {
        HirExprKind::Ident { name, .. } => Some(name),
        HirExprKind::ObjectField { receiver, .. } | HirExprKind::Field { receiver, .. } => root(receiver),
        _ => None,
    }
}

impl Scan<'_> {
    fn block(&mut self, b: &HirBlock) {
        // Names declared inside a block go out of scope with it, so an outer name or alias it shadowed is back.
        let (declared, aliases) = (self.declared.clone(), self.aliases.clone());
        b.stmts.iter().for_each(|s| self.stmt(s));
        (self.declared, self.aliases) = (declared, aliases);
    }

    fn stmt(&mut self, s: &HirStmt) {
        match s {
            HirStmt::Return { value } => value.iter().for_each(|v| self.expr(v)),
            HirStmt::Block(inner) => self.block(inner),
            HirStmt::MoveBlock { captures, body } => {
                for name in captures.iter().flatten() {
                    if self.note(name) {
                        self.block_moved.push(name.clone());
                    }
                }
                let outer = std::mem::take(&mut self.used);
                self.block(body);
                // An omitted list moves in every outer name the body uses (sema's `resolve_move_captures`).
                if captures.is_none() {
                    self.block_moved.extend(self.used.iter().cloned());
                }
                self.used.extend(outer);
            }
            HirStmt::VarDecl { name, value, .. } => {
                self.expr(value);
                let alias = match &value.kind {
                    HirExprKind::Ident { name: from, .. } if !self.declared.contains(from) => Some(from.clone()),
                    _ => None,
                };
                self.declared.insert(name.clone());
                match alias {
                    Some(from) => self.aliases.insert(name.clone(), from),
                    None => self.aliases.remove(name),
                };
            }
            HirStmt::Expr(value) => self.expr(value),
            HirStmt::Assign { target, value } => {
                match target {
                    HirAssignTarget::Name { name } => self.write(name),
                    HirAssignTarget::Index { name, index } => {
                        self.write(name);
                        self.expr(index);
                    }
                    // Storing into a field updates the object the receiver names.
                    HirAssignTarget::Field { receiver, .. } => {
                        self.expr(receiver);
                        self.write_root(receiver);
                    }
                }
                self.expr(value);
            }
            HirStmt::For { name, iter, body } => {
                self.expr(iter);
                let declared = self.declared.clone();
                self.declared.insert(name.clone());
                self.block(body);
                self.declared = declared;
            }
            HirStmt::While { cond, body } => {
                self.expr(cond);
                self.block(body);
            }
            HirStmt::Break { .. } | HirStmt::Continue { .. } => {}
        }
    }

    /// A use of `name` counts only while no declaration inside the closure shadows it.
    fn note(&mut self, name: &str) -> bool {
        let outer = !self.declared.contains(name);
        if outer {
            self.used.insert(name.to_string());
        }
        outer
    }

    fn write(&mut self, name: &str) {
        if self.note(name) {
            self.assigned.insert(name.to_string());
        }
    }

    fn write_root(&mut self, e: &HirExpr) {
        if let Some(name) = root(e) {
            self.write(name);
        }
    }

    fn pat(&mut self, p: &HirPat) {
        match &p.kind {
            HirPatKind::Bind { name, .. } => {
                self.declared.insert(name.name.clone());
            }
            HirPatKind::Variant { fields, .. } => fields.iter().for_each(|f| self.pat(f)),
            HirPatKind::Some(inner) => self.pat(inner),
            HirPatKind::Wildcard | HirPatKind::Lit(_) | HirPatKind::None => {}
        }
    }

    fn expr(&mut self, e: &HirExpr) {
        use HirExprKind as K;
        match &e.kind {
            K::Int { .. } | K::Float { .. } | K::Str { .. } | K::Bool { .. } | K::None => {}
            K::Ident { name, use_kind } => {
                if self.note(name) && matches!(use_kind, UseKind::Move | UseKind::Promote | UseKind::RefMove) {
                    self.moved.push((name.clone(), e.ty));
                }
            }
            K::ArrayLit { elements } => elements.iter().for_each(|x| self.expr(x)),
            K::Index { receiver, index, .. } => {
                self.expr(receiver);
                self.expr(index);
            }
            K::Slice { receiver, lo, hi } => {
                self.expr(receiver);
                self.expr(lo);
                self.expr(hi);
            }
            // `&rw x` hands out an editable borrow: the callee may write through it, so this is a write of `x`.
            K::Unary { op: crate::ast::UnaryOp::Borrow { rw: true }, expr: inner } => {
                self.expr(inner);
                self.write_root(inner);
            }
            K::Some(inner) | K::RefCreate(inner) | K::ArenaToRef(inner) | K::RefToArena(inner) | K::Unary { expr: inner, .. } => self.expr(inner),
            K::ObjectConstruct { fields, .. } | K::EnumConstruct { fields, .. } => fields.iter().for_each(|x| self.expr(x)),
            K::ObjectField { receiver, .. } | K::Field { receiver, .. } => self.expr(receiver),
            K::PresenceMatch { bindings, some_block, none_block } => {
                let declared = self.declared.clone();
                for b in bindings.iter() {
                    self.expr(&b.value);
                    self.declared.insert(b.name.name.clone());
                }
                self.block(some_block);
                self.declared = declared;
                none_block.iter().for_each(|b| self.block(b));
            }
            K::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for arm in arms {
                    let declared = self.declared.clone();
                    self.pat(&arm.pat);
                    self.block(&arm.body);
                    self.declared = declared;
                }
            }
            K::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            K::Call { callee, args } => {
                // A function called by its name is no use of a binding with that name (`Vec::<T>()` calls `vecNew`, whatever the scope has).
                if callee.direct_callee().is_none() {
                    self.expr(callee);
                }
                // A mutating `Vec` method writes the vector it borrows (`{ -> v.push(1) }` is an `FnMut`).
                if let (K::Ident { name, .. }, Some(receiver)) = (&callee.kind, args.first()) {
                    let target = match &receiver.kind {
                        K::Unary { expr, .. } => &**expr,
                        _ => receiver,
                    };
                    let is_vec = self.is_vec.is_some_and(|f| f(target.ty));
                    if is_vec && crate::mir::borrows::vec_method_name(name).is_some_and(crate::mir::borrows::vec_mutates) {
                        self.write_root(target);
                    }
                }
                // A closure held by a field belongs to the object: calling an `FnMut` writes the object, as an assignment to the field does, and calling an `FnOnce`
                // uses it up. The callee has the type of the field, so nothing is looked up.
                if let (K::ObjectField { .. }, Some(object), Some(kinds)) = (&callee.kind, root(callee), self.call_kinds) {
                    let (kind, capture_kind) = kinds(callee.ty);
                    if capture_kind == ClosureKind::FnMut {
                        self.write(object);
                    }
                    if kind == ClosureKind::FnOnce && self.note(object) {
                        self.used_up.insert(object.to_string());
                    }
                }
                if let K::Ident { name, use_kind: UseKind::Copy } = &callee.kind {
                    match self.aliases.get(name) {
                        Some(from) => self.called.push(from.clone()),
                        None if !self.declared.contains(name) => self.called.push(name.clone()),
                        None => {}
                    }
                }
                args.iter().for_each(|x| self.expr(x));
            }
            K::If { cond, then_block, else_block } => {
                self.expr(cond);
                self.block(then_block);
                else_block.iter().for_each(|b| self.block(b));
            }
            // A nested closure's captures are uses of this one as well; its own locals stay its own.
            K::MakeClosure { captures, .. } => captures.iter().for_each(|x| self.expr(x)),
            // Building a `move` closure moves its captures out of ours; what its body does then happens to its own copies.
            K::Closure { captures, is_move: true, .. } => {
                for c in captures {
                    if self.note(&c.name) {
                        self.moved.push((c.name.clone(), c.ty));
                    }
                }
            }
            // A plain closure works on our bindings: what its body does to one it does to ours. Its parameters and locals stay its own.
            K::Closure { params, body, .. } => {
                let (declared, aliases) = (self.declared.clone(), self.aliases.clone());
                self.declared.extend(params.iter().map(|p| p.name.clone()));
                params.iter().for_each(|p| drop(self.aliases.remove(&p.name)));
                self.block(body);
                (self.declared, self.aliases) = (declared, aliases);
            }
        }
    }
}
