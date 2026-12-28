//! What a closure body captures and how it uses it (RFC 0007): the capture list, the call contract
//! (`Fn` reads, `FnMut` also assigns, `FnOnce` also moves a capture out or calls/consumes an `FnOnce`),
//! the per-variable [`CaptureMode`] (D1), `O(1)` alias compression keyed by lexical binding identity
//! (`LocalId`), and compact [`ClosureSummary`] facts for incremental late-inference propagation (`INV-3.6a`).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::hir::{CaptureMode, HirAssignTarget, HirBlock, HirExpr, HirExprKind, HirParam, HirPat, HirPatKind, HirStmt, UseKind};
use crate::span::{AstId, Span};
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

/// Unique identity of one lexical declaration inside a closure body (`INV-3.3a`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LocalId(u32);

/// Bounded `O(1)` alias lattice for closure-local callable bindings (D-M3-7).
#[derive(Clone, Debug, PartialEq, Eq)]
enum AliasInfo {
    /// Unambiguous outer variable or outer function parameter (path-compressed in `O(1)`).
    Local(String),
    /// Unambiguous field of an outer object (`val g = this.on`), retaining its field index and type for late settle.
    Field { root: String, field_index: usize, field_ty: TyId, kind: ClosureKind },
    /// Fail-closed: closure-local `var` reassigned to a different callable source across a branch/loop.
    Ambiguous,
}

/// Compact per-capture summary recorded once during `captures::analyze`, reused by `settle_body`
/// for `O(V + E)` late-inference contract propagation without re-scanning HIR subtrees (`INV-3.6a`).
#[derive(Clone, Debug)]
pub(super) struct CaptureFact {
    pub(super) name: String,
    pub(super) ty: TyId,
    pub(super) assigned: bool,
    pub(super) moved_explicit: bool,
    pub(super) called: bool,
    pub(super) read_value: bool,
}

#[derive(Clone, Debug)]
pub(super) struct FieldCallFact {
    pub(super) root_idx: usize,
    pub(super) field_ty: TyId,
}

#[derive(Clone, Debug)]
pub(super) struct ClosureSummary {
    pub(super) cid: u32,
    pub(super) ast_id: AstId,
    pub(super) span: Option<Span>,
    pub(super) is_move: bool,
    pub(super) old_kind: ClosureKind,
    /// Per-capture modes recorded before `settle_body`, so mode-only updates still rewrite HIR (`P1-5`).
    pub(super) old_modes: Vec<CaptureMode>,
    pub(super) captures: Vec<CaptureFact>,
    pub(super) field_calls: Vec<FieldCallFact>,
}

impl ClosureSummary {
    /// Re-evaluates `(CaptureMode per capture, ClosureKind)` from the already-collected summary facts
    /// using the finalized `is_copy` and `call_kind` queries (`O(|captures| + |field_calls|)`).
    pub(super) fn evaluate(
        &self,
        is_copy: impl Fn(TyId) -> bool,
        call_kind: impl Fn(TyId) -> ClosureKind,
    ) -> (Vec<CaptureMode>, ClosureKind) {
        let mut assigned = vec![false; self.captures.len()];
        let mut moved_non_copy = vec![false; self.captures.len()];
        let mut used_up = vec![false; self.captures.len()];

        for (i, c) in self.captures.iter().enumerate() {
            if c.assigned {
                assigned[i] = true;
            }
            if c.moved_explicit && !is_copy(c.ty) {
                moved_non_copy[i] = true;
            }
            if c.called {
                match call_kind(c.ty) {
                    ClosureKind::Fn => {}
                    ClosureKind::FnMut => assigned[i] = true,
                    ClosureKind::FnOnce => {
                        used_up[i] = true;
                        moved_non_copy[i] = true;
                    }
                }
            }
            if c.read_value && call_kind(c.ty) != ClosureKind::Fn {
                used_up[i] = true;
                moved_non_copy[i] = true;
            }
        }
        for fc in &self.field_calls {
            match call_kind(fc.field_ty) {
                ClosureKind::Fn => {}
                ClosureKind::FnMut => assigned[fc.root_idx] = true,
                ClosureKind::FnOnce => used_up[fc.root_idx] = true,
            }
        }

        let any_moved = moved_non_copy.iter().any(|&m| m);
        let any_used_up = used_up.iter().any(|&u| u);
        let any_assigned = assigned.iter().any(|&a| a);

        let kind = if any_moved || any_used_up {
            ClosureKind::FnOnce
        } else if any_assigned {
            ClosureKind::FnMut
        } else {
            ClosureKind::Fn
        };

        // D1: pure `FnMut` (and `FnMut` + `FnOnce` field call) keeps `ByAddress` for read-only siblings;
        // mixed `FnOnce` (moves + writes) uses `ByValue` for read-only, `ByAddress` for written-only, and `InPlace` for moved.
        let modes = (0..self.captures.len())
            .map(|i| {
                if self.is_move || moved_non_copy[i] {
                    CaptureMode::InPlace
                } else if assigned[i] || (any_assigned && !any_moved) {
                    CaptureMode::ByAddress
                } else {
                    CaptureMode::ByValue
                }
            })
            .collect();
        (modes, kind)
    }
}

pub(super) struct CaptureAnalysis {
    pub(super) captures: Vec<(String, TyId, CaptureMode)>,
    pub(super) kind: ClosureKind,
    pub(super) facts: Vec<CaptureFact>,
    pub(super) field_calls: Vec<FieldCallFact>,
    /// Fail-closed diagnostics for `AliasInfo::Ambiguous` uses (D-M3-7).
    pub(super) ambiguous_errors: Vec<(String, Option<Span>)>,
}

#[derive(Default)]
struct Scan<'a> {
    /// Whether a receiver type is the prelude's `Vec`: only its mutating methods write what they borrow.
    is_vec: Option<&'a dyn Fn(TyId) -> bool>,
    /// What calling a value of a type asks of its owner (`Env::callable_kind`).
    call_kind: Option<&'a dyn Fn(TyId) -> ClosureKind>,
    /// Whether a value of `ty` is callable or could still resolve to a callable (`Infer`/`Param`/`Projection`).
    maybe_callable: Option<&'a dyn Fn(TyId) -> bool>,
    /// Current lexical binding identity for each closure-local name (`INV-3.3a`).
    declared: HashMap<String, LocalId>,
    /// Undo log for `declared`: `(name, previous LocalId)` restored on block exit.
    declared_undo: Vec<(String, Option<LocalId>)>,
    /// Per-`LocalId` alias lattice entry (`O(1)` indexed). Never undone on block exit because
    /// `LocalId`s are monotonic and surviving assignments must persist across nested plain blocks.
    aliases: Vec<Option<AliasInfo>>,
    /// Branch/loop nesting depth at which each `LocalId` was declared (`O(1)` indexed).
    decl_branch_depth: Vec<u32>,
    /// Current branch/loop nesting depth inside the closure body.
    cur_branch_depth: u32,
    /// Every outer name read or written.
    used: BTreeSet<String>,
    assigned: HashSet<String>,
    /// Names explicitly moved out (`move x`, `promote x`, `move` closure/block).
    moved_explicit: HashSet<String>,
    /// Names a `move (..)` block inside the body moves in on entry.
    block_moved: Vec<String>,
    /// Nesting depth of `move { ... }` blocks with an omitted capture list.
    implicit_move_depth: usize,
    /// Outer names called as a local callable value (directly or through local alias chain).
    called: HashSet<String>,
    /// Outer names read as values (e.g. `plainOnce(f)`, `val g = f`, `return f`).
    read_value: HashSet<String>,
    /// Field calls on outer objects: `(root_name, field_ty)`.
    field_calls: Vec<(String, TyId)>,
    /// Fail-closed errors from calling or escaping an `AliasInfo::Ambiguous` binding.
    ambiguous_errors: Vec<(String, Option<Span>)>,
}

/// Compatibility wrapper used by unit tests.
#[cfg(test)]
pub(crate) fn analyze(
    is_move: bool,
    params: &[HirParam],
    body: &HirBlock,
    outer_ty: impl Fn(&str) -> Option<TyId>,
    is_copy: impl Fn(TyId) -> bool,
    call_kind: impl Fn(TyId) -> ClosureKind,
    is_vec: impl Fn(TyId) -> bool,
) -> (Vec<(String, TyId, CaptureMode)>, ClosureKind) {
    let res = analyze_detailed(is_move, params, body, outer_ty, is_copy, call_kind, is_vec, |_| true);
    (res.captures, res.kind)
}

/// Compatible `#[cfg(test)]` isolated benchmark of `Scan`'s `LocalId` alias table at un-chunked scope depth `n`
/// (all `n` bindings simultaneously live, `n` nested scopes, `n` reassignments, zero chunking, `W17`).
#[cfg(test)]
pub(crate) fn bench_alias_depth(n: usize) -> CaptureWork {
    reset_capture_work();
    let mut scan = Scan::default();
    let mut marks = Vec::with_capacity(n);
    for i in 0..n {
        marks.push(scan.mark());
        let lid = scan.declare(&format!("v{i}"));
        let src = if i == 0 {
            Some(AliasInfo::Local("p0".to_string()))
        } else {
            cap_count!(alias_ops);
            scan.aliases[i - 1].clone()
        };
        scan.set_alias(lid, src);
    }
    for i in 0..n {
        scan.set_alias(LocalId(i as u32), Some(AliasInfo::Local("p1".to_string())));
    }
    while let Some(m) = marks.pop() {
        scan.restore(m);
    }
    capture_work()
}

/// Full capture analysis returning captures, `ClosureKind`, compact `ClosureSummary` facts,
/// and any fail-closed `AliasInfo::Ambiguous` diagnostics.
pub(super) fn analyze_detailed(
    is_move: bool,
    params: &[HirParam],
    body: &HirBlock,
    outer_ty: impl Fn(&str) -> Option<TyId>,
    is_copy: impl Fn(TyId) -> bool,
    call_kind: impl Fn(TyId) -> ClosureKind,
    is_vec: impl Fn(TyId) -> bool,
    maybe_callable: impl Fn(TyId) -> bool,
) -> CaptureAnalysis {
    let mut scan = Scan {
        is_vec: Some(&is_vec),
        call_kind: Some(&call_kind),
        maybe_callable: Some(&maybe_callable),
        ..Scan::default()
    };
    for p in params {
        scan.declare(&p.name);
    }
    scan.block(body);
    for name in std::mem::take(&mut scan.block_moved) {
        if outer_ty(&name).is_some() {
            scan.moved_explicit.insert(name);
        }
    }

    let mut facts = Vec::new();
    let mut idx_by_name: HashMap<String, usize> = HashMap::new();
    for name in &scan.used {
        let Some(ty) = outer_ty(name) else { continue };
        let idx = facts.len();
        idx_by_name.insert(name.clone(), idx);
        facts.push(CaptureFact {
            name: name.clone(),
            ty,
            assigned: scan.assigned.contains(name),
            moved_explicit: scan.moved_explicit.contains(name),
            called: scan.called.contains(name),
            read_value: scan.read_value.contains(name),
        });
    }
    let field_calls: Vec<FieldCallFact> = scan
        .field_calls
        .into_iter()
        .filter_map(|(root, field_ty)| Some(FieldCallFact { root_idx: *idx_by_name.get(&root)?, field_ty }))
        .collect();

    let summary = ClosureSummary {
        cid: 0,
        ast_id: AstId::DUMMY,
        span: None,
        is_move,
        old_kind: ClosureKind::Fn,
        old_modes: Vec::new(),
        captures: facts,
        field_calls,
    };
    let ambiguous_errors = scan.ambiguous_errors;
    let (modes, kind) = summary.evaluate(is_copy, &call_kind);
    let captures = summary
        .captures
        .iter()
        .zip(modes)
        .map(|(c, mode)| (c.name.clone(), c.ty, mode))
        .collect();
    CaptureAnalysis {
        captures,
        kind,
        facts: summary.captures,
        field_calls: summary.field_calls,
        ambiguous_errors,
    }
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
    fn mark(&self) -> usize {
        self.declared_undo.len()
    }

    /// Restores lexical name -> `LocalId` bindings only; assignments to surviving `LocalId`s persist.
    fn restore(&mut self, declared_mark: usize) {
        while self.declared_undo.len() > declared_mark {
            if let Some((name, prev)) = self.declared_undo.pop() {
                match prev {
                    Some(id) => {
                        self.declared.insert(name, id);
                    }
                    None => {
                        self.declared.remove(&name);
                    }
                }
                cap_count!(undo_ops);
            }
        }
    }

    fn declare(&mut self, name: &str) -> LocalId {
        cap_count!(declared_ops);
        let id = LocalId(self.aliases.len() as u32);
        self.aliases.push(None);
        self.decl_branch_depth.push(self.cur_branch_depth);
        let prev = self.declared.insert(name.to_string(), id);
        self.declared_undo.push((name.to_string(), prev));
        id
    }

    fn set_alias(&mut self, id: LocalId, value: Option<AliasInfo>) {
        cap_count!(alias_ops);
        self.aliases[id.0 as usize] = value;
    }

    /// Resolves `value` to an `O(1)` `AliasInfo` (path-compressed for local chains, `Field` for outer fields).
    /// Non-callable values (`i32`, `String`, `Vec`, objects, refs) never enter the callable alias lattice.
    fn resolve_alias(&self, value: &HirExpr) -> Option<AliasInfo> {
        if !self.maybe_callable.is_none_or(|f| f(value.ty)) {
            return None;
        }
        match &value.kind {
            HirExprKind::Ident { name: from, .. } => {
                cap_count!(alias_ops);
                match self.declared.get(from) {
                    Some(&lid) => self.aliases[lid.0 as usize].clone(),
                    None => Some(AliasInfo::Local(from.clone())),
                }
            }
            HirExprKind::ObjectField { field_index, .. } => {
                let r = root(value)?;
                if self.declared.contains_key(r) {
                    return None;
                }
                cap_count!(alias_ops);
                let kind = self.call_kind.map_or(ClosureKind::Fn, |f| f(value.ty));
                Some(AliasInfo::Field { root: r.to_string(), field_index: *field_index, field_ty: value.ty, kind })
            }
            _ => None,
        }
    }

    /// Fail-closed check when an expression escapes a local binding (call arg, return, construct, capture).
    fn check_ambiguous_use(&mut self, e: &HirExpr) {
        if let HirExprKind::Ident { name, .. } = &e.kind {
            if let Some(&lid) = self.declared.get(name) {
                if matches!(self.aliases[lid.0 as usize], Some(AliasInfo::Ambiguous)) {
                    self.ambiguous_errors.push((name.clone(), e.span));
                }
            }
        }
    }

    fn block(&mut self, b: &HirBlock) {
        let mark = self.mark();
        b.stmts.iter().for_each(|s| self.stmt(s));
        self.restore(mark);
    }

    fn branch_block(&mut self, b: &HirBlock) {
        self.cur_branch_depth += 1;
        self.block(b);
        self.cur_branch_depth -= 1;
    }

    fn stmt(&mut self, s: &HirStmt) {
        cap_count!(visits);
        match s {
            HirStmt::Return { value } => {
                if let Some(v) = value {
                    self.check_ambiguous_use(v);
                    self.expr(v);
                }
            }
            HirStmt::Block(inner) => self.block(inner),
            HirStmt::MoveBlock { captures, body } => {
                for name in captures.iter().flatten() {
                    if self.note(name) {
                        self.block_moved.push(name.clone());
                    }
                }
                if captures.is_none() {
                    self.implicit_move_depth += 1;
                }
                self.block(body);
                if captures.is_none() {
                    self.implicit_move_depth -= 1;
                }
            }
            HirStmt::VarDecl { name, value, .. } => {
                // Evaluate RHS first so `val m = m` resolves right-hand `m` against the outer binding.
                self.expr(value);
                let alias = self.resolve_alias(value);
                let lid = self.declare(name);
                self.set_alias(lid, alias);
            }
            HirStmt::Expr(value) => self.expr(value),
            HirStmt::Assign { target, value } => {
                self.expr(value);
                match target {
                    HirAssignTarget::Name { name } => {
                        if let Some(&lid) = self.declared.get(name) {
                            let new_alias = self.resolve_alias(value);
                            let prev = &self.aliases[lid.0 as usize];
                            if matches!(prev, Some(AliasInfo::Ambiguous)) {
                                // Sticky fail-closed: once Ambiguous (branch/loop or dormant nested closure),
                                // a later straight-line overwrite cannot prove the closure won't execute later.
                            } else if self.decl_branch_depth[lid.0 as usize] < self.cur_branch_depth {
                                // Reassignment of a closure-local `var` inside a branch, loop, short-circuit RHS,
                                // or nested closure: if it involves an alias to a different callable source,
                                // escalate permanently on this `LocalId` (never undone on exit).
                                if (prev.is_some() || new_alias.is_some()) && *prev != new_alias {
                                    self.set_alias(lid, Some(AliasInfo::Ambiguous));
                                }
                            } else if prev.is_some()
                                && new_alias.is_none()
                                && !matches!(&value.kind, HirExprKind::Closure { .. })
                            {
                                // Straight-line overwrite from a tracked alias to an untracked non-closure
                                // expression (e.g. `if`/call): fail closed instead of dropping alias provenance.
                                self.set_alias(lid, Some(AliasInfo::Ambiguous));
                            } else {
                                self.set_alias(lid, new_alias);
                            }
                        } else {
                            self.write(name);
                        }
                    }
                    HirAssignTarget::Index { name, index } => {
                        self.write(name);
                        self.expr(index);
                    }
                    HirAssignTarget::Field { receiver, .. } => {
                        self.check_ambiguous_use(value);
                        self.expr(receiver);
                        self.write_root(receiver);
                    }
                }
            }
            HirStmt::For { name, iter, body } => {
                self.expr(iter);
                self.cur_branch_depth += 1;
                let mark = self.mark();
                self.declare(name);
                self.block(body);
                self.restore(mark);
                self.cur_branch_depth -= 1;
            }
            HirStmt::While { cond, body } => {
                self.cur_branch_depth += 1;
                self.expr(cond);
                self.block(body);
                self.cur_branch_depth -= 1;
            }
            HirStmt::Break { .. } | HirStmt::Continue { .. } => {}
        }
    }

    /// A use of `name` counts only while no declaration inside the closure shadows it.
    fn note(&mut self, name: &str) -> bool {
        let outer = !self.declared.contains_key(name);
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
            HirPatKind::Bind { name, .. } => {
                self.declare(&name.name);
            }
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
                if self.note(name) {
                    if matches!(use_kind, UseKind::Move | UseKind::Promote | UseKind::RefMove) {
                        self.moved_explicit.insert(name.clone());
                    } else if !matches!(use_kind, UseKind::Borrow) {
                        // A non-borrow value read of an outer binding: if it is `FnOnce` or `FnMut` (now or after
                        // late inference), this consumes the capture (`repro6c`, `repro11`).
                        self.read_value.insert(name.clone());
                    }
                }
            }
            K::ArrayLit { elements } => elements.iter().for_each(|x| {
                self.check_ambiguous_use(x);
                self.expr(x);
            }),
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
            K::Unary { op: crate::ast::UnaryOp::Borrow { rw: false }, expr: inner } => {
                // `&x` observes `x` without moving or reading `x` by value.
                if let K::Ident { name, .. } = &inner.kind {
                    self.note(name);
                } else {
                    self.expr(inner);
                }
            }
            K::Some(inner) => {
                self.check_ambiguous_use(inner);
                self.expr(inner);
            }
            K::RefCreate(inner) | K::ArenaToRef(inner) | K::RefToArena(inner) | K::Unary { expr: inner, .. } => self.expr(inner),
            K::ObjectConstruct { fields, .. } | K::EnumConstruct { fields, .. } => fields.iter().for_each(|x| {
                self.check_ambiguous_use(x);
                self.expr(x);
            }),
            K::ObjectField { receiver, .. } | K::Field { receiver, .. } => {
                // Reading a field on an outer object observes the object, not a value-move of the object.
                if let K::Ident { name, .. } = &receiver.kind {
                    self.note(name);
                } else {
                    self.expr(receiver);
                }
            }
            K::PresenceMatch { bindings, some_block, none_block } => {
                self.cur_branch_depth += 1;
                let mark = self.mark();
                for b in bindings.iter() {
                    self.expr(&b.value);
                    self.declare(&b.name.name);
                }
                self.block(some_block);
                self.restore(mark);
                none_block.iter().for_each(|b| self.block(b));
                self.cur_branch_depth -= 1;
            }
            K::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                self.cur_branch_depth += 1;
                for arm in arms {
                    let mark = self.mark();
                    self.pat(&arm.pat);
                    self.block(&arm.body);
                    self.restore(mark);
                }
                self.cur_branch_depth -= 1;
            }
            K::Binary { op, lhs, rhs } => {
                self.expr(lhs);
                if matches!(op, crate::ast::BinOp::And | crate::ast::BinOp::Or | crate::ast::BinOp::Elvis) {
                    self.cur_branch_depth += 1;
                    self.expr(rhs);
                    self.cur_branch_depth -= 1;
                } else {
                    self.expr(rhs);
                }
            }
            K::Call { callee, args } => {
                // A function called by its name is no use of a binding with that name (`Vec::<T>()` calls `vecNew`, whatever the scope has).
                if callee.direct_callee().is_none() {
                    // For a bare local/outer callable ident, handle via `called`/alias table rather than
                    // marking it as a generic `read_value` (which is tracked separately).
                    if let K::Ident { name, use_kind: UseKind::Copy } = &callee.kind {
                        cap_count!(alias_ops);
                        if let Some(&lid) = self.declared.get(name) {
                            match self.aliases[lid.0 as usize].clone() {
                                Some(AliasInfo::Local(from)) => {
                                    self.note(&from);
                                    self.called.insert(from);
                                }
                                Some(AliasInfo::Field { root, field_ty, .. }) => {
                                    if self.note(&root) {
                                        self.field_calls.push((root, field_ty));
                                    }
                                }
                                Some(AliasInfo::Ambiguous) => {
                                    self.ambiguous_errors.push((name.clone(), callee.span));
                                }
                                None => {}
                            }
                        } else if self.note(name) {
                            self.called.insert(name.clone());
                        }
                    } else {
                        self.expr(callee);
                    }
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
                // A closure held by a field belongs to the object: calling an `FnMut` writes the object, and calling an `FnOnce` uses it up.
                if let (K::ObjectField { .. }, Some(object)) = (&callee.kind, root(callee)) {
                    if self.note(object) {
                        self.field_calls.push((object.to_string(), callee.ty));
                    }
                }
                for x in args {
                    self.check_ambiguous_use(x);
                    self.expr(x);
                }
            }
            K::If { cond, then_block, else_block } => {
                self.expr(cond);
                self.branch_block(then_block);
                else_block.iter().for_each(|b| self.branch_block(b));
            }
            // A nested closure's captures are uses of this one as well; its own locals stay its own.
            K::MakeClosure { captures, .. } => captures.iter().for_each(|x| {
                self.check_ambiguous_use(x);
                self.expr(x);
            }),
            // Building a `move` closure moves its captures out of ours; what its body does then happens to its own copies.
            K::Closure { captures, is_move: true, .. } => {
                for c in captures {
                    if let Some(&lid) = self.declared.get(&c.name) {
                        if matches!(self.aliases[lid.0 as usize], Some(AliasInfo::Ambiguous)) {
                            self.ambiguous_errors.push((c.name.clone(), e.span));
                        }
                    } else if self.note(&c.name) {
                        self.moved_explicit.insert(c.name.clone());
                    }
                }
            }
            // A plain closure runs later (0, 1, or many times): bump `cur_branch_depth` so assignments
            // to surviving outer `LocalId`s escalate to `Ambiguous` instead of overwriting the outer alias.
            K::Closure { params, body, .. } => {
                self.cur_branch_depth += 1;
                let mark = self.mark();
                for p in params {
                    self.declare(&p.name);
                }
                self.block(body);
                self.restore(mark);
                self.cur_branch_depth -= 1;
            }
        }
    }
}
