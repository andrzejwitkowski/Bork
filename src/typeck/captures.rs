//! What a closure body captures and how it uses it (RFC 0007): the capture list, the call contract
//! (`Fn` reads, `FnMut` also assigns, `FnOnce` also moves a capture out or calls an `FnOnce`), and
//! the per-variable [`CaptureMode`] (D1).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::hir::{CaptureMode, HirAssignTarget, HirBlock, HirExpr, HirExprKind, HirParam, HirPat, HirPatKind, HirStmt, UseKind};
use crate::ty::{ClosureKind, TyId};

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct CaptureWork {
    pub visits: usize,
    pub declared_ops: usize,
    pub alias_ops: usize,
    pub undo_ops: usize,
}

#[cfg(test)]
thread_local! {
    pub(crate) static CAPTURE_WORK: std::cell::Cell<CaptureWork> = const {
        std::cell::Cell::new(CaptureWork { visits: 0, declared_ops: 0, alias_ops: 0, undo_ops: 0 })
    };
}

#[cfg(test)]
pub(crate) fn reset_capture_work() {
    CAPTURE_WORK.set(CaptureWork::default());
}

#[cfg(test)]
pub(crate) fn capture_work() -> CaptureWork {
    CAPTURE_WORK.get()
}

macro_rules! cap_count {
    ($field:ident) => {
        #[cfg(test)]
        {
            let mut w = CAPTURE_WORK.get();
            w.$field += 1;
            CAPTURE_WORK.set(w);
        }
    };
}

#[derive(Default)]
struct Scan<'a> {
    /// Whether a receiver type is the prelude's `Vec`: only its mutating methods write what they borrow.
    is_vec: Option<&'a dyn Fn(TyId) -> bool>,
    /// What calling a value of a type asks of its owner, and what of that decides how the owner is captured (`TyCtx::closure_capture_kind`).
    call_kinds: Option<&'a dyn Fn(TyId) -> (ClosureKind, ClosureKind)>,
    declared: HashSet<String>,
    /// Undo log for `declared`: names newly inserted at the current or inner scope.
    declared_undo: Vec<String>,
    /// Every name read or written.
    used: BTreeSet<String>,
    assigned: HashSet<String>,
    /// Names moved out, with the moved value's type.
    moved: Vec<(String, TyId)>,
    /// Names a `move (..)` block inside the body moves in on entry, which the scan of its body does not show.
    block_moved: Vec<String>,
    /// Nesting depth of `move { ... }` blocks with an omitted capture list.
    implicit_move_depth: usize,
    /// Names called as a local callable value; calling it is as strong as its kind.
    called: Vec<String>,
    /// Names whose closure, or the closure in a field of which, is an `FnOnce` and is called.
    used_up: HashSet<String>,
    /// `val alias = captured`: calling the alias calls the captured value.
    aliases: HashMap<String, String>,
    /// Undo log for `aliases`: previous entry before each insert or remove.
    alias_undo: Vec<(String, Option<String>)>,
}

/// Names the closure uses from outside (`outer_ty` gives the type of a binding outside it, `None`
/// for any other name), in name order with each capture's [`CaptureMode`] (D1), the strongest call
/// contract its body needs, and the temporary `capture_kind` kept until the HIR/MIR/LLVM wiring commit.
pub(super) fn analyze(
    is_move: bool,
    params: &[HirParam],
    body: &HirBlock,
    outer_ty: impl Fn(&str) -> Option<TyId>,
    is_copy: impl Fn(TyId) -> bool,
    call_kinds: impl Fn(TyId) -> (ClosureKind, ClosureKind),
    is_vec: impl Fn(TyId) -> bool,
) -> (Vec<(String, TyId, CaptureMode)>, ClosureKind, ClosureKind) {
    let mut scan = Scan { is_vec: Some(&is_vec), call_kinds: Some(&call_kinds), ..Scan::default() };
    for p in params {
        scan.declare(&p.name);
    }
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
    let used: Vec<(String, TyId)> = scan
        .used
        .iter()
        .filter_map(|name| Some((name.clone(), outer_ty(name)?)))
        .collect();
    let captured_names: HashSet<&str> = used.iter().map(|(n, _)| n.as_str()).collect();
    // Moving a Copy value out of its binding only copies it, which is a read.
    let moved_non_copy: HashSet<&str> = scan
        .moved
        .iter()
        .filter(|(n, t)| captured_names.contains(n.as_str()) && !is_copy(*t))
        .map(|(n, _)| n.as_str())
        .collect();
    let any_moved = !moved_non_copy.is_empty();
    let any_assigned = scan.assigned.iter().any(|n| captured_names.contains(n.as_str()));
    let capture_kind = if any_moved {
        ClosureKind::FnOnce
    } else if any_assigned {
        ClosureKind::FnMut
    } else {
        ClosureKind::Fn
    };
    let kind = if scan.used_up.iter().any(|n| captured_names.contains(n.as_str())) {
        ClosureKind::FnOnce
    } else {
        capture_kind
    };
    // D1: pure `FnMut` (and `FnMut` + `FnOnce` field call) keeps `ByAddress` for read-only siblings;
    // mixed `FnOnce` (moves + writes) uses `ByValue` for read-only, `ByAddress` for written-only, and `InPlace` for moved.
    let captures = used
        .into_iter()
        .map(|(name, ty)| {
            let mode = if is_move || moved_non_copy.contains(name.as_str()) {
                CaptureMode::InPlace
            } else if scan.assigned.contains(&name) || (any_assigned && !any_moved) {
                CaptureMode::ByAddress
            } else {
                CaptureMode::ByValue
            };
            (name, ty, mode)
        })
        .collect();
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
    fn mark(&self) -> (usize, usize) {
        (self.declared_undo.len(), self.alias_undo.len())
    }

    fn restore(&mut self, (declared_mark, alias_mark): (usize, usize)) {
        while self.declared_undo.len() > declared_mark {
            if let Some(name) = self.declared_undo.pop() {
                self.declared.remove(&name);
                cap_count!(undo_ops);
            }
        }
        while self.alias_undo.len() > alias_mark {
            if let Some((name, prev)) = self.alias_undo.pop() {
                match prev {
                    Some(v) => {
                        self.aliases.insert(name, v);
                    }
                    None => {
                        self.aliases.remove(&name);
                    }
                }
                cap_count!(undo_ops);
            }
        }
    }

    fn declare(&mut self, name: &str) {
        cap_count!(declared_ops);
        if self.declared.insert(name.to_string()) {
            self.declared_undo.push(name.to_string());
        }
    }

    fn set_alias(&mut self, name: &str, value: Option<String>) {
        cap_count!(alias_ops);
        let prev = match value {
            Some(v) => self.aliases.insert(name.to_string(), v),
            None => self.aliases.remove(name),
        };
        self.alias_undo.push((name.to_string(), prev));
    }

    fn block(&mut self, b: &HirBlock) {
        // Names declared inside a block go out of scope with it, so an outer name or alias it shadowed is back.
        let mark = self.mark();
        b.stmts.iter().for_each(|s| self.stmt(s));
        self.restore(mark);
    }

    fn stmt(&mut self, s: &HirStmt) {
        cap_count!(visits);
        match s {
            HirStmt::Return { value } => value.iter().for_each(|v| self.expr(v)),
            HirStmt::Block(inner) => self.block(inner),
            HirStmt::MoveBlock { captures, body } => {
                for name in captures.iter().flatten() {
                    if self.note(name) {
                        self.block_moved.push(name.clone());
                    }
                }
                // An omitted list moves in every outer name the body uses (sema's `resolve_move_captures`).
                if captures.is_none() {
                    self.implicit_move_depth += 1;
                }
                self.block(body);
                if captures.is_none() {
                    self.implicit_move_depth -= 1;
                }
            }
            HirStmt::VarDecl { name, value, .. } => {
                self.expr(value);
                let alias = match &value.kind {
                    HirExprKind::Ident { name: from, .. } if !self.declared.contains(from) => Some(from.clone()),
                    _ => None,
                };
                self.declare(name);
                self.set_alias(name, alias);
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
                let mark = self.mark();
                self.declare(name);
                self.block(body);
                self.restore(mark);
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
            if self.implicit_move_depth > 0 {
                self.block_moved.push(name.to_string());
            }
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
            HirPatKind::Bind { name, .. } => self.declare(&name.name),
            HirPatKind::Variant { fields, .. } => fields.iter().for_each(|f| self.pat(f)),
            HirPatKind::Some(inner) => self.pat(inner),
            HirPatKind::Wildcard | HirPatKind::Lit(_) | HirPatKind::None => {}
        }
    }

    fn expr(&mut self, e: &HirExpr) {
        cap_count!(visits);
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
                let mark = self.mark();
                for b in bindings.iter() {
                    self.expr(&b.value);
                    self.declare(&b.name.name);
                }
                self.block(some_block);
                self.restore(mark);
                none_block.iter().for_each(|b| self.block(b));
            }
            K::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for arm in arms {
                    let mark = self.mark();
                    self.pat(&arm.pat);
                    self.block(&arm.body);
                    self.restore(mark);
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
                    cap_count!(alias_ops);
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
                let mark = self.mark();
                for p in params {
                    self.declare(&p.name);
                    self.set_alias(&p.name, None);
                }
                self.block(body);
                self.restore(mark);
            }
        }
    }
}
