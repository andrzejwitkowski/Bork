//! Post-monomorphization `FnOnce` affinity checker (`INV-3.1`, `INV-3.1a`, `INV-3.2`, D-M3-3, D-M3-8).
//!
//! Iterative (explicit `WorkItem` stack, zero call-stack recursion), `O(N * alpha(B))` time,
//! `O(L_fnonce + B + M + D)` = `O(N)` auxiliary memory, zero full-state copying on branches.
//!
//! Algorithm:
//! 1. Iterative bottom-up pre-pass `compute_falls_through` (`O(N)` time, `O(B)` bools) records
//!    `falls_through` for every branch arm (`If`, `Match`, `PresenceMatch`, `&&`/`||`/`?:`).
//! 2. Single iterative DFS walk over HIR maintaining:
//!    - `ArmUf`: Union-Find over branch arms (`ArmId`) with `rep[root]` and `ArmStatus`
//!      (`Active` | `SiblingPending` | `Discarded`). Branch join merges falling arms into `parent`
//!      in `O(k * alpha(B))` without touching any `BindingId`.
//!    - `div_undo`: rollback log ONLY for diverging arms (`!arm_ft`); each consumption pushes at
//!      most one entry and pops at most once (`O(M)` total).
//!    - `shadow_undo`: lexical shadowing log (`O(L_decls)` total).
//!    - `cur_loop_depth: u32`: `O(1)` loop-move-ban (`bindings[id].loop_depth < cur_loop_depth`),
//!      incremented BEFORE `while` condition AND `while` body, and AFTER `for` iterator.

use std::collections::HashMap;

use crate::ast::BinOp;
use crate::diag::Diagnostic;
use crate::hir::{CaptureMode, HirBlock, HirExpr, HirExprKind, HirFunction, HirPat, HirPatKind, HirStmt, UseKind};
use crate::span::Span;
use crate::ty::{ClosureKind, TyCtx, TyId};

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct AffinityWork {
    pub instances_checked: usize,
    pub hir_nodes_visited: usize,
    pub state_rw_ops: usize,
    pub uf_parent_visits: usize,
    pub uf_find_calls: usize,
    pub uf_path_compressions: usize,
    pub uf_unions: usize,
    pub uf_max_depth_before_compress: usize,
    pub undo_entries_pushed: usize,
    pub rollback_ops: usize,
    pub join_elems_processed: usize,
    pub state_elems_copied: usize,
    pub aux_struct_count: usize,
    pub heap_realloc_events: usize,
    pub max_aux_bytes: usize,
    pub active_frames_peak_bytes: usize,
    pub capture_aux_peak_bytes: usize,
    pub prepass_stack_peak_bytes: usize,
    pub prepass_vals_peak_bytes: usize,
    pub prepass_active_slots_peak_bytes: usize,
    pub prepass_arm_ft_peak_bytes: usize,
    pub prepass_peak_bytes: usize,
}

#[cfg(test)]
thread_local! {
    pub(crate) static AFFINITY_WORK: std::cell::Cell<AffinityWork> = const {
        std::cell::Cell::new(AffinityWork {
            instances_checked: 0,
            hir_nodes_visited: 0,
            state_rw_ops: 0,
            uf_parent_visits: 0,
            uf_find_calls: 0,
            uf_path_compressions: 0,
            uf_unions: 0,
            uf_max_depth_before_compress: 0,
            undo_entries_pushed: 0,
            rollback_ops: 0,
            join_elems_processed: 0,
            state_elems_copied: 0,
            aux_struct_count: 0,
            heap_realloc_events: 0,
            max_aux_bytes: 0,
            active_frames_peak_bytes: 0,
            capture_aux_peak_bytes: 0,
            prepass_stack_peak_bytes: 0,
            prepass_vals_peak_bytes: 0,
            prepass_active_slots_peak_bytes: 0,
            prepass_arm_ft_peak_bytes: 0,
            prepass_peak_bytes: 0,
        })
    };
}

#[cfg(test)]
pub(crate) fn reset_affinity_work() {
    AFFINITY_WORK.set(AffinityWork::default());
}

#[cfg(test)]
pub(crate) fn affinity_work() -> AffinityWork {
    AFFINITY_WORK.get()
}

macro_rules! aff_add {
    ($field:ident, $delta:expr) => {
        #[cfg(test)]
        {
            let mut w = AFFINITY_WORK.get();
            w.$field += $delta;
            AFFINITY_WORK.set(w);
        }
    };
}

#[allow(unused_macros)]
macro_rules! aff_max {
    ($field:ident, $val:expr) => {
        #[cfg(test)]
        {
            let v = $val;
            let mut w = AFFINITY_WORK.get();
            if v > w.$field {
                w.$field = v;
                AFFINITY_WORK.set(w);
            }
        }
    };
}

#[inline]
fn push_tracked<T>(vec: &mut Vec<T>, item: T) {
    #[cfg(test)]
    if vec.len() == vec.capacity() {
        aff_add!(heap_realloc_events, 1);
    }
    vec.push(item);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct BindingId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ArmId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArmStatus {
    Active,
    SiblingPending,
    Discarded,
}

struct BindingState {
    moved_in: Option<ArmId>,
    saved_at_div: Option<ArmId>,
    loop_depth: u32,
    /// The binding's contract: `FnOnce` is used up by a call, `FnMut` only by a use as a value.
    call_consumes: bool,
}

struct ArmUf {
    parent: Vec<u32>,
    rank: Vec<u8>,
    rep: Vec<u32>,
    status: Vec<ArmStatus>,
}

impl ArmUf {
    fn new() -> Self {
        let mut uf = Self {
            parent: Vec::new(),
            rank: Vec::new(),
            rep: Vec::new(),
            status: Vec::new(),
        };
        uf.new_arm(ArmStatus::Active);
        uf
    }

    fn new_arm(&mut self, status: ArmStatus) -> ArmId {
        let id = self.parent.len() as u32;
        push_tracked(&mut self.parent, id);
        push_tracked(&mut self.rank, 0);
        push_tracked(&mut self.rep, id);
        push_tracked(&mut self.status, status);
        ArmId(id)
    }

    fn find_root(&mut self, mut x: u32) -> u32 {
        aff_add!(uf_find_calls, 1);
        let mut r = x;
        #[cfg(test)]
        let mut depth = 0usize;
        while self.parent[r as usize] != r {
            aff_add!(uf_parent_visits, 1);
            r = self.parent[r as usize];
            #[cfg(test)]
            {
                depth += 1;
            }
        }
        #[cfg(test)]
        aff_max!(uf_max_depth_before_compress, depth);
        while self.parent[x as usize] != r {
            let next = self.parent[x as usize];
            self.parent[x as usize] = r;
            aff_add!(uf_path_compressions, 1);
            x = next;
        }
        r
    }

    fn canon(&mut self, a: ArmId) -> ArmId {
        let root = self.find_root(a.0);
        ArmId(self.rep[root as usize])
    }

    fn merge_into(&mut self, child: ArmId, target: ArmId) {
        aff_add!(uf_unions, 1);
        aff_add!(join_elems_processed, 1);
        let rc = self.find_root(child.0) as usize;
        let rt = self.find_root(target.0) as usize;
        if rc == rt {
            self.rep[rt] = target.0;
            return;
        }
        if self.rank[rc] < self.rank[rt] {
            self.parent[rc] = rt as u32;
            self.rep[rt] = target.0;
        } else {
            self.parent[rt] = rc as u32;
            self.rep[rc] = target.0;
            if self.rank[rc] == self.rank[rt] {
                self.rank[rc] += 1;
            }
        }
    }

    #[cfg(test)]
    fn aux_bytes(&self) -> usize {
        self.parent.capacity() * std::mem::size_of::<u32>()
            + self.rank.capacity() * std::mem::size_of::<u8>()
            + self.rep.capacity() * std::mem::size_of::<u32>()
            + self.status.capacity() * std::mem::size_of::<ArmStatus>()
    }
}

/// Collects evaluated subexpressions inside a `&place` borrow operand (e.g. index expressions
/// of `&v[call(x)]` or `&o.arr[i][j]`) in left-to-right order, without consuming the borrowed receiver.
fn borrow_subexprs(inner: &HirExpr) -> Vec<&HirExpr> {
    let mut rev = Vec::new();
    let mut cur = inner;
    loop {
        match &cur.kind {
            HirExprKind::Ident { .. } => break,
            HirExprKind::ObjectField { receiver, .. } | HirExprKind::Field { receiver, .. } => cur = receiver,
            HirExprKind::Index { receiver, index, .. } => {
                rev.push(index.as_ref());
                cur = receiver;
            }
            _ => {
                rev.push(cur);
                break;
            }
        }
    }
    rev.reverse();
    rev
}

enum FtTask<'a> {
    BlockEnter(&'a HirBlock),
    BlockExit(usize),
    Stmt(&'a HirStmt),
    Expr(&'a HirExpr),
    /// Combines `n` child booleans by logical AND (sequential evaluation).
    CombineAnd(usize),
    /// Reserves the next `arm_ft` slot at the exact DFS pre-order point matching `WorkItem::EnterArm`.
    EnterArm,
    /// Writes the arm's computed `falls_through` bool into its reserved slot and keeps it on `vals`.
    ExitArm,
    /// Combines `n_arms` arm booleans by logical OR (`|| has_implicit_empty_else`).
    CombineBranch { n_arms: usize, has_implicit_empty_else: bool },
    /// `For`/`While` loop: pops body's bool, pushes `true` for outer flow.
    LoopOuter,
    /// Short-circuit `lhs && rhs`: pops `rhs_ft` and `lhs_ft`, pushes `lhs_ft`.
    CombineShortCircuit,
    /// Discards `n` booleans from `vals` (for `PresenceMatch` tail guards guarded by `head`).
    Discard(usize),
}

/// Iterative bottom-up `O(N)` pre-pass computing `falls_through` for every branch arm in EXACT DFS pre-order
/// matching `WorkItem::EnterArm`. Uses an explicit stack (zero call-stack recursion).
fn compute_falls_through(root: &HirBlock) -> Vec<bool> {
    let mut arm_ft: Vec<bool> = Vec::new();
    let mut active_slots: Vec<usize> = Vec::new();
    let mut vals: Vec<bool> = Vec::new();
    let mut stack: Vec<FtTask<'_>> = vec![FtTask::BlockEnter(root)];

    while let Some(task) = stack.pop() {
        #[cfg(test)]
        {
            let sb = stack.capacity() * std::mem::size_of::<FtTask<'_>>();
            let vb = vals.capacity() * std::mem::size_of::<bool>();
            let ab = active_slots.capacity() * std::mem::size_of::<usize>();
            let fb = arm_ft.capacity() * std::mem::size_of::<bool>();
            aff_max!(prepass_stack_peak_bytes, sb);
            aff_max!(prepass_vals_peak_bytes, vb);
            aff_max!(prepass_active_slots_peak_bytes, ab);
            aff_max!(prepass_arm_ft_peak_bytes, fb);
            aff_max!(prepass_peak_bytes, sb + vb + ab + fb);
        }
        match task {
            FtTask::BlockEnter(b) => {
                stack.push(FtTask::BlockExit(b.stmts.len()));
                for s in b.stmts.iter().rev() {
                    stack.push(FtTask::Stmt(s));
                }
            }
            FtTask::BlockExit(n) => {
                let mut ok = true;
                for _ in 0..n {
                    ok &= vals.pop().expect("BlockExit vals stack underflow");
                }
                vals.push(ok);
            }
            FtTask::Stmt(s) => match s {
                HirStmt::Return { value } => {
                    if let Some(v) = value {
                        stack.push(FtTask::CombineAnd(2));
                        vals.push(false);
                        stack.push(FtTask::Expr(v));
                    } else {
                        vals.push(false);
                    }
                }
                HirStmt::Break { .. } | HirStmt::Continue { .. } => vals.push(false),
                HirStmt::Block(b) | HirStmt::MoveBlock { body: b, .. } => stack.push(FtTask::BlockEnter(b)),
                HirStmt::VarDecl { value, .. } | HirStmt::Expr(value) => stack.push(FtTask::Expr(value)),
                HirStmt::Assign { target, value } => {
                    let mut children: [Option<FtTask<'_>>; 3] = [None, None, None];
                    let mut n = 0usize;
                    if let Some(recv) = target.receiver() {
                        children[n] = Some(FtTask::Expr(recv));
                        n += 1;
                    }
                    if let Some(idx) = target.index() {
                        children[n] = Some(FtTask::Expr(idx));
                        n += 1;
                    }
                    children[n] = Some(FtTask::Expr(value));
                    n += 1;
                    if n > 1 {
                        stack.push(FtTask::CombineAnd(n));
                    }
                    for i in (0..n).rev() {
                        stack.push(children[i].take().expect("assign child"));
                    }
                }
                HirStmt::For { iter, body, .. } => {
                    stack.push(FtTask::CombineAnd(2));
                    stack.push(FtTask::LoopOuter);
                    stack.push(FtTask::BlockEnter(body));
                    stack.push(FtTask::Expr(iter));
                }
                HirStmt::While { cond, body } => {
                    stack.push(FtTask::LoopOuter);
                    stack.push(FtTask::CombineAnd(2));
                    stack.push(FtTask::BlockEnter(body));
                    stack.push(FtTask::Expr(cond));
                }
            },
            FtTask::Expr(e) => match &e.kind {
                HirExprKind::Int { .. }
                | HirExprKind::Float { .. }
                | HirExprKind::Bool { .. }
                | HirExprKind::Str { .. }
                | HirExprKind::Ident { .. }
                | HirExprKind::None
                | HirExprKind::Closure { .. } => vals.push(true),
                HirExprKind::Unary { op: crate::ast::UnaryOp::Borrow { .. }, expr: inner } => {
                    let subs = borrow_subexprs(inner);
                    if subs.is_empty() {
                        vals.push(true);
                    } else {
                        if subs.len() > 1 {
                            stack.push(FtTask::CombineAnd(subs.len()));
                        }
                        for sub in subs.into_iter().rev() {
                            stack.push(FtTask::Expr(sub));
                        }
                    }
                }
                HirExprKind::Some(inner)
                | HirExprKind::RefCreate(inner)
                | HirExprKind::ArenaToRef(inner)
                | HirExprKind::RefToArena(inner)
                | HirExprKind::Unary { expr: inner, .. }
                | HirExprKind::ObjectField { receiver: inner, .. }
                | HirExprKind::Field { receiver: inner, .. } => stack.push(FtTask::Expr(inner)),
                HirExprKind::Index { receiver, index, .. } => {
                    stack.push(FtTask::CombineAnd(2));
                    stack.push(FtTask::Expr(index));
                    stack.push(FtTask::Expr(receiver));
                }
                HirExprKind::Slice { receiver, lo, hi } => {
                    stack.push(FtTask::CombineAnd(3));
                    stack.push(FtTask::Expr(hi));
                    stack.push(FtTask::Expr(lo));
                    stack.push(FtTask::Expr(receiver));
                }
                HirExprKind::Binary { op: BinOp::And | BinOp::Or | BinOp::Elvis, lhs, rhs } => {
                    stack.push(FtTask::CombineShortCircuit);
                    stack.push(FtTask::ExitArm);
                    stack.push(FtTask::Expr(rhs));
                    stack.push(FtTask::EnterArm);
                    stack.push(FtTask::Expr(lhs));
                }
                HirExprKind::Binary { lhs, rhs, .. } => {
                    stack.push(FtTask::CombineAnd(2));
                    stack.push(FtTask::Expr(rhs));
                    stack.push(FtTask::Expr(lhs));
                }
                HirExprKind::ArrayLit { elements }
                | HirExprKind::ObjectConstruct { fields: elements, .. }
                | HirExprKind::EnumConstruct { fields: elements, .. }
                | HirExprKind::MakeClosure { captures: elements, .. } => {
                    if elements.is_empty() {
                        vals.push(true);
                    } else {
                        stack.push(FtTask::CombineAnd(elements.len()));
                        for el in elements.iter().rev() {
                            stack.push(FtTask::Expr(el));
                        }
                    }
                }
                HirExprKind::Call { callee, args } => {
                    let has_val_callee = callee.direct_callee().is_none();
                    let count = usize::from(has_val_callee) + args.len();
                    if count == 0 {
                        vals.push(true);
                    } else {
                        stack.push(FtTask::CombineAnd(count));
                        for a in args.iter().rev() {
                            stack.push(FtTask::Expr(a));
                        }
                        if has_val_callee {
                            stack.push(FtTask::Expr(callee));
                        }
                    }
                }
                HirExprKind::If { cond, then_block, else_block } => {
                    let n_arms = if else_block.is_some() { 2 } else { 1 };
                    stack.push(FtTask::CombineAnd(2));
                    stack.push(FtTask::CombineBranch { n_arms, has_implicit_empty_else: else_block.is_none() });
                    if let Some(eb) = else_block {
                        stack.push(FtTask::ExitArm);
                        stack.push(FtTask::BlockEnter(eb));
                        stack.push(FtTask::EnterArm);
                    }
                    stack.push(FtTask::ExitArm);
                    stack.push(FtTask::BlockEnter(then_block));
                    stack.push(FtTask::EnterArm);
                    stack.push(FtTask::Expr(cond));
                }
                HirExprKind::PresenceMatch { bindings, some_block, none_block } => {
                    let n_arms = if none_block.is_some() { 2 } else { 1 };
                    stack.push(FtTask::CombineAnd(2));
                    stack.push(FtTask::CombineBranch { n_arms, has_implicit_empty_else: none_block.is_none() });
                    if let Some(nb) = none_block {
                        stack.push(FtTask::ExitArm);
                        stack.push(FtTask::BlockEnter(nb));
                        stack.push(FtTask::EnterArm);
                    }
                    stack.push(FtTask::ExitArm);
                    stack.push(FtTask::BlockEnter(some_block));
                    stack.push(FtTask::EnterArm);
                    if !bindings.tail.is_empty() {
                        // Tail guards run conditionally after `head`, so their booleans do not make
                        // the whole `PresenceMatch` diverge; only reserve/match their inner arm slots.
                        stack.push(FtTask::Discard(bindings.tail.len()));
                        for b in bindings.tail.iter().rev() {
                            stack.push(FtTask::Expr(&b.value));
                        }
                    }
                    stack.push(FtTask::Expr(&bindings.head.value));
                }
                HirExprKind::Match { scrutinee, arms } => {
                    stack.push(FtTask::CombineAnd(2));
                    stack.push(FtTask::CombineBranch { n_arms: arms.len(), has_implicit_empty_else: false });
                    for arm in arms.iter().rev() {
                        stack.push(FtTask::ExitArm);
                        stack.push(FtTask::BlockEnter(&arm.body));
                        stack.push(FtTask::EnterArm);
                    }
                    stack.push(FtTask::Expr(scrutinee));
                }
            },
            FtTask::EnterArm => {
                let slot = arm_ft.len();
                push_tracked(&mut arm_ft, true);
                active_slots.push(slot);
            }
            FtTask::ExitArm => {
                let slot = active_slots.pop().expect("active arm slot");
                let ft = *vals.last().expect("ExitArm vals stack underflow");
                arm_ft[slot] = ft;
            }
            FtTask::CombineAnd(n) => {
                let mut ok = true;
                for _ in 0..n {
                    ok &= vals.pop().expect("CombineAnd vals stack underflow");
                }
                vals.push(ok);
            }
            FtTask::CombineBranch { n_arms, has_implicit_empty_else } => {
                let mut any = has_implicit_empty_else;
                for _ in 0..n_arms {
                    any |= vals.pop().expect("CombineBranch vals stack underflow");
                }
                vals.push(any);
            }
            FtTask::CombineShortCircuit => {
                let _rhs_ft = vals.pop().expect("CombineShortCircuit rhs underflow");
                let lhs_ft = vals.pop().expect("CombineShortCircuit lhs underflow");
                vals.push(lhs_ft);
            }
            FtTask::Discard(n) => {
                for _ in 0..n {
                    let _ = vals.pop().expect("Discard vals stack underflow");
                }
            }
            FtTask::LoopOuter => {
                let _ = vals.pop().expect("LoopOuter vals stack underflow");
                vals.push(true);
            }
        }
    }
    debug_assert_eq!(vals.len(), 1, "compute_falls_through unbalanced vals stack");
    arm_ft
}

#[derive(Clone, Copy)]
struct ArmFrame {
    arm: ArmId,
    arm_ft: bool,
    prev_arm: ArmId,
    prev_div: Option<ArmId>,
    prev_div_mark: usize,
    prev_shadow_mark: usize,
    prev_unreachable: bool,
}

enum WorkItem<'a> {
    Block(&'a HirBlock),
    PopScope(usize),
    Stmt(&'a HirStmt),
    Expr(&'a HirExpr),
    /// Consumes a named binding at `span` if it is a live `FnOnce` local.
    ConsumeIdent(&'a str, Option<Span>),
    /// The callee of a call by name: see [`AffinityChecker::call`].
    CallIdent(&'a str, Option<Span>),
    /// Creates a fresh inner `FnOnce` binding for a `MoveBlock` capture (`move (f) { ... }`).
    EnterMoveBlock,
    RebindCapture(&'a str),
    ExitMoveBlock,
    /// Sets `unreachable = true` (after `Return` value, `Break`, `Continue`).
    MarkUnreachable,
    /// Declares a binding in the current scope (after its initializer was walked).
    Declare(&'a str, TyId),
    /// Declares all `HirPat::Bind` names in a pattern.
    DeclarePat(&'a HirPat),
    /// Loop control markers (`saved_unreachable` is pushed at `EnterLoop`, so `For` saves AFTER `iter`).
    EnterLoop,
    ExitLoop { shadow_mark: usize },
    /// Saves `(shadow_mark, unreachable)` across `PresenceMatch` tail guards so `head` shadows outer names
    /// during tail evaluation without leaking into `none_block` or making `PresenceMatch` diverge.
    EnterPresenceTail,
    ExitPresenceTail,
    /// Branch lifecycle markers.
    BeginBranch { has_implicit_empty_else: bool },
    EnterArm,
    ExitArm,
    EndBranch,
}

struct BranchFrame {
    parent_arm: ArmId,
    has_implicit_empty_else: bool,
    falling_arms: Vec<ArmId>,
    active_arm: Option<ArmFrame>,
}

struct Frame<'a> {
    checker: AffinityChecker<'a>,
    work: Vec<WorkItem<'a>>,
    #[cfg(test)]
    last_bytes: usize,
}

struct AffinityChecker<'a> {
    tcx: &'a TyCtx,
    fn_name: &'a str,
    bindings: Vec<BindingState>,
    name_to_id: HashMap<&'a str, BindingId>,
    shadow_undo: Vec<(&'a str, Option<BindingId>)>,
    uf: ArmUf,
    cur_arm: ArmId,
    cur_div: Option<ArmId>,
    div_undo: Vec<(BindingId, Option<ArmId>, Option<ArmId>)>,
    cur_loop_depth: u32,
    loop_saved_unreachable: Vec<bool>,
    presence_tail_saved: Vec<(usize, bool)>,
    move_block_marks: Vec<usize>,
    arm_ft: Vec<bool>,
    arm_ft_cursor: usize,
    unreachable: bool,
    branch_stack: Vec<BranchFrame>,
    /// Incremental byte capacity of all `BranchFrame::falling_arms` vectors (`O(1)` accounting, `P1-7`).
    #[cfg(test)]
    branch_falling_bytes: usize,
}

impl<'a> AffinityChecker<'a> {
    fn new(tcx: &'a TyCtx, fn_name: &'a str, arm_ft: Vec<bool>) -> Self {
        aff_add!(instances_checked, 1);
        aff_add!(aux_struct_count, 8);
        Self {
            tcx,
            fn_name,
            bindings: Vec::new(),
            name_to_id: HashMap::new(),
            shadow_undo: Vec::new(),
            uf: ArmUf::new(),
            cur_arm: ArmId(0),
            cur_div: None,
            div_undo: Vec::new(),
            cur_loop_depth: 0,
            loop_saved_unreachable: Vec::new(),
            presence_tail_saved: Vec::new(),
            move_block_marks: Vec::new(),
            arm_ft,
            arm_ft_cursor: 0,
            unreachable: false,
            branch_stack: Vec::new(),
            #[cfg(test)]
            branch_falling_bytes: 0,
        }
    }

    #[cfg(test)]
    fn own_aux_bytes(&self, work_cap: usize) -> usize {
        let cap_aux = self.shadow_undo.capacity() * std::mem::size_of::<(&'a str, Option<BindingId>)>()
            + self.loop_saved_unreachable.capacity() * std::mem::size_of::<bool>()
            + self.presence_tail_saved.capacity() * std::mem::size_of::<(usize, bool)>()
            + self.move_block_marks.capacity() * std::mem::size_of::<usize>();
        aff_max!(capture_aux_peak_bytes, cap_aux);
        let name_map_bytes =
            self.name_to_id.capacity() * (std::mem::size_of::<&'a str>() + std::mem::size_of::<BindingId>() + 1);
        self.bindings.capacity() * std::mem::size_of::<BindingState>()
            + name_map_bytes
            + self.uf.aux_bytes()
            + cap_aux
            + self.div_undo.capacity() * std::mem::size_of::<(BindingId, Option<ArmId>, Option<ArmId>)>()
            + self.arm_ft.capacity() * std::mem::size_of::<bool>()
            + work_cap * std::mem::size_of::<WorkItem<'a>>()
            + self.branch_stack.capacity() * std::mem::size_of::<BranchFrame>()
            + self.branch_falling_bytes
    }

    fn is_moved(&mut self, id: BindingId) -> bool {
        aff_add!(state_rw_ops, 1);
        match self.bindings[id.0 as usize].moved_in {
            None => false,
            Some(a) => {
                let c = self.uf.canon(a);
                self.uf.status[c.0 as usize] == ArmStatus::Active
            }
        }
    }

    fn declare(&mut self, name: &'a str, ty: TyId) {
        if !self.tcx.is_single_owner(ty) {
            if let Some(prev) = self.name_to_id.remove(name) {
                push_tracked(&mut self.shadow_undo, (name, Some(prev)));
                aff_add!(undo_entries_pushed, 1);
            }
            return;
        }
        let id = BindingId(self.bindings.len() as u32);
        push_tracked(
            &mut self.bindings,
            BindingState {
                moved_in: None,
                saved_at_div: None,
                loop_depth: self.cur_loop_depth,
                call_consumes: self.tcx.is_fnonce(ty),
            },
        );
        let prev = self.name_to_id.insert(name, id);
        push_tracked(&mut self.shadow_undo, (name, prev));
        aff_add!(undo_entries_pushed, 1);
    }

    fn declare_pat(&mut self, p: &'a HirPat) {
        let mut stack = vec![p];
        while let Some(pat) = stack.pop() {
            match &pat.kind {
                HirPatKind::Bind { name, binding_ty } => self.declare(&name.name, *binding_ty),
                HirPatKind::Variant { fields, .. } => stack.extend(fields.iter().rev()),
                HirPatKind::Some(inner) => stack.push(inner),
                HirPatKind::Wildcard | HirPatKind::Lit(_) | HirPatKind::None => {}
            }
        }
    }

    fn restore_shadows(&mut self, mark: usize) {
        while self.shadow_undo.len() > mark {
            if let Some((name, prev)) = self.shadow_undo.pop() {
                aff_add!(rollback_ops, 1);
                match prev {
                    Some(old) => {
                        self.name_to_id.insert(name, old);
                    }
                    None => {
                        self.name_to_id.remove(name);
                    }
                }
            }
        }
    }

    fn kind_of(&self, id: BindingId) -> &'static str {
        if self.bindings[id.0 as usize].call_consumes { "FnOnce" } else { "FnMut" }
    }

    fn check_live(&mut self, id: BindingId, name: &str, span: Option<Span>, diagnostics: &mut Vec<Diagnostic>) -> bool {
        let moved = self.is_moved(id);
        if moved {
            diagnostics.push(super::error(
                format!("use of `{}` `{name}` after move in `{}`", self.kind_of(id), self.fn_name),
                span,
            ));
        }
        !moved
    }

    /// A call of the binding `name`: it uses up an `FnOnce` and only asks an `FnMut` to be still there.
    fn call(&mut self, name: &'a str, span: Option<Span>, diagnostics: &mut Vec<Diagnostic>) {
        match self.name_to_id.get(name) {
            Some(&id) if !self.bindings[id.0 as usize].call_consumes => {
                if !self.unreachable {
                    self.check_live(id, name, span, diagnostics);
                }
            }
            _ => self.consume(name, span, diagnostics),
        }
    }

    fn consume(&mut self, name: &'a str, span: Option<Span>, diagnostics: &mut Vec<Diagnostic>) {
        if self.unreachable {
            return;
        }
        let Some(&id) = self.name_to_id.get(name) else { return };
        if !self.check_live(id, name, span, diagnostics) {
            return;
        }
        if self.bindings[id.0 as usize].loop_depth < self.cur_loop_depth {
            diagnostics.push(super::error(
                if self.bindings[id.0 as usize].call_consumes {
                    format!("cannot consume `FnOnce` `{name}` inside a loop in `{}`", self.fn_name)
                } else {
                    format!("cannot move `FnMut` `{name}` in `{}`: this code may run again, or only borrows it (a loop, or a closure that captured it); hand it in as a parameter instead", self.fn_name)
                },
                span,
            ));
            return;
        }
        aff_add!(state_rw_ops, 1);
        if let Some(div) = self.cur_div {
            if self.bindings[id.0 as usize].saved_at_div != Some(div) {
                let old_moved = self.bindings[id.0 as usize].moved_in;
                let old_saved = self.bindings[id.0 as usize].saved_at_div;
                push_tracked(&mut self.div_undo, (id, old_moved, old_saved));
                aff_add!(undo_entries_pushed, 1);
                self.bindings[id.0 as usize].saved_at_div = Some(div);
            }
        }
        self.bindings[id.0 as usize].moved_in = Some(self.cur_arm);
    }

    fn step_work(
        &mut self,
        item: WorkItem<'a>,
        work: &mut Vec<WorkItem<'a>>,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Option<Frame<'a>> {
        match item {
            WorkItem::Block(b) => {
                let mark = self.shadow_undo.len();
                push_tracked(work, WorkItem::PopScope(mark));
                for s in b.stmts.iter().rev() {
                    push_tracked(work, WorkItem::Stmt(s));
                }
            }
            WorkItem::PopScope(mark) => self.restore_shadows(mark),
            WorkItem::Stmt(s) => {
                aff_add!(hir_nodes_visited, 1);
                match s {
                    HirStmt::Return { value } => {
                        push_tracked(work, WorkItem::MarkUnreachable);
                        if let Some(v) = value {
                            push_tracked(work, WorkItem::Expr(v));
                        }
                    }
                    HirStmt::Break { .. } | HirStmt::Continue { .. } => self.unreachable = true,
                    HirStmt::Block(b) => push_tracked(work, WorkItem::Block(b)),
                    HirStmt::MoveBlock { captures, body } => {
                        let Some(caps) = captures else {
                            // `typeck::move_caps` normalizes every implicit `MoveBlock` pre-`settle_use` (`P0-3`/`P0-4`).
                            diagnostics.push(Diagnostic {
                                phase: crate::diag::Phase::Type,
                                severity: crate::diag::Severity::Error,
                                message: format!("internal error: unnormalized implicit MoveBlock in `{}`", self.fn_name),
                                span: body.span,
                                notes: Vec::new(),
                            });
                            push_tracked(work, WorkItem::Block(body));
                            return None;
                        };
                        if !caps.is_empty() {
                            // Consume outer bindings first, then bind fresh inner captured bindings
                            // for `body`, restoring outer bindings (already moved) on exit (matches `sema::region`).
                            push_tracked(work, WorkItem::ExitMoveBlock);
                            push_tracked(work, WorkItem::Block(body));
                            for name in caps.iter().rev() {
                                push_tracked(work, WorkItem::RebindCapture(name));
                            }
                            push_tracked(work, WorkItem::EnterMoveBlock);
                            for name in caps.iter().rev() {
                                push_tracked(work, WorkItem::ConsumeIdent(name, body.span));
                            }
                        } else {
                            push_tracked(work, WorkItem::Block(body));
                        }
                    }
                    HirStmt::VarDecl { name, ty, value, .. } => {
                        push_tracked(work, WorkItem::Declare(name, *ty));
                        push_tracked(work, WorkItem::Expr(value));
                    }
                    HirStmt::Expr(e) => push_tracked(work, WorkItem::Expr(e)),
                    HirStmt::Assign { target, value } => {
                        push_tracked(work, WorkItem::Expr(value));
                        if let Some(idx) = target.index() {
                            push_tracked(work, WorkItem::Expr(idx));
                        }
                        if let Some(recv) = target.receiver() {
                            push_tracked(work, WorkItem::Expr(recv));
                        }
                    }
                    HirStmt::For { name, iter, body } => {
                        // INV-3.1a: `iter` runs ONCE at outer loop_depth; `EnterLoop` saves `unreachable`
                        // AFTER `iter` runs (matching `compute_falls_through`), then `body` runs at `cur_loop_depth + 1`.
                        let shadow_mark = self.shadow_undo.len();
                        push_tracked(work, WorkItem::ExitLoop { shadow_mark });
                        push_tracked(work, WorkItem::Block(body));
                        // `for` loop variable is `i32` (never `FnOnce`), still declare to respect shadowing!
                        push_tracked(work, WorkItem::Declare(name, self.tcx.prim_id(crate::hir::Prim::I32)));
                        push_tracked(work, WorkItem::EnterLoop);
                        push_tracked(work, WorkItem::Expr(iter));
                    }
                    HirStmt::While { cond, body } => {
                        // INV-3.1a: `while` condition runs on EVERY back-edge, so `cur_loop_depth += 1` BEFORE `cond`!
                        let shadow_mark = self.shadow_undo.len();
                        push_tracked(work, WorkItem::ExitLoop { shadow_mark });
                        push_tracked(work, WorkItem::Block(body));
                        push_tracked(work, WorkItem::Expr(cond));
                        push_tracked(work, WorkItem::EnterLoop);
                    }
                }
            }
            WorkItem::Expr(e) => {
                aff_add!(hir_nodes_visited, 1);
                match &e.kind {
                    HirExprKind::Int { .. }
                    | HirExprKind::Float { .. }
                    | HirExprKind::Bool { .. }
                    | HirExprKind::Str { .. }
                    | HirExprKind::None => {}
                    HirExprKind::Ident { name, use_kind } => {
                        if !matches!(use_kind, UseKind::Borrow) {
                            self.consume(name, e.span, diagnostics);
                        }
                    }
                    HirExprKind::Unary { op: crate::ast::UnaryOp::Borrow { .. }, expr: inner } => {
                        // Borrowing observes the receiver without consuming it, but still evaluates
                        // index/nested subexpressions (e.g. `&v[call(x)]`).
                        for sub in borrow_subexprs(inner).into_iter().rev() {
                            push_tracked(work, WorkItem::Expr(sub));
                        }
                    }
                    HirExprKind::Some(inner)
                    | HirExprKind::RefCreate(inner)
                    | HirExprKind::ArenaToRef(inner)
                    | HirExprKind::RefToArena(inner)
                    | HirExprKind::Unary { expr: inner, .. }
                    | HirExprKind::ObjectField { receiver: inner, .. }
                    | HirExprKind::Field { receiver: inner, .. } => {
                        push_tracked(work, WorkItem::Expr(inner));
                    }
                    HirExprKind::Index { receiver, index, .. } => {
                        push_tracked(work, WorkItem::Expr(index));
                        push_tracked(work, WorkItem::Expr(receiver));
                    }
                    HirExprKind::Slice { receiver, lo, hi } => {
                        push_tracked(work, WorkItem::Expr(hi));
                        push_tracked(work, WorkItem::Expr(lo));
                        push_tracked(work, WorkItem::Expr(receiver));
                    }
                    HirExprKind::Binary { op: BinOp::And | BinOp::Or | BinOp::Elvis, lhs, rhs } => {
                        // INV-3.1a: `lhs` unconditional, `rhs` conditional with implicit empty else!
                        push_tracked(work, WorkItem::EndBranch);
                        push_tracked(work, WorkItem::ExitArm);
                        push_tracked(work, WorkItem::Expr(rhs));
                        push_tracked(work, WorkItem::EnterArm);
                        push_tracked(work, WorkItem::BeginBranch { has_implicit_empty_else: true });
                        push_tracked(work, WorkItem::Expr(lhs));
                    }
                    HirExprKind::Binary { lhs, rhs, .. } => {
                        push_tracked(work, WorkItem::Expr(rhs));
                        push_tracked(work, WorkItem::Expr(lhs));
                    }
                    HirExprKind::ArrayLit { elements }
                    | HirExprKind::ObjectConstruct { fields: elements, .. }
                    | HirExprKind::EnumConstruct { fields: elements, .. }
                    | HirExprKind::MakeClosure { captures: elements, .. } => {
                        for el in elements.iter().rev() {
                            push_tracked(work, WorkItem::Expr(el));
                        }
                    }
                    HirExprKind::Call { callee, args } => {
                        // Left-to-right: callee BEFORE args (`INV-3.9`).
                        for a in args.iter().rev() {
                            push_tracked(work, WorkItem::Expr(a));
                        }
                        if callee.direct_callee().is_none() {
                            push_tracked(work, match &callee.kind {
                                HirExprKind::Ident { name, .. } => WorkItem::CallIdent(name, callee.span),
                                _ => WorkItem::Expr(callee),
                            });
                        }
                    }
                    HirExprKind::If { cond, then_block, else_block } => {
                        push_tracked(work, WorkItem::EndBranch);
                        if let Some(eb) = else_block {
                            push_tracked(work, WorkItem::ExitArm);
                            push_tracked(work, WorkItem::Block(eb));
                            push_tracked(work, WorkItem::EnterArm);
                        }
                        push_tracked(work, WorkItem::ExitArm);
                        push_tracked(work, WorkItem::Block(then_block));
                        push_tracked(work, WorkItem::EnterArm);
                        push_tracked(work, WorkItem::BeginBranch { has_implicit_empty_else: else_block.is_none() });
                        push_tracked(work, WorkItem::Expr(cond));
                    }
                    HirExprKind::PresenceMatch { bindings, some_block, none_block } => {
                        push_tracked(work, WorkItem::EndBranch);
                        if let Some(nb) = none_block {
                            push_tracked(work, WorkItem::ExitArm);
                            push_tracked(work, WorkItem::Block(nb));
                            push_tracked(work, WorkItem::EnterArm);
                        }
                        push_tracked(work, WorkItem::ExitArm);
                        push_tracked(work, WorkItem::Block(some_block));
                        for b in bindings.tail.iter().rev() {
                            push_tracked(work, WorkItem::Declare(&b.name.name, b.binding_ty));
                        }
                        push_tracked(work, WorkItem::Declare(&bindings.head.name.name, bindings.head.binding_ty));
                        push_tracked(work, WorkItem::EnterArm);
                        push_tracked(work, WorkItem::BeginBranch { has_implicit_empty_else: none_block.is_none() });
                        if !bindings.tail.is_empty() {
                            // Evaluate tail guards with `head` (and earlier tails) in scope so shadowing
                            // matches `sema/walk/branches.rs`, while propagating tail moves into both arms
                            // and restoring `unreachable` and shadows before `BeginBranch` (`P1-6`).
                            push_tracked(work, WorkItem::ExitPresenceTail);
                            for b in bindings.tail.iter().rev() {
                                push_tracked(work, WorkItem::Declare(&b.name.name, b.binding_ty));
                                push_tracked(work, WorkItem::Expr(&b.value));
                            }
                            push_tracked(work, WorkItem::Declare(&bindings.head.name.name, bindings.head.binding_ty));
                            push_tracked(work, WorkItem::EnterPresenceTail);
                        }
                        push_tracked(work, WorkItem::Expr(&bindings.head.value));
                    }
                    HirExprKind::Match { scrutinee, arms } => {
                        push_tracked(work, WorkItem::EndBranch);
                        for arm in arms.iter().rev() {
                            push_tracked(work, WorkItem::ExitArm);
                            push_tracked(work, WorkItem::Block(&arm.body));
                            push_tracked(work, WorkItem::DeclarePat(&arm.pat));
                            push_tracked(work, WorkItem::EnterArm);
                        }
                        push_tracked(work, WorkItem::BeginBranch { has_implicit_empty_else: false });
                        push_tracked(work, WorkItem::Expr(scrutinee));
                    }
                    HirExprKind::Closure { params, body, is_move, captures, .. } => {
                        let kind = self.tcx.closure_kind(e.ty).unwrap_or(ClosureKind::Fn);
                        // 1. Check outer captures consumed by creating this closure & detect Fn/FnMut capturing FnOnce (`repro12`).
                        for cap in captures {
                            if self.tcx.is_single_owner(cap.ty) {
                                if self.tcx.is_fnonce(cap.ty) && kind < ClosureKind::FnOnce {
                                    diagnostics.push(super::error(
                                        format!(
                                            "`{kind:?}` closure cannot capture `FnOnce` `{}` in `{}` (would allow calling or copying it more than once)",
                                            cap.name, self.fn_name
                                        ),
                                        e.span.or(body.span),
                                    ));
                                } else if *is_move || cap.mode == CaptureMode::InPlace {
                                    self.consume(&cap.name, e.span.or(body.span), diagnostics);
                                }
                            }
                        }
                        // 2. Push isolated child closure frame onto explicit heap stack (zero recursion, `P0-3`).
                        let inner_ft = compute_falls_through(body);
                        let mut inner = AffinityChecker::new(self.tcx, self.fn_name, inner_ft);
                        // An `FnMut` a closure borrows, or holds while it may run again, stays with it: around those the body is a
                        // loop (RFC 0007 3.5). Before mono a `T` capture is by value and not consumed above, so without this the
                        // instance would hand it on while the outer name lives. A captured `FnOnce` is declared inside: its rule
                        // is the error above and has not changed.
                        let (held, own): (Vec<_>, Vec<_>) = captures
                            .iter()
                            .partition(|c| !self.tcx.is_fnonce(c.ty) && (kind < ClosureKind::FnOnce || (!*is_move && c.mode != CaptureMode::InPlace)));
                        for cap in held {
                            inner.declare(&cap.name, cap.ty);
                        }
                        inner.cur_loop_depth += 1;
                        for cap in own {
                            inner.declare(&cap.name, cap.ty);
                        }
                        for p in params {
                            inner.declare(&p.name, p.ty);
                        }
                        let inner_work = vec![WorkItem::Block(body)];
                        return Some(Frame {
                            checker: inner,
                            work: inner_work,
                            #[cfg(test)]
                            last_bytes: 0,
                        });
                    }
                }
            }
            WorkItem::ConsumeIdent(name, span) => self.consume(name, span, diagnostics),
            WorkItem::CallIdent(name, span) => self.call(name, span, diagnostics),
            WorkItem::EnterMoveBlock => {
                push_tracked(&mut self.move_block_marks, self.shadow_undo.len());
            }
            WorkItem::RebindCapture(name) => {
                if let Some(&old) = self.name_to_id.get(name) {
                    let id = BindingId(self.bindings.len() as u32);
                    let call_consumes = self.bindings[old.0 as usize].call_consumes;
                    push_tracked(
                        &mut self.bindings,
                        BindingState {
                            moved_in: None,
                            saved_at_div: None,
                            loop_depth: self.cur_loop_depth,
                            call_consumes,
                        },
                    );
                    self.name_to_id.insert(name, id);
                    push_tracked(&mut self.shadow_undo, (name, Some(old)));
                    aff_add!(undo_entries_pushed, 1);
                }
            }
            WorkItem::ExitMoveBlock => {
                let mark = self.move_block_marks.pop().expect("move_block_marks");
                self.restore_shadows(mark);
            }
            WorkItem::MarkUnreachable => self.unreachable = true,
            WorkItem::Declare(name, ty) => self.declare(name, ty),
            WorkItem::DeclarePat(pat) => self.declare_pat(pat),
            WorkItem::EnterLoop => {
                self.cur_loop_depth += 1;
                push_tracked(&mut self.loop_saved_unreachable, self.unreachable);
            }
            WorkItem::ExitLoop { shadow_mark } => {
                self.cur_loop_depth -= 1;
                self.restore_shadows(shadow_mark);
                self.unreachable = self.loop_saved_unreachable.pop().expect("loop_saved_unreachable");
            }
            WorkItem::EnterPresenceTail => {
                push_tracked(&mut self.presence_tail_saved, (self.shadow_undo.len(), self.unreachable));
            }
            WorkItem::ExitPresenceTail => {
                let (mark, saved_unreachable) = self.presence_tail_saved.pop().expect("presence_tail_saved");
                self.restore_shadows(mark);
                self.unreachable = saved_unreachable;
            }
            WorkItem::BeginBranch { has_implicit_empty_else } => {
                push_tracked(
                    &mut self.branch_stack,
                    BranchFrame {
                        parent_arm: self.cur_arm,
                        has_implicit_empty_else,
                        falling_arms: Vec::new(),
                        active_arm: None,
                    },
                );
            }
            WorkItem::EnterArm => {
                let arm_ft = *self
                    .arm_ft
                    .get(self.arm_ft_cursor)
                    .expect("arm_ft cursor out of bounds (INV-3.1a)");
                self.arm_ft_cursor += 1;
                let arm = self.uf.new_arm(ArmStatus::Active);
                let frame = ArmFrame {
                    arm,
                    arm_ft,
                    prev_arm: self.cur_arm,
                    prev_div: self.cur_div,
                    prev_div_mark: self.div_undo.len(),
                    prev_shadow_mark: self.shadow_undo.len(),
                    prev_unreachable: self.unreachable,
                };
                self.cur_arm = arm;
                if !arm_ft {
                    self.cur_div = Some(arm);
                }
                self.branch_stack.last_mut().expect("active branch").active_arm = Some(frame);
            }
            WorkItem::ExitArm => {
                let bf = self.branch_stack.last_mut().expect("active branch");
                let frame = bf.active_arm.take().expect("active arm");
                self.restore_shadows(frame.prev_shadow_mark);
                self.cur_arm = frame.prev_arm;
                self.cur_div = frame.prev_div;
                self.unreachable = frame.prev_unreachable;
                if !frame.arm_ft {
                    while self.div_undo.len() > frame.prev_div_mark {
                        if let Some((id, old_moved, old_saved)) = self.div_undo.pop() {
                            aff_add!(rollback_ops, 1);
                            self.bindings[id.0 as usize].moved_in = old_moved;
                            self.bindings[id.0 as usize].saved_at_div = old_saved;
                        }
                    }
                    let c = self.uf.canon(frame.arm);
                    self.uf.status[c.0 as usize] = ArmStatus::Discarded;
                } else {
                    let c = self.uf.canon(frame.arm);
                    self.uf.status[c.0 as usize] = ArmStatus::SiblingPending;
                    let bf = self.branch_stack.last_mut().expect("active branch");
                    #[cfg(test)]
                    let old_cap = bf.falling_arms.capacity();
                    push_tracked(&mut bf.falling_arms, frame.arm);
                    #[cfg(test)]
                    {
                        let new_cap = bf.falling_arms.capacity();
                        if new_cap != old_cap {
                            self.branch_falling_bytes += (new_cap - old_cap) * std::mem::size_of::<ArmId>();
                        }
                    }
                }
            }
            WorkItem::EndBranch => {
                let bf = self.branch_stack.pop().expect("active branch");
                #[cfg(test)]
                {
                    self.branch_falling_bytes -= bf.falling_arms.capacity() * std::mem::size_of::<ArmId>();
                }
                if bf.falling_arms.is_empty() && !bf.has_implicit_empty_else {
                    self.unreachable = true;
                } else {
                    for a in bf.falling_arms {
                        self.uf.merge_into(a, bf.parent_arm);
                    }
                }
            }
        }
        None
    }
}

/// Runs `root_checker` on `root_body` using an explicit heap `frames` stack (zero call-stack recursion, `P0-3`).
fn run_frames<'a>(
    root_checker: AffinityChecker<'a>,
    root_body: &'a HirBlock,
    keep_root: bool,
) -> (Option<AffinityChecker<'a>>, Vec<Diagnostic>) {
    let mut diagnostics = Vec::new();
    let root_work = vec![WorkItem::Block(root_body)];
    #[cfg(test)]
    let root_bytes = root_checker.own_aux_bytes(root_work.capacity());
    let mut frames = vec![Frame {
        checker: root_checker,
        work: root_work,
        #[cfg(test)]
        last_bytes: root_bytes,
    }];
    #[cfg(test)]
    let mut active_frames_bytes = root_bytes;
    #[cfg(test)]
    {
        let total = active_frames_bytes + frames.capacity() * std::mem::size_of::<Frame<'a>>();
        aff_max!(active_frames_peak_bytes, total);
        aff_max!(max_aux_bytes, total);
    }

    let mut finished_root = None;
    while let Some(top) = frames.last_mut() {
        let Some(item) = top.work.pop() else {
            let done = frames.pop().expect("top frame");
            assert_eq!(
                done.checker.arm_ft_cursor,
                done.checker.arm_ft.len(),
                "arm_ft cursor mismatch at frame exit (INV-3.1a)"
            );
            #[cfg(test)]
            {
                active_frames_bytes -= done.last_bytes;
            }
            if frames.is_empty() && keep_root {
                finished_root = Some(done.checker);
            }
            continue;
        };
        let spawned = top.checker.step_work(item, &mut top.work, &mut diagnostics);
        #[cfg(test)]
        {
            let new_bytes = top.checker.own_aux_bytes(top.work.capacity());
            active_frames_bytes = active_frames_bytes - top.last_bytes + new_bytes;
            top.last_bytes = new_bytes;
        }
        #[allow(unused_mut)]
        if let Some(mut child) = spawned {
            #[cfg(test)]
            {
                let child_bytes = child.checker.own_aux_bytes(child.work.capacity());
                child.last_bytes = child_bytes;
                active_frames_bytes += child_bytes;
            }
            push_tracked(&mut frames, child);
        }
        #[cfg(test)]
        {
            let total = active_frames_bytes + frames.capacity() * std::mem::size_of::<Frame<'a>>();
            aff_max!(active_frames_peak_bytes, total);
            aff_max!(max_aux_bytes, total);
        }
    }
    (finished_root, diagnostics)
}

/// Exact size of one `Frame<'_>` entry for principled `O(D)` memory gates (`W16`).
#[cfg(test)]
pub(crate) fn frame_size() -> usize {
    std::mem::size_of::<Frame<'_>>()
}

/// Exact size of one prepass entry budget (`FtTask + slot + vals + arm_ft`) for `W16`.
#[cfg(test)]
pub(crate) fn prepass_entry_budget() -> usize {
    std::mem::size_of::<FtTask<'_>>() + std::mem::size_of::<usize>() + 2 * std::mem::size_of::<bool>()
}

/// Checks `FnOnce` affinity on one specialized concrete `HirFunction` instance (`INV-3.2`).
pub(crate) fn check_fnonce_instance(tcx: &TyCtx, function: &HirFunction) -> Vec<Diagnostic> {
    let arm_ft = compute_falls_through(&function.body);
    let mut checker = AffinityChecker::new(tcx, &function.name, arm_ft);
    for p in &function.params {
        checker.declare(&p.name, p.ty);
    }
    let (_, diagnostics) = run_frames(checker, &function.body, false);
    diagnostics
}

// ============================================================================
// Independent test-only reference oracle (`RefOracle`) — P0-3 (Rev 2.1)
// Completely independent of `ArmUf`, `ArmStatus`, `div_undo`, path compression,
// `arm_ft` pre-pass, and `WorkItem` stack!
// ============================================================================

#[cfg(test)]
mod oracle_tests {
    use super::*;
    use crate::ast::BindingKind;
    use crate::hir::HirParam;
    use std::collections::{BTreeMap, BTreeSet};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Decision {
        Ok,
        AlreadyMoved,
        InLoop,
        FnClosureCapturesFnOnce,
    }

    #[derive(Clone)]
    struct RefState {
        moved: BTreeMap<usize, bool>,
        loop_depth_of: BTreeMap<usize, u32>,
        next_id: usize,
        scopes: Vec<BTreeMap<String, Option<usize>>>,
        cur_loop_depth: u32,
        reachable: bool,
        /// Ids of `FnMut` bindings: a call asks only that they are still there.
        fn_mut: BTreeSet<usize>,
        /// Ids of `FnMut` captures of a closure that may run again: it may call them, never move them.
        held: BTreeSet<usize>,
    }

    /// Which single-owner contract a type has: `None` for a value that may be shared.
    fn owner_of(tcx: &TyCtx, ty: TyId) -> Option<ClosureKind> {
        tcx.closure_kind(ty).filter(|k| *k != ClosureKind::Fn)
    }

    impl RefState {
        fn new() -> Self {
            Self {
                moved: BTreeMap::new(),
                loop_depth_of: BTreeMap::new(),
                next_id: 0,
                scopes: vec![BTreeMap::new()],
                cur_loop_depth: 0,
                reachable: true,
                fn_mut: BTreeSet::new(),
                held: BTreeSet::new(),
            }
        }

        fn lookup(&self, name: &str) -> Option<usize> {
            for s in self.scopes.iter().rev() {
                if let Some(&opt) = s.get(name) {
                    return opt;
                }
            }
            None
        }

        fn declare(&mut self, name: &str, owner: Option<ClosureKind>) {
            if let Some(kind) = owner {
                let id = self.next_id;
                self.next_id += 1;
                if kind == ClosureKind::FnMut {
                    self.fn_mut.insert(id);
                }
                self.moved.insert(id, false);
                self.loop_depth_of.insert(id, self.cur_loop_depth);
                self.scopes.last_mut().unwrap().insert(name.to_string(), Some(id));
            } else {
                self.scopes.last_mut().unwrap().insert(name.to_string(), None);
            }
        }

        /// A use of `name` as a value: the move of a single owner.
        fn take(&mut self, id: usize) -> Decision {
            if *self.moved.get(&id).unwrap_or(&false) {
                Decision::AlreadyMoved
            } else if self.held.contains(&id) || *self.loop_depth_of.get(&id).unwrap_or(&0) < self.cur_loop_depth {
                Decision::InLoop
            } else {
                self.moved.insert(id, true);
                Decision::Ok
            }
        }

        /// A call of `name`: it uses up an `FnOnce` and leaves an `FnMut`.
        fn call(&mut self, id: usize) -> Decision {
            if !self.fn_mut.contains(&id) {
                self.take(id)
            } else if *self.moved.get(&id).unwrap_or(&false) {
                Decision::AlreadyMoved
            } else {
                Decision::Ok
            }
        }

        fn consume(&mut self, name: &str, site: usize, trace: &mut Vec<(usize, Decision)>) {
            if !self.reachable {
                return;
            }
            let Some(id) = self.lookup(name) else { return };
            let decision = self.take(id);
            trace.push((site, decision));
        }
    }

    fn oracle_block(tcx: &TyCtx, b: &HirBlock, st: &mut RefState, trace: &mut Vec<(usize, Decision)>) {
        st.scopes.push(BTreeMap::new());
        for s in &b.stmts {
            oracle_stmt(tcx, s, st, trace);
        }
        st.scopes.pop();
    }

    /// Independent recursive free-variable collector for `MoveBlock { captures: None }` in `RefOracle`
    /// (shares NO code with production `collect_free_fnonce_names`).
    fn oracle_free_names(body: &HirBlock, bound: &mut Vec<String>, out: &mut Vec<String>) {
        fn add(name: &str, bound: &[String], out: &mut Vec<String>) {
            if !bound.iter().any(|b| b == name) && !out.iter().any(|x| x == name) {
                out.push(name.to_string());
            }
        }
        fn pat_bind(p: &HirPat, bound: &mut Vec<String>) {
            match &p.kind {
                HirPatKind::Bind { name, .. } => bound.push(name.name.clone()),
                HirPatKind::Variant { fields, .. } => fields.iter().for_each(|f| pat_bind(f, bound)),
                HirPatKind::Some(inner) => pat_bind(inner, bound),
                HirPatKind::Wildcard | HirPatKind::Lit(_) | HirPatKind::None => {}
            }
        }
        fn expr(e: &HirExpr, bound: &mut Vec<String>, out: &mut Vec<String>) {
            match &e.kind {
                HirExprKind::Int { .. } | HirExprKind::Float { .. } | HirExprKind::Bool { .. } | HirExprKind::Str { .. } | HirExprKind::None => {}
                HirExprKind::Ident { name, use_kind } => {
                    if !matches!(use_kind, UseKind::Move | UseKind::Promote | UseKind::RefMove) {
                        add(name, bound, out);
                    }
                }
                HirExprKind::Unary { expr: i, .. } | HirExprKind::Some(i) | HirExprKind::RefCreate(i) | HirExprKind::ArenaToRef(i) | HirExprKind::RefToArena(i) | HirExprKind::ObjectField { receiver: i, .. } | HirExprKind::Field { receiver: i, .. } => expr(i, bound, out),
                HirExprKind::Index { receiver: a, index: b, .. } | HirExprKind::Binary { lhs: a, rhs: b, .. } => { expr(a, bound, out); expr(b, bound, out); }
                HirExprKind::Slice { receiver: a, lo: b, hi: c } => { expr(a, bound, out); expr(b, bound, out); expr(c, bound, out); }
                HirExprKind::ArrayLit { elements } | HirExprKind::ObjectConstruct { fields: elements, .. } | HirExprKind::EnumConstruct { fields: elements, .. } | HirExprKind::MakeClosure { captures: elements, .. } => {
                    elements.iter().for_each(|x| expr(x, bound, out));
                }
                HirExprKind::Call { callee, args } => {
                    if callee.direct_callee().is_none() { expr(callee, bound, out); }
                    args.iter().for_each(|x| expr(x, bound, out));
                }
                HirExprKind::If { cond, then_block, else_block } => {
                    expr(cond, bound, out);
                    oracle_free_names(then_block, bound, out);
                    if let Some(eb) = else_block { oracle_free_names(eb, bound, out); }
                }
                HirExprKind::PresenceMatch { bindings, some_block, none_block } => {
                    let saved = bound.len();
                    expr(&bindings.head.value, bound, out);
                    bound.push(bindings.head.name.name.clone());
                    for b in &bindings.tail { expr(&b.value, bound, out); bound.push(b.name.name.clone()); }
                    oracle_free_names(some_block, bound, out);
                    bound.truncate(saved);
                    if let Some(nb) = none_block { oracle_free_names(nb, bound, out); }
                }
                HirExprKind::Match { scrutinee, arms } => {
                    expr(scrutinee, bound, out);
                    for arm in arms {
                        let saved = bound.len();
                        pat_bind(&arm.pat, bound);
                        oracle_free_names(&arm.body, bound, out);
                        bound.truncate(saved);
                    }
                }
                HirExprKind::Closure { params, captures, body, is_move, .. } => {
                    if *is_move {
                        captures.iter().for_each(|c| add(&c.name, bound, out));
                    } else {
                        let saved = bound.len();
                        params.iter().for_each(|p| bound.push(p.name.clone()));
                        oracle_free_names(body, bound, out);
                        bound.truncate(saved);
                    }
                }
            }
        }
        let saved = bound.len();
        for s in &body.stmts {
            match s {
                HirStmt::Return { value } => if let Some(v) = value { expr(v, bound, out); },
                HirStmt::Break { .. } | HirStmt::Continue { .. } => {}
                HirStmt::Block(b) => oracle_free_names(b, bound, out),
                HirStmt::MoveBlock { captures, body } => {
                    let s2 = bound.len();
                    if let Some(caps) = captures {
                        for c in caps { add(c, bound, out); bound.push(c.clone()); }
                    }
                    oracle_free_names(body, bound, out);
                    bound.truncate(s2);
                }
                HirStmt::VarDecl { name, value, .. } => { expr(value, bound, out); bound.push(name.clone()); }
                HirStmt::Expr(e) => expr(e, bound, out),
                HirStmt::Assign { target, value } => {
                    match target {
                        crate::hir::HirAssignTarget::Name { name } => add(name, bound, out),
                        crate::hir::HirAssignTarget::Index { name, index } => { add(name, bound, out); expr(index, bound, out); }
                        crate::hir::HirAssignTarget::Field { receiver, .. } => expr(receiver, bound, out),
                    }
                    expr(value, bound, out);
                }
                HirStmt::For { name, iter, body } => {
                    expr(iter, bound, out);
                    let s2 = bound.len();
                    bound.push(name.clone());
                    oracle_free_names(body, bound, out);
                    bound.truncate(s2);
                }
                HirStmt::While { cond, body } => { expr(cond, bound, out); oracle_free_names(body, bound, out); }
            }
        }
        bound.truncate(saved);
    }

    fn oracle_stmt(tcx: &TyCtx, s: &HirStmt, st: &mut RefState, trace: &mut Vec<(usize, Decision)>) {
        match s {
            HirStmt::Return { value } => {
                if let Some(v) = value {
                    oracle_expr(tcx, v, st, trace);
                }
                st.reachable = false;
            }
            HirStmt::Break { .. } | HirStmt::Continue { .. } => st.reachable = false,
            HirStmt::Block(b) => oracle_block(tcx, b, st, trace),
            HirStmt::MoveBlock { captures, body } => {
                let caps: Vec<String> = match captures {
                    Some(c) => c.clone(),
                    None => {
                        let mut out = Vec::new();
                        let mut bound = Vec::new();
                        oracle_free_names(body, &mut bound, &mut out);
                        out
                    }
                };
                let mut live_caps = Vec::new();
                for name in &caps {
                    if let Some(id) = st.lookup(name) {
                        st.consume(name, body.span.map_or(0, |s| s.start), trace);
                        let kind = if st.fn_mut.contains(&id) { ClosureKind::FnMut } else { ClosureKind::FnOnce };
                        live_caps.push((name.clone(), kind));
                    }
                }
                if !live_caps.is_empty() {
                    st.scopes.push(BTreeMap::new());
                    for (name, kind) in live_caps {
                        st.declare(&name, Some(kind));
                    }
                    oracle_block(tcx, body, st, trace);
                    st.scopes.pop();
                } else {
                    oracle_block(tcx, body, st, trace);
                }
            }
            HirStmt::VarDecl { name, ty, value, .. } => {
                oracle_expr(tcx, value, st, trace);
                st.declare(name, owner_of(tcx, *ty));
            }
            HirStmt::Expr(e) => oracle_expr(tcx, e, st, trace),
            HirStmt::Assign { value, .. } => oracle_expr(tcx, value, st, trace),
            HirStmt::For { name, iter, body } => {
                oracle_expr(tcx, iter, st, trace);
                let saved_reach = st.reachable;
                let mut inner = st.clone();
                inner.cur_loop_depth += 1;
                inner.scopes.push(BTreeMap::new());
                inner.declare(name, None);
                oracle_block(tcx, body, &mut inner, trace);
                // Any outer binding cannot legally move in loop; `st` retains outer state.
                st.reachable = saved_reach;
            }
            HirStmt::While { cond, body } => {
                let saved_reach = st.reachable;
                let mut inner = st.clone();
                inner.cur_loop_depth += 1;
                oracle_expr(tcx, cond, &mut inner, trace);
                oracle_block(tcx, body, &mut inner, trace);
                st.reachable = saved_reach;
            }
        }
    }

    fn oracle_join(base: &RefState, arms: &[RefState]) -> RefState {
        let falling: Vec<&RefState> = arms.iter().filter(|a| a.reachable).collect();
        if falling.is_empty() {
            let mut out = base.clone();
            out.reachable = false;
            return out;
        }
        let mut out = base.clone();
        out.reachable = true;
        for (&id, moved) in &mut out.moved {
            *moved = falling.iter().any(|a| *a.moved.get(&id).unwrap_or(&false));
        }
        out
    }

    fn oracle_expr(tcx: &TyCtx, e: &HirExpr, st: &mut RefState, trace: &mut Vec<(usize, Decision)>) {
        match &e.kind {
            HirExprKind::Int { .. } | HirExprKind::Bool { .. } | HirExprKind::None => {}
            HirExprKind::Ident { name, use_kind } => {
                if !matches!(use_kind, UseKind::Borrow) {
                    let site = e.span.map_or(0, |s| s.start);
                    st.consume(name, site, trace);
                }
            }
            HirExprKind::Unary { op: crate::ast::UnaryOp::Borrow { .. }, expr: inner } => {
                for sub in borrow_subexprs(inner) {
                    oracle_expr(tcx, sub, st, trace);
                }
            }
            HirExprKind::Binary { op: BinOp::And | BinOp::Or | BinOp::Elvis, lhs, rhs } => {
                oracle_expr(tcx, lhs, st, trace);
                let mut rhs_st = st.clone();
                oracle_expr(tcx, rhs, &mut rhs_st, trace);
                let skip_st = st.clone();
                *st = oracle_join(st, &[rhs_st, skip_st]);
            }
            HirExprKind::Binary { lhs, rhs, .. } => {
                oracle_expr(tcx, lhs, st, trace);
                oracle_expr(tcx, rhs, st, trace);
            }
            HirExprKind::Call { callee, args } => {
                match &callee.kind {
                    HirExprKind::Ident { name, .. } if callee.direct_callee().is_none() => {
                        if let (true, Some(id)) = (st.reachable, st.lookup(name)) {
                            let decision = st.call(id);
                            trace.push((callee.span.map_or(0, |s| s.start), decision));
                        }
                    }
                    _ if callee.direct_callee().is_none() => oracle_expr(tcx, callee, st, trace),
                    _ => {}
                }
                for a in args {
                    oracle_expr(tcx, a, st, trace);
                }
            }
            HirExprKind::If { cond, then_block, else_block } => {
                oracle_expr(tcx, cond, st, trace);
                let mut t_st = st.clone();
                oracle_block(tcx, then_block, &mut t_st, trace);
                let mut e_st = st.clone();
                if let Some(eb) = else_block {
                    oracle_block(tcx, eb, &mut e_st, trace);
                }
                *st = oracle_join(st, &[t_st, e_st]);
            }
            HirExprKind::Match { scrutinee, arms } => {
                oracle_expr(tcx, scrutinee, st, trace);
                let mut results = Vec::new();
                for arm in arms {
                    let mut a_st = st.clone();
                    oracle_block(tcx, &arm.body, &mut a_st, trace);
                    results.push(a_st);
                }
                *st = oracle_join(st, &results);
            }
            HirExprKind::PresenceMatch { bindings, some_block, none_block } => {
                oracle_expr(tcx, &bindings.head.value, st, trace);
                if !bindings.tail.is_empty() {
                    let saved_reach = st.reachable;
                    st.scopes.push(BTreeMap::new());
                    st.declare(&bindings.head.name.name, owner_of(tcx, bindings.head.binding_ty));
                    for b in &bindings.tail {
                        oracle_expr(tcx, &b.value, st, trace);
                        st.declare(&b.name.name, owner_of(tcx, b.binding_ty));
                    }
                    st.scopes.pop();
                    st.reachable = saved_reach;
                }
                let mut s_st = st.clone();
                s_st.scopes.push(BTreeMap::new());
                s_st.declare(&bindings.head.name.name, owner_of(tcx, bindings.head.binding_ty));
                for b in &bindings.tail {
                    s_st.declare(&b.name.name, owner_of(tcx, b.binding_ty));
                }
                oracle_block(tcx, some_block, &mut s_st, trace);
                s_st.scopes.pop();
                let mut n_st = st.clone();
                if let Some(nb) = none_block {
                    oracle_block(tcx, nb, &mut n_st, trace);
                }
                *st = oracle_join(st, &[s_st, n_st]);
            }
            HirExprKind::Closure { params, body, is_move, captures, .. } => {
                let kind = tcx.closure_kind(e.ty).unwrap_or(ClosureKind::Fn);
                let site = e.span.map_or(0, |s| s.start);
                for c in captures {
                    match owner_of(tcx, c.ty) {
                        Some(ClosureKind::FnOnce) if kind < ClosureKind::FnOnce => trace.push((site, Decision::FnClosureCapturesFnOnce)),
                        Some(_) if *is_move || c.mode == CaptureMode::InPlace => st.consume(&c.name, site, trace),
                        _ => {}
                    }
                }
                let mut inner = RefState::new();
                for c in captures {
                    inner.declare(&c.name, owner_of(tcx, c.ty));
                    let borrows = !*is_move && c.mode != CaptureMode::InPlace;
                    if let (true, Some(id)) = (kind < ClosureKind::FnOnce || borrows, inner.lookup(&c.name)) {
                        if inner.fn_mut.contains(&id) {
                            inner.held.insert(id);
                        }
                    }
                }
                for p in params {
                    inner.declare(&p.name, owner_of(tcx, p.ty));
                }
                oracle_block(tcx, body, &mut inner, trace);
            }
            _ => {}
        }
    }

    /// Runs the production `AffinityChecker` and extracts the same per-site decision trace & exit moved set.
    fn run_prod(tcx: &TyCtx, func: &HirFunction) -> (Vec<(usize, Decision)>, BTreeSet<String>) {
        let arm_ft = compute_falls_through(&func.body);
        let mut checker = AffinityChecker::new(tcx, &func.name, arm_ft);
        for p in &func.params {
            checker.declare(&p.name, p.ty);
        }
        let (finished, diagnostics) = run_frames(checker, &func.body, true);
        let mut checker = finished.expect("root checker");
        let mut errors_by_site: BTreeMap<usize, Decision> = BTreeMap::new();
        for d in &diagnostics {
            let site = d.span.map_or(0, |s| s.start);
            let dec = if d.message.contains("after move") {
                Decision::AlreadyMoved
            } else if d.message.contains("inside a loop") || d.message.contains("may run again") {
                Decision::InLoop
            } else {
                Decision::FnClosureCapturesFnOnce
            };
            errors_by_site.insert(site, dec);
        }
        // Collect final moved names for top-level params.
        let mut moved_exit = BTreeSet::new();
        for p in &func.params {
            if let Some(&id) = checker.name_to_id.get(p.name.as_str()) {
                if checker.is_moved(id) {
                    moved_exit.insert(p.name.clone());
                }
            }
        }
        let errs: Vec<(usize, Decision)> = errors_by_site.into_iter().collect();
        (errs, moved_exit)
    }

    fn run_oracle(tcx: &TyCtx, func: &HirFunction) -> (Vec<(usize, Decision)>, BTreeSet<String>) {
        let mut st = RefState::new();
        let mut trace = Vec::new();
        for p in &func.params {
            st.declare(&p.name, owner_of(tcx, p.ty));
        }
        oracle_block(tcx, &func.body, &mut st, &mut trace);
        let mut moved_exit = BTreeSet::new();
        for p in &func.params {
            if let Some(id) = st.lookup(&p.name) {
                if *st.moved.get(&id).unwrap_or(&false) {
                    moved_exit.insert(p.name.clone());
                }
            }
        }
        let errs: Vec<(usize, Decision)> = trace
            .into_iter()
            .filter(|(_, d)| *d != Decision::Ok)
            .collect();
        (errs, moved_exit)
    }

    struct SplitMix64(u64);
    impl SplitMix64 {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^ (z >> 31)
        }
        fn pick(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
    }

    fn mk_consume(name: &str, ty: TyId, site: &mut usize) -> HirExpr {
        *site += 1;
        HirExpr::spanned(
            HirExprKind::Ident { name: name.to_string(), use_kind: UseKind::Move },
            ty,
            Span { start: *site, end: *site + 1 },
        )
    }

    fn gen_block(
        rng: &mut SplitMix64,
        depth: usize,
        in_loop: bool,
        fnonce_ty: TyId,
        int_ty: TyId,
        bool_ty: TyId,
        site: &mut usize,
    ) -> HirBlock {
        let names = ["f0", "f1", "f2"];
        let len = 1 + rng.pick(4);
        let mut stmts = Vec::with_capacity(len);
        for _ in 0..len {
            let choice = if depth == 0 { rng.pick(5) } else { rng.pick(11) };
            let stmt = match choice {
                0 | 1 => HirStmt::Expr(mk_consume(names[rng.pick(3)], fnonce_ty, site)),
                2 => HirStmt::Return { value: Some(HirExpr::new(HirExprKind::Int { value: 0 }, int_ty)) },
                3 if in_loop => HirStmt::Break { span: Span::default() },
                4 if in_loop => HirStmt::Continue { span: Span::default() },
                3 | 4 => HirStmt::VarDecl {
                    kind: BindingKind::Val,
                    name: names[rng.pick(3)].to_string(),
                    ty: if rng.pick(2) == 0 { fnonce_ty } else { int_ty },
                    value: HirExpr::new(HirExprKind::Int { value: 1 }, int_ty),
                },
                5 => {
                    // If with or without else
                    let then_b = gen_block(rng, depth - 1, in_loop, fnonce_ty, int_ty, bool_ty, site);
                    let else_b = (rng.pick(2) == 0).then(|| gen_block(rng, depth - 1, in_loop, fnonce_ty, int_ty, bool_ty, site));
                    HirStmt::Expr(HirExpr::new(
                        HirExprKind::If {
                            cond: Box::new(HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)),
                            then_block: then_b,
                            else_block: else_b,
                        },
                        int_ty,
                    ))
                }
                6 => {
                    // Short-circuit `&&` or `||`
                    let op = if rng.pick(2) == 0 { BinOp::And } else { BinOp::Or };
                    let lhs = if rng.pick(2) == 0 {
                        mk_consume(names[rng.pick(3)], fnonce_ty, site)
                    } else {
                        HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)
                    };
                    let rhs = if rng.pick(3) == 0 {
                        let inner = gen_block(rng, depth - 1, in_loop, fnonce_ty, int_ty, bool_ty, site);
                        HirExpr::new(
                            HirExprKind::If {
                                cond: Box::new(HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)),
                                then_block: inner,
                                else_block: None,
                            },
                            bool_ty,
                        )
                    } else {
                        mk_consume(names[rng.pick(3)], fnonce_ty, site)
                    };
                    HirStmt::Expr(HirExpr::new(
                        HirExprKind::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) },
                        bool_ty,
                    ))
                }
                7 => {
                    // `while` with possible consumption in cond!
                    let cond = if rng.pick(2) == 0 {
                        mk_consume(names[rng.pick(3)], fnonce_ty, site)
                    } else {
                        HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)
                    };
                    let body = gen_block(rng, depth - 1, true, fnonce_ty, int_ty, bool_ty, site);
                    HirStmt::While { cond, body }
                }
                8 => {
                    // `for` with possible consumption in `iter` (single eval!)
                    let iter = if rng.pick(2) == 0 {
                        mk_consume(names[rng.pick(3)], fnonce_ty, site)
                    } else {
                        HirExpr::new(HirExprKind::Int { value: 3 }, int_ty)
                    };
                    let body = gen_block(rng, depth - 1, true, fnonce_ty, int_ty, bool_ty, site);
                    HirStmt::For { name: "i".to_string(), iter, body }
                }
                9 => {
                    // 3-arm Match
                    let arms = (0..3)
                        .map(|_| crate::hir::HirArm {
                            pat: HirPat { kind: HirPatKind::Wildcard, ty: int_ty, span: Span::default() },
                            body: gen_block(rng, depth - 1, in_loop, fnonce_ty, int_ty, bool_ty, site),
                        })
                        .collect();
                    HirStmt::Expr(HirExpr::new(
                        HirExprKind::Match {
                            scrutinee: Box::new(HirExpr::new(HirExprKind::Int { value: 0 }, int_ty)),
                            arms,
                        },
                        int_ty,
                    ))
                }
                _ => {
                    // Nested block with shadowing
                    HirStmt::Block(gen_block(rng, depth - 1, in_loop, fnonce_ty, int_ty, bool_ty, site))
                }
            };
            stmts.push(stmt);
        }
        HirBlock { stmts, ..HirBlock::default() }
    }

    fn verify_against_oracle(tcx: &TyCtx, func: &HirFunction, label: &str) {
        let (prod_errs, prod_exit) = run_prod(tcx, func);
        let (oracle_errs, oracle_exit) = run_oracle(tcx, func);
        assert_eq!(
            prod_errs, oracle_errs,
            "{label}: decision trace mismatch!\nprod:   {prod_errs:?}\noracle: {oracle_errs:?}"
        );
        assert_eq!(
            prod_exit, oracle_exit,
            "{label}: exit moved set mismatch!\nprod:   {prod_exit:?}\noracle: {oracle_exit:?}"
        );
    }

    #[test]
    fn oracle_10000_deterministic_cfg_cases_match_production_analyzer() {
        let mut tcx = TyCtx::new(&Default::default());
        let int_ty = tcx.prim_id(crate::hir::Prim::I32);
        let bool_ty = tcx.prim_id(crate::hir::Prim::Bool);
        let fnonce_ty = tcx.func_of(ClosureKind::FnOnce, vec![], int_ty);

        for seed in 0u64..10_000 {
            let mut rng = SplitMix64(0x555A_0000u64.wrapping_add(seed));
            let mut site = 0usize;
            let body = gen_block(&mut rng, 4, false, fnonce_ty, int_ty, bool_ty, &mut site);
            let func = HirFunction {
                name: format!("gen_{seed}"),
                generics: Vec::new(),
                name_span: Span::default(),
                source: None,
                params: ["f0", "f1", "f2"]
                    .iter()
                    .map(|&n| HirParam { kind: BindingKind::Val, name: n.to_string(), ty: fnonce_ty })
                    .collect(),
                env_params: None,
                env_modes: Vec::new(),
                return_ty: int_ty,
                callable_rets: Vec::new(),
                body,
            };
            verify_against_oracle(&tcx, &func, &format!("seed={seed}"));
        }
    }

    #[test]
    fn oracle_exhaustive_small_nested_branch_and_loop_structures() {
        let mut tcx = TyCtx::new(&Default::default());
        let int_ty = tcx.prim_id(crate::hir::Prim::I32);
        let bool_ty = tcx.prim_id(crate::hir::Prim::Bool);
        let fnonce_ty = tcx.func_of(ClosureKind::FnOnce, vec![], int_ty);

        // 5 primitive actions: 0=nop, 1=consume(f0), 2=consume(f1), 3=consume(f0)+return, 4=return
        let mk_arm = |code: usize, site: &mut usize| -> HirBlock {
            let stmts = match code {
                0 => vec![],
                1 => vec![HirStmt::Expr(mk_consume("f0", fnonce_ty, site))],
                2 => vec![HirStmt::Expr(mk_consume("f1", fnonce_ty, site))],
                3 => vec![
                    HirStmt::Expr(mk_consume("f0", fnonce_ty, site)),
                    HirStmt::Return { value: Some(HirExpr::new(HirExprKind::Int { value: 0 }, int_ty)) },
                ],
                _ => vec![HirStmt::Return { value: Some(HirExpr::new(HirExprKind::Int { value: 0 }, int_ty)) }],
            };
            HirBlock { stmts, ..HirBlock::default() }
        };

        // Exhaustive 5^4 = 625 combinations of:
        // if (c1) { arm_a } else { if (c2) { arm_b } else { arm_c }; arm_d }; consume(f0); consume(f1)
        let mut count = 0usize;
        for a in 0..5 {
            for b in 0..5 {
                for c in 0..5 {
                    for d in 0..5 {
                        let mut site = 0usize;
                        let arm_a = mk_arm(a, &mut site);
                        let inner_if = HirStmt::Expr(HirExpr::new(
                            HirExprKind::If {
                                cond: Box::new(HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)),
                                then_block: mk_arm(b, &mut site),
                                else_block: Some(mk_arm(c, &mut site)),
                            },
                            int_ty,
                        ));
                        let mut else_stmts = vec![inner_if];
                        else_stmts.extend(mk_arm(d, &mut site).stmts);
                        let outer_if = HirStmt::Expr(HirExpr::new(
                            HirExprKind::If {
                                cond: Box::new(HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)),
                                then_block: arm_a,
                                else_block: Some(HirBlock { stmts: else_stmts, ..HirBlock::default() }),
                            },
                            int_ty,
                        ));
                        let body = HirBlock {
                            stmts: vec![
                                outer_if,
                                HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)),
                                HirStmt::Expr(mk_consume("f1", fnonce_ty, &mut site)),
                            ],
                            ..HirBlock::default()
                        };
                        let func = HirFunction {
                            name: format!("exh_{a}_{b}_{c}_{d}"),
                            generics: Vec::new(),
                            name_span: Span::default(),
                            source: None,
                            params: ["f0", "f1"]
                                .iter()
                                .map(|&n| HirParam { kind: BindingKind::Val, name: n.to_string(), ty: fnonce_ty })
                                .collect(),
                            env_params: None,
                            env_modes: Vec::new(),
                            return_ty: int_ty,
                            callable_rets: Vec::new(),
                            body,
                        };
                        verify_against_oracle(&tcx, &func, &format!("exh({a},{b},{c},{d})"));
                        count += 1;
                    }
                }
            }
        }
        assert_eq!(count, 625);
    }

    // ========================================================================
    // P1-8: Extended RefOracle — checkpoints of ALL live bindings, nested
    // closures with mixed CaptureMode, shadowing, concrete vs generic contracts,
    // PresenceMatch multi-binding, and diverging For.iter!
    // ========================================================================

    type Checkpoint = (usize, Decision, BTreeMap<String, bool>);

    fn snapshot_oracle(st: &RefState) -> BTreeMap<String, bool> {
        let mut out = BTreeMap::new();
        for scope in &st.scopes {
            for (name, opt) in scope {
                match opt {
                    Some(id) => {
                        out.insert(name.clone(), *st.moved.get(id).unwrap_or(&false));
                    }
                    None => {
                        out.remove(name);
                    }
                }
            }
        }
        out
    }

    fn snapshot_prod(checker: &mut AffinityChecker<'_>) -> BTreeMap<String, bool> {
        let entries: Vec<(String, BindingId)> = checker
            .name_to_id
            .iter()
            .map(|(k, v)| ((*k).to_string(), *v))
            .collect();
        let mut out = BTreeMap::new();
        for (name, id) in entries {
            out.insert(name, checker.is_moved(id));
        }
        out
    }

    fn oracle_cp_expr(tcx: &TyCtx, e: &HirExpr, st: &mut RefState, cps: &mut Vec<Checkpoint>) {
        match &e.kind {
            HirExprKind::Int { .. } | HirExprKind::Bool { .. } | HirExprKind::None => {}
            HirExprKind::Ident { name, use_kind } => {
                if !matches!(use_kind, UseKind::Borrow) && st.reachable {
                    let site = e.span.map_or(0, |s| s.start);
                    if let Some(id) = st.lookup(name) {
                        let snap = snapshot_oracle(st);
                        let dec = st.take(id);
                        cps.push((site, dec, snap));
                    }
                }
            }
            HirExprKind::Unary { op: crate::ast::UnaryOp::Borrow { .. }, expr: inner } => {
                for sub in borrow_subexprs(inner) {
                    oracle_cp_expr(tcx, sub, st, cps);
                }
            }
            HirExprKind::Binary { op: BinOp::And | BinOp::Or | BinOp::Elvis, lhs, rhs } => {
                oracle_cp_expr(tcx, lhs, st, cps);
                let mut rhs_st = st.clone();
                oracle_cp_expr(tcx, rhs, &mut rhs_st, cps);
                let skip_st = st.clone();
                *st = oracle_join(st, &[rhs_st, skip_st]);
            }
            HirExprKind::Binary { lhs, rhs, .. } => {
                oracle_cp_expr(tcx, lhs, st, cps);
                oracle_cp_expr(tcx, rhs, st, cps);
            }
            HirExprKind::Call { callee, args } => {
                match &callee.kind {
                    HirExprKind::Ident { name, .. } if callee.direct_callee().is_none() => {
                        if let (true, Some(id)) = (st.reachable, st.lookup(name)) {
                            let snap = snapshot_oracle(st);
                            let decision = st.call(id);
                            cps.push((callee.span.map_or(0, |s| s.start), decision, snap));
                        }
                    }
                    _ if callee.direct_callee().is_none() => oracle_cp_expr(tcx, callee, st, cps),
                    _ => {}
                }
                for a in args {
                    oracle_cp_expr(tcx, a, st, cps);
                }
            }
            HirExprKind::If { cond, then_block, else_block } => {
                oracle_cp_expr(tcx, cond, st, cps);
                let mut t_st = st.clone();
                oracle_cp_block(tcx, then_block, &mut t_st, cps);
                let mut e_st = st.clone();
                if let Some(eb) = else_block {
                    oracle_cp_block(tcx, eb, &mut e_st, cps);
                }
                *st = oracle_join(st, &[t_st, e_st]);
            }
            HirExprKind::PresenceMatch { bindings, some_block, none_block } => {
                oracle_cp_expr(tcx, &bindings.head.value, st, cps);
                if !bindings.tail.is_empty() {
                    let saved_reach = st.reachable;
                    st.scopes.push(BTreeMap::new());
                    st.declare(&bindings.head.name.name, owner_of(tcx, bindings.head.binding_ty));
                    for b in &bindings.tail {
                        oracle_cp_expr(tcx, &b.value, st, cps);
                        st.declare(&b.name.name, owner_of(tcx, b.binding_ty));
                    }
                    st.scopes.pop();
                    st.reachable = saved_reach;
                }
                let mut s_st = st.clone();
                s_st.scopes.push(BTreeMap::new());
                s_st.declare(&bindings.head.name.name, owner_of(tcx, bindings.head.binding_ty));
                for b in &bindings.tail {
                    s_st.declare(&b.name.name, owner_of(tcx, b.binding_ty));
                }
                oracle_cp_block(tcx, some_block, &mut s_st, cps);
                s_st.scopes.pop();
                let mut n_st = st.clone();
                if let Some(nb) = none_block {
                    oracle_cp_block(tcx, nb, &mut n_st, cps);
                }
                *st = oracle_join(st, &[s_st, n_st]);
            }
            HirExprKind::Match { scrutinee, arms } => {
                oracle_cp_expr(tcx, scrutinee, st, cps);
                let mut results = Vec::new();
                for arm in arms {
                    let mut a_st = st.clone();
                    oracle_cp_block(tcx, &arm.body, &mut a_st, cps);
                    results.push(a_st);
                }
                *st = oracle_join(st, &results);
            }
            HirExprKind::Closure { params, body, is_move, captures, .. } => {
                let kind = tcx.closure_kind(e.ty).unwrap_or(ClosureKind::Fn);
                let site = e.span.map_or(0, |s| s.start);
                for c in captures {
                    if owner_of(tcx, c.ty).is_some() {
                        if tcx.is_fnonce(c.ty) && kind < ClosureKind::FnOnce {
                            cps.push((site, Decision::FnClosureCapturesFnOnce, snapshot_oracle(st)));
                        } else if (*is_move || c.mode == CaptureMode::InPlace) && st.reachable {
                            if let Some(id) = st.lookup(&c.name) {
                                let snap = snapshot_oracle(st);
                                let dec = st.take(id);
                                cps.push((site, dec, snap));
                            }
                        }
                    }
                }
                let mut inner = RefState::new();
                for c in captures {
                    inner.declare(&c.name, owner_of(tcx, c.ty));
                    let borrows = !*is_move && c.mode != CaptureMode::InPlace;
                    if let (true, Some(id)) = (kind < ClosureKind::FnOnce || borrows, inner.lookup(&c.name)) {
                        if inner.fn_mut.contains(&id) {
                            inner.held.insert(id);
                        }
                    }
                }
                for p in params {
                    inner.declare(&p.name, owner_of(tcx, p.ty));
                }
                oracle_cp_block(tcx, body, &mut inner, cps);
            }
            _ => {}
        }
    }

    fn oracle_cp_block(tcx: &TyCtx, b: &HirBlock, st: &mut RefState, cps: &mut Vec<Checkpoint>) {
        st.scopes.push(BTreeMap::new());
        for s in &b.stmts {
            match s {
                HirStmt::Return { value } => {
                    if let Some(v) = value {
                        oracle_cp_expr(tcx, v, st, cps);
                    }
                    st.reachable = false;
                }
                HirStmt::Break { .. } | HirStmt::Continue { .. } => st.reachable = false,
                HirStmt::Block(inner) => oracle_cp_block(tcx, inner, st, cps),
                HirStmt::MoveBlock { captures, body } => {
                    let caps: Vec<String> = match captures {
                        Some(c) => c.clone(),
                        None => {
                            let mut out = Vec::new();
                            let mut bound = Vec::new();
                            oracle_free_names(body, &mut bound, &mut out);
                            out
                        }
                    };
                    let mut live_caps = Vec::new();
                    for name in &caps {
                        if st.reachable {
                            if let Some(id) = st.lookup(name) {
                                let site = body.span.map_or(0, |s| s.start);
                                let snap = snapshot_oracle(st);
                                let dec = st.take(id);
                                cps.push((site, dec, snap));
                                let kind = if st.fn_mut.contains(&id) { ClosureKind::FnMut } else { ClosureKind::FnOnce };
                                live_caps.push((name.clone(), kind));
                            }
                        }
                    }
                    if !live_caps.is_empty() {
                        st.scopes.push(BTreeMap::new());
                        for (name, kind) in live_caps {
                            st.declare(&name, Some(kind));
                        }
                        oracle_cp_block(tcx, body, st, cps);
                        st.scopes.pop();
                    } else {
                        oracle_cp_block(tcx, body, st, cps);
                    }
                }
                HirStmt::VarDecl { name, ty, value, .. } => {
                    oracle_cp_expr(tcx, value, st, cps);
                    st.declare(name, owner_of(tcx, *ty));
                }
                HirStmt::Expr(e) => oracle_cp_expr(tcx, e, st, cps),
                HirStmt::Assign { value, .. } => oracle_cp_expr(tcx, value, st, cps),
                HirStmt::For { name, iter, body } => {
                    oracle_cp_expr(tcx, iter, st, cps);
                    let saved_reach = st.reachable;
                    let mut inner = st.clone();
                    inner.cur_loop_depth += 1;
                    inner.scopes.push(BTreeMap::new());
                    inner.declare(name, None);
                    oracle_cp_block(tcx, body, &mut inner, cps);
                    st.reachable = saved_reach;
                }
                HirStmt::While { cond, body } => {
                    let saved_reach = st.reachable;
                    let mut inner = st.clone();
                    inner.cur_loop_depth += 1;
                    oracle_cp_expr(tcx, cond, &mut inner, cps);
                    oracle_cp_block(tcx, body, &mut inner, cps);
                    st.reachable = saved_reach;
                }
            }
        }
        st.scopes.pop();
    }

    fn run_prod_checkpoints(tcx: &TyCtx, func: &HirFunction) -> Vec<Checkpoint> {
        let arm_ft = compute_falls_through(&func.body);
        let mut root_checker = AffinityChecker::new(tcx, &func.name, arm_ft);
        for p in &func.params {
            root_checker.declare(&p.name, p.ty);
        }
        let mut cps = Vec::new();
        let mut diagnostics = Vec::new();
        let mut frames = vec![Frame {
            checker: root_checker,
            work: vec![WorkItem::Block(&func.body)],
            last_bytes: 0,
        }];
        while let Some(top) = frames.last_mut() {
            let Some(item) = top.work.pop() else {
                let done = frames.pop().unwrap();
                assert_eq!(done.checker.arm_ft_cursor, done.checker.arm_ft.len());
                continue;
            };
            // Snapshot live bindings + capture diagnostic delta right before each consumption site.
            let mut cp_site: Option<usize> = None;
            let mut pre_snap: Option<BTreeMap<String, bool>> = None;
            let mut clo_sites: Vec<usize> = Vec::new();
            let mut pre_clo_snap: Option<BTreeMap<String, bool>> = None;
            if let WorkItem::Expr(e) = &item {
                match &e.kind {
                    HirExprKind::Ident { name, use_kind }
                        if !matches!(use_kind, UseKind::Borrow)
                            && !top.checker.unreachable
                            && top.checker.name_to_id.contains_key(name.as_str()) =>
                    {
                        cp_site = Some(e.span.map_or(0, |s| s.start));
                        pre_snap = Some(snapshot_prod(&mut top.checker));
                    }
                    HirExprKind::Closure { captures, is_move, .. } => {
                        let kind = tcx.closure_kind(e.ty).unwrap_or(ClosureKind::Fn);
                        let site = e.span.map_or(0, |s| s.start);
                        for c in captures {
                            if tcx.is_single_owner(c.ty) {
                                if (tcx.is_fnonce(c.ty) && kind < ClosureKind::FnOnce)
                                    || ((*is_move || c.mode == CaptureMode::InPlace)
                                        && !top.checker.unreachable
                                        && top.checker.name_to_id.contains_key(c.name.as_str()))
                                {
                                    clo_sites.push(site);
                                }
                            }
                        }
                        if !clo_sites.is_empty() {
                            pre_clo_snap = Some(snapshot_prod(&mut top.checker));
                        }
                    }
                    _ => {}
                }
            }
            if let WorkItem::CallIdent(name, span) = &item {
                if !top.checker.unreachable && top.checker.name_to_id.contains_key(*name) {
                    cp_site = Some(span.map_or(0, |s| s.start));
                    pre_snap = Some(snapshot_prod(&mut top.checker));
                }
            }
            let prev_diags = diagnostics.len();
            let spawned = top.checker.step_work(item, &mut top.work, &mut diagnostics);
            if let (Some(site), Some(snap)) = (cp_site, pre_snap) {
                let dec = if diagnostics.len() > prev_diags {
                    let msg = &diagnostics[prev_diags].message;
                    if msg.contains("after move") {
                        Decision::AlreadyMoved
                    } else if msg.contains("inside a loop") || msg.contains("may run again") {
                        Decision::InLoop
                    } else {
                        Decision::FnClosureCapturesFnOnce
                    }
                } else {
                    Decision::Ok
                };
                cps.push((site, dec, snap));
            } else if let Some(snap) = pre_clo_snap {
                for (k, site) in clo_sites.into_iter().enumerate() {
                    let dec = if let Some(d) = diagnostics.get(prev_diags + k) {
                        if d.message.contains("after move") {
                            Decision::AlreadyMoved
                        } else if d.message.contains("inside a loop") || d.message.contains("may run again") {
                            Decision::InLoop
                        } else {
                            Decision::FnClosureCapturesFnOnce
                        }
                    } else {
                        Decision::Ok
                    };
                    cps.push((site, dec, snap.clone()));
                }
            }
            #[allow(unused_mut)]
        if let Some(mut child) = spawned {
                frames.push(child);
            }
        }
        cps
    }

    fn verify_checkpoints(tcx: &TyCtx, func: &HirFunction, label: &str) {
        let prod = run_prod_checkpoints(tcx, func);
        let mut st = RefState::new();
        for p in &func.params {
            st.declare(&p.name, owner_of(tcx, p.ty));
        }
        let mut oracle = Vec::new();
        oracle_cp_block(tcx, &func.body, &mut st, &mut oracle);
        assert_eq!(prod, oracle, "{label}: checkpoint mismatch!\nprod:   {prod:?}\noracle: {oracle:?}");
    }

    #[test]
    fn oracle_extended_closures_shadowing_checkpoints_presence_and_generic_contracts() {
        let mut tcx = TyCtx::new(&Default::default());
        let int_ty = tcx.prim_id(crate::hir::Prim::I32);
        let bool_ty = tcx.prim_id(crate::hir::Prim::Bool);
        let fnonce_ty = tcx.func_of(ClosureKind::FnOnce, vec![], int_ty);
        let fn_ty = tcx.func_of(ClosureKind::Fn, vec![], int_ty);
        let ref_int = tcx.arena_ref(int_ty);

        let clo_once = tcx.closure(vec![], int_ty, ClosureKind::FnOnce, false, vec![fnonce_ty]);
        let clo_fn = tcx.closure(vec![], int_ty, ClosureKind::Fn, false, vec![fnonce_ty]);
        let clo_move_once = tcx.closure(vec![], int_ty, ClosureKind::FnOnce, true, vec![fnonce_ty]);

        let mk_fn = |name: &str, params: Vec<(&str, TyId)>, body: HirBlock| HirFunction {
            name: name.to_string(),
            generics: Vec::new(),
            name_span: Span::default(),
            source: None,
            params: params.into_iter().map(|(n, ty)| HirParam { kind: BindingKind::Val, name: n.to_string(), ty }).collect(),
            env_params: None,
            env_modes: Vec::new(),
            return_ty: int_ty,
            callable_rets: Vec::new(),
            body,
        };

        // 1. Nested closures with mixed CaptureMode (ByValue + ByAddress + InPlace) and outer FnOnce consumption.
        let mut site = 0usize;
        let inner_body = HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)), HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site))], ..HirBlock::default() };
        let nested_body = HirBlock {
            stmts: vec![
                HirStmt::Expr(HirExpr::spanned(
                    HirExprKind::Closure {
                        id: crate::span::AstId::DUMMY,
                        params: vec![HirParam { kind: BindingKind::Val, name: "p".into(), ty: fnonce_ty }],
                        body: inner_body,
                        is_move: false,
                        captures: vec![
                            crate::hir::HirCapture { name: "x".into(), ty: int_ty, mode: CaptureMode::ByValue, span: None },
                            crate::hir::HirCapture { name: "w".into(), ty: int_ty, mode: CaptureMode::ByAddress, span: None },
                            crate::hir::HirCapture { name: "f0".into(), ty: fnonce_ty, mode: CaptureMode::InPlace, span: None },
                        ],
                    },
                    clo_once,
                    Span { start: 100, end: 101 },
                )),
                HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)),
            ],
            ..HirBlock::default()
        };
        verify_checkpoints(&tcx, &mk_fn("nested_mixed", vec![("f0", fnonce_ty), ("x", int_ty), ("w", int_ty)], nested_body), "nested_mixed");

        // 2. Fn closure capturing FnOnce rejected + move FnOnce closure consumes outer binding.
        let mut site = 200usize;
        let bad_fn_cap = HirBlock {
            stmts: vec![
                HirStmt::Expr(HirExpr::spanned(
                    HirExprKind::Closure {
                        id: crate::span::AstId::DUMMY,
                        params: vec![],
                        body: HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site))], ..HirBlock::default() },
                        is_move: false,
                        captures: vec![crate::hir::HirCapture { name: "f0".into(), ty: fnonce_ty, mode: CaptureMode::ByValue, span: None }],
                    },
                    clo_fn,
                    Span { start: 210, end: 211 },
                )),
                HirStmt::Expr(HirExpr::spanned(
                    HirExprKind::Closure {
                        id: crate::span::AstId::DUMMY,
                        params: vec![],
                        body: HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f1", fnonce_ty, &mut site))], ..HirBlock::default() },
                        is_move: true,
                        captures: vec![crate::hir::HirCapture { name: "f1".into(), ty: fnonce_ty, mode: CaptureMode::InPlace, span: None }],
                    },
                    clo_move_once,
                    Span { start: 220, end: 221 },
                )),
                HirStmt::Expr(mk_consume("f1", fnonce_ty, &mut site)),
            ],
            ..HirBlock::default()
        };
        verify_checkpoints(&tcx, &mk_fn("fn_cap_and_move", vec![("f0", fnonce_ty), ("f1", fnonce_ty)], bad_fn_cap), "fn_cap_and_move");

        // 3. Shadowing FnOnce with non-FnOnce and back with FnOnce inside branches + checkpoints.
        let mut site = 300usize;
        let shadow_body = HirBlock {
            stmts: vec![
                HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)),
                HirStmt::Block(HirBlock {
                    stmts: vec![
                        HirStmt::VarDecl { kind: BindingKind::Val, name: "f0".into(), ty: int_ty, value: HirExpr::new(HirExprKind::Int { value: 1 }, int_ty) },
                        HirStmt::Expr(mk_consume("f0", int_ty, &mut site)),
                        HirStmt::VarDecl { kind: BindingKind::Val, name: "f0".into(), ty: fnonce_ty, value: HirExpr::new(HirExprKind::Int { value: 2 }, int_ty) },
                        HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)),
                    ],
                    ..HirBlock::default()
                }),
                HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)),
            ],
            ..HirBlock::default()
        };
        verify_checkpoints(&tcx, &mk_fn("shadow_cp", vec![("f0", fnonce_ty)], shadow_body), "shadow_cp");

        // 4. Concrete Fn vs generic FnOnce specialization check on the same body shape.
        let mut site = 400usize;
        let body_fn = HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f0", fn_ty, &mut site)), HirStmt::Expr(mk_consume("f0", fn_ty, &mut site))], ..HirBlock::default() };
        verify_checkpoints(&tcx, &mk_fn("spec_fn", vec![("f0", fn_ty)], body_fn), "spec_fn");
        let mut site = 400usize;
        let body_once = HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)), HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site))], ..HirBlock::default() };
        verify_checkpoints(&tcx, &mk_fn("spec_once", vec![("f0", fnonce_ty)], body_once), "spec_once");

        // 5. Diverging `For.iter` leaves post-loop unreachable (P1-6).
        let mut site = 500usize;
        let div_for_body = HirBlock {
            stmts: vec![
                HirStmt::For {
                    name: "i".into(),
                    iter: HirExpr::new(
                        HirExprKind::If {
                            cond: Box::new(HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)),
                            then_block: HirBlock { stmts: vec![HirStmt::Return { value: Some(HirExpr::new(HirExprKind::Int { value: 0 }, int_ty)) }], ..HirBlock::default() },
                            else_block: Some(HirBlock { stmts: vec![HirStmt::Return { value: Some(HirExpr::new(HirExprKind::Int { value: 1 }, int_ty)) }], ..HirBlock::default() }),
                        },
                        int_ty,
                    ),
                    body: HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site))], ..HirBlock::default() },
                },
                HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)),
            ],
            ..HirBlock::default()
        };
        verify_checkpoints(&tcx, &mk_fn("div_for_iter", vec![("f0", fnonce_ty)], div_for_body), "div_for_iter");

        // 6. Multi-binding `PresenceMatch` where tail consumes `f0` and `head` shadows `f1` + diverging tail.
        let mut site = 600usize;
        let pm_body = HirBlock {
            stmts: vec![
                HirStmt::Expr(HirExpr::new(
                    HirExprKind::PresenceMatch {
                        bindings: crate::hir::HirConditionalBindings {
                            head: Box::new(crate::hir::HirConditionalBinding {
                                name: crate::span::SpannedName { name: "f1".into(), span: Span::default(), id: crate::span::AstId::DUMMY },
                                value: mk_consume("f0", ref_int, &mut site),
                                binding_ty: int_ty,
                            }),
                            tail: vec![crate::hir::HirConditionalBinding {
                                name: crate::span::SpannedName { name: "t".into(), span: Span::default(), id: crate::span::AstId::DUMMY },
                                value: HirExpr::new(
                                    HirExprKind::If {
                                        cond: Box::new(HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)),
                                        then_block: HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f1", fnonce_ty, &mut site)), HirStmt::Return { value: Some(HirExpr::new(HirExprKind::Int { value: 1 }, int_ty)) }], ..HirBlock::default() },
                                        else_block: Some(HirBlock { stmts: vec![HirStmt::Return { value: Some(HirExpr::new(HirExprKind::Int { value: 0 }, int_ty)) }], ..HirBlock::default() }),
                                    },
                                    ref_int,
                                ),
                                binding_ty: int_ty,
                            }],
                        },
                        some_block: HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site))], ..HirBlock::default() },
                        none_block: Some(HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site))], ..HirBlock::default() }),
                    },
                    int_ty,
                )),
                HirStmt::Expr(mk_consume("f1", fnonce_ty, &mut site)),
            ],
            ..HirBlock::default()
        };
        verify_checkpoints(&tcx, &mk_fn("presence_tail_shadow", vec![("f0", fnonce_ty), ("f1", fnonce_ty)], pm_body), "presence_tail_shadow");

        // 7. Borrow index subexpression + MoveBlock fresh inner capture against RefOracle.
        let mut site = 700usize;
        let borrow_idx_body = HirBlock {
            stmts: vec![
                HirStmt::Expr(HirExpr::new(
                    HirExprKind::Unary {
                        op: crate::ast::UnaryOp::Borrow { rw: false },
                        expr: Box::new(HirExpr::new(
                            HirExprKind::Index {
                                receiver: Box::new(mk_consume("arr", fnonce_ty, &mut site)),
                                index: Box::new(HirExpr::new(
                                    HirExprKind::If {
                                        cond: Box::new(HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)),
                                        then_block: HirBlock { stmts: vec![HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site))], ..HirBlock::default() },
                                        else_block: Some(HirBlock { stmts: vec![HirStmt::Expr(HirExpr::new(HirExprKind::Int { value: 0 }, int_ty))], ..HirBlock::default() }),
                                    },
                                    int_ty,
                                )),
                                use_kind: UseKind::Copy,
                            },
                            int_ty,
                        )),
                    },
                    int_ty,
                )),
                HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)),
            ],
            ..HirBlock::default()
        };
        verify_against_oracle(&tcx, &mk_fn("borrow_idx_cond", vec![("arr", fnonce_ty), ("f0", fnonce_ty)], borrow_idx_body), "borrow_idx_cond");

        let mut site = 800usize;
        let mb_body = HirBlock {
            stmts: vec![
                HirStmt::MoveBlock {
                    captures: Some(vec!["f0".into()]),
                    body: HirBlock {
                        stmts: vec![HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)), HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site))],
                        span: Some(Span { start: 810, end: 811 }),
                        ..HirBlock::default()
                    },
                },
                HirStmt::Expr(mk_consume("f0", fnonce_ty, &mut site)),
            ],
            ..HirBlock::default()
        };
        verify_against_oracle(&tcx, &mk_fn("move_block_fresh", vec![("f0", fnonce_ty)], mb_body), "move_block_fresh");

        // P0-3: Simulate `typeck::move_caps` normalizing implicit `MoveBlock` PRE-`settle_use`,
        // then `settle_use` rewriting plain `UseKind::Local` reads to `UseKind::Move`!
        let mk_copy_use = |name: &str, site: &mut usize| {
            *site += 1;
            HirExpr::spanned(HirExprKind::Ident { name: name.to_string(), use_kind: UseKind::Copy }, fnonce_ty, Span { start: *site, end: *site + 1 })
        };
        let mk_local_use_settled_to_move = |name: &str, id: crate::hir::NodeId, site: &mut usize| {
            *site += 1;
            let mut e = HirExpr::spanned(HirExprKind::Ident { name: name.to_string(), use_kind: UseKind::Local }, fnonce_ty, Span { start: *site, end: *site + 1 });
            e.id = id;
            e
        };
        let mut site = 850usize;
        let plain_id = crate::hir::NodeId::synthetic(4242);
        let mut mb_imp_body = HirBlock {
            stmts: vec![
                HirStmt::MoveBlock {
                    captures: None,
                    body: HirBlock {
                        stmts: vec![HirStmt::Expr(HirExpr::new(
                            HirExprKind::If {
                                cond: Box::new(HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)),
                                then_block: HirBlock {
                                    stmts: vec![HirStmt::Return { value: Some(mk_local_use_settled_to_move("f0", plain_id, &mut site)) }],
                                    ..HirBlock::default()
                                },
                                else_block: None,
                            },
                            int_ty,
                        ))],
                        span: Some(Span { start: 860, end: 861 }),
                        ..HirBlock::default()
                    },
                },
                HirStmt::Expr(mk_copy_use("f0", &mut site)),
            ],
            ..HirBlock::default()
        };
        // Snapshot unnormalized copy for independent oracle BEFORE `typeck::move_caps` runs.
        let mb_imp_unnorm = mb_imp_body.clone();
        // Run pre-settle normalization (`source_moves` is empty: `plain_id` is NOT a source `move`!),
        // then run `settle_use` which turns `plain_id` into `UseKind::Move`!
        let _ = crate::typeck::move_caps::test_resolve(&mut mb_imp_body, &[HirParam { name: "f0".into(), ty: fnonce_ty, kind: crate::ast::BindingKind::Val }], &Default::default());
        crate::hir::rewrite(&mut mb_imp_body, &mut |t| t, &mut |e| e.settle_use(&tcx));
        let mb_imp_fn = mk_fn("move_block_implicit_div", vec![("f0", fnonce_ty)], mb_imp_body);
        let mb_imp_oracle_fn = mk_fn("move_block_implicit_div", vec![("f0", fnonce_ty)], mb_imp_unnorm);
        // Compare production (normalized + settled) against independent RefOracle (unnormalized).
        let (o_errs, _) = run_oracle(&tcx, &mb_imp_oracle_fn);
        let mb_imp_diags = check_fnonce_instance(&tcx, &mb_imp_fn);
        assert!(
            o_errs.iter().any(|(_, d)| *d == Decision::AlreadyMoved),
            "oracle must reject outer `f0` after implicit MoveBlock even on diverging branch: {o_errs:?}"
        );
        assert!(
            mb_imp_diags.iter().any(|d| d.message.contains("after move")),
            "implicit MoveBlock normalized pre-settle_use must still consume outer `f0` after settle_use rewrites to UseKind::Move, got {mb_imp_diags:?}"
        );

        // Verify unnormalized `MoveBlock { captures: None }` fails closed in mono::affinity.
        let unnorm_fn = mk_fn(
            "move_block_unnorm_fail_closed",
            vec![("f0", fnonce_ty)],
            HirBlock { stmts: vec![HirStmt::MoveBlock { captures: None, body: HirBlock::default() }], ..HirBlock::default() },
        );
        let unnorm_diags = check_fnonce_instance(&tcx, &unnorm_fn);
        assert!(
            unnorm_diags.iter().any(|d| d.message.contains("unnormalized implicit MoveBlock")),
            "mono::affinity must fail closed on unnormalized MoveBlock, got {unnorm_diags:?}"
        );

        // Additional implicit MoveBlock cases normalized via `move_caps` and verified against independent RefOracle:
        // double inner + outer, nested implicit MoveBlocks, and shadowing.
        let run_imp_case = |label: &str, params: Vec<(&str, TyId)>, mut body: HirBlock| {
            let unnorm = body.clone();
            let hir_params: Vec<HirParam> = params.iter().map(|(n, ty)| HirParam { name: (*n).into(), ty: *ty, kind: crate::ast::BindingKind::Val }).collect();
            let _ = crate::typeck::move_caps::test_resolve(&mut body, &hir_params, &Default::default());
            crate::hir::rewrite(&mut body, &mut |t| t, &mut |e| e.settle_use(&tcx));
            let f_norm = mk_fn(label, params.clone(), body);
            let f_unnorm = mk_fn(label, params, unnorm);
            let (o_errs, _) = run_oracle(&tcx, &f_unnorm);
            let p_diags = check_fnonce_instance(&tcx, &f_norm);
            assert_eq!(p_diags.len(), o_errs.len(), "{label}: diag count mismatch prod={p_diags:?} oracle={o_errs:?}");
        };

        let mut site = 900usize;
        run_imp_case("move_block_implicit_twice", vec![("f0", fnonce_ty)], HirBlock {
            stmts: vec![
                HirStmt::MoveBlock {
                    captures: None,
                    body: HirBlock {
                        stmts: vec![HirStmt::Expr(mk_copy_use("f0", &mut site)), HirStmt::Expr(mk_copy_use("f0", &mut site))],
                        span: Some(Span { start: 910, end: 911 }),
                        ..HirBlock::default()
                    },
                },
                HirStmt::Expr(mk_copy_use("f0", &mut site)),
            ],
            ..HirBlock::default()
        });

        let mut site = 950usize;
        run_imp_case("move_block_implicit_nested", vec![("f0", fnonce_ty)], HirBlock {
            stmts: vec![HirStmt::MoveBlock {
                captures: None,
                body: HirBlock {
                    stmts: vec![
                        HirStmt::MoveBlock {
                            captures: None,
                            body: HirBlock {
                                stmts: vec![HirStmt::Expr(mk_copy_use("f0", &mut site))],
                                span: Some(Span { start: 960, end: 961 }),
                                ..HirBlock::default()
                            },
                        },
                        HirStmt::Expr(mk_copy_use("f0", &mut site)),
                    ],
                    span: Some(Span { start: 955, end: 956 }),
                    ..HirBlock::default()
                },
            }],
            ..HirBlock::default()
        });

        let mut site = 980usize;
        run_imp_case("move_block_implicit_shadow", vec![("f0", fnonce_ty), ("f1", fnonce_ty)], HirBlock {
            stmts: vec![
                HirStmt::MoveBlock {
                    captures: None,
                    body: HirBlock {
                        stmts: vec![
                            HirStmt::VarDecl { kind: crate::ast::BindingKind::Val, name: "f0".into(), ty: fnonce_ty, value: mk_copy_use("f1", &mut site) },
                            HirStmt::Expr(mk_copy_use("f0", &mut site)),
                        ],
                        span: Some(Span { start: 985, end: 986 }),
                        ..HirBlock::default()
                    },
                },
                HirStmt::Expr(mk_copy_use("f0", &mut site)),
            ],
            ..HirBlock::default()
        });

        // P0-3 differential: explicit `move f0` (in `source_moves`) vs plain `f0` rewritten to `UseKind::Move` by `settle_use`.
        let mut site = 1000usize;
        let explicit_id = crate::hir::NodeId::synthetic(7777);
        let mut exp_move_expr = HirExpr::spanned(HirExprKind::Ident { name: "f0".into(), use_kind: UseKind::Move }, fnonce_ty, Span { start: 1001, end: 1002 });
        exp_move_expr.id = explicit_id;
        let mut mb_exp_src = HirBlock {
            stmts: vec![
                HirStmt::MoveBlock {
                    captures: None,
                    body: HirBlock {
                        stmts: vec![HirStmt::Expr(HirExpr::new(
                            HirExprKind::If {
                                cond: Box::new(HirExpr::new(HirExprKind::Bool { value: true }, bool_ty)),
                                then_block: HirBlock { stmts: vec![HirStmt::Return { value: Some(exp_move_expr) }], ..HirBlock::default() },
                                else_block: None,
                            },
                            int_ty,
                        ))],
                        span: Some(Span { start: 1005, end: 1006 }),
                        ..HirBlock::default()
                    },
                },
                HirStmt::Expr(mk_copy_use("f0", &mut site)),
            ],
            ..HirBlock::default()
        };
        let sm: std::collections::HashSet<_> = [explicit_id].into_iter().collect();
        let _ = crate::typeck::move_caps::test_resolve(&mut mb_exp_src, &[HirParam { name: "f0".into(), ty: fnonce_ty, kind: crate::ast::BindingKind::Val }], &sm);
        assert!(matches!(&mb_exp_src.stmts[0], HirStmt::MoveBlock { captures: Some(c), .. } if c.is_empty()), "source `move f0` must NOT be pre-captured at MoveBlock entry");

        // Independent iterative checker ensuring zero `MoveBlock { captures: None }` remain in HIR.
        fn assert_no_implicit_move_blocks(root: &HirBlock, label: &str) {
            enum T<'a> { B(&'a HirBlock), S(&'a HirStmt), E(&'a HirExpr) }
            let mut st = vec![T::B(root)];
            while let Some(t) = st.pop() {
                match t {
                    T::B(b) => b.stmts.iter().rev().for_each(|s| st.push(T::S(s))),
                    T::S(s) => match s {
                        HirStmt::Return { value: Some(v) } | HirStmt::VarDecl { value: v, .. } | HirStmt::Expr(v) => st.push(T::E(v)),
                        HirStmt::Block(b) => st.push(T::B(b)),
                        HirStmt::MoveBlock { captures, body } => {
                            assert!(captures.is_some(), "{label}: unnormalized implicit MoveBlock survived move_caps");
                            st.push(T::B(body));
                        }
                        HirStmt::Assign { target, value } => {
                            st.push(T::E(value));
                            match target {
                                crate::hir::HirAssignTarget::Name { .. } => {}
                                crate::hir::HirAssignTarget::Index { index, .. } => st.push(T::E(index)),
                                crate::hir::HirAssignTarget::Field { receiver, .. } => st.push(T::E(receiver)),
                            }
                        }
                        HirStmt::For { iter, body, .. } => { st.push(T::B(body)); st.push(T::E(iter)); }
                        HirStmt::While { cond, body } => { st.push(T::B(body)); st.push(T::E(cond)); }
                        HirStmt::Return { value: None } | HirStmt::Break { .. } | HirStmt::Continue { .. } => {}
                    },
                    T::E(e) => match &e.kind {
                        HirExprKind::Closure { body, .. } => st.push(T::B(body)),
                        HirExprKind::If { cond, then_block, else_block } => {
                            if let Some(eb) = else_block { st.push(T::B(eb)); }
                            st.push(T::B(then_block));
                            st.push(T::E(cond));
                        }
                        HirExprKind::PresenceMatch { bindings, some_block, none_block } => {
                            if let Some(nb) = none_block { st.push(T::B(nb)); }
                            st.push(T::B(some_block));
                            for b in bindings.tail.iter().rev() { st.push(T::E(&b.value)); }
                            st.push(T::E(&bindings.head.value));
                        }
                        HirExprKind::Match { scrutinee, arms } => {
                            for arm in arms.iter().rev() { st.push(T::B(&arm.body)); }
                            st.push(T::E(scrutinee));
                        }
                        HirExprKind::Call { callee, args } => {
                            for a in args.iter().rev() { st.push(T::E(a)); }
                            if callee.direct_callee().is_none() { st.push(T::E(callee)); }
                        }
                        HirExprKind::Binary { lhs, rhs, .. } | HirExprKind::Index { receiver: lhs, index: rhs, .. } => {
                            st.push(T::E(rhs)); st.push(T::E(lhs));
                        }
                        HirExprKind::Slice { receiver, lo, hi } => {
                            st.push(T::E(hi)); st.push(T::E(lo)); st.push(T::E(receiver));
                        }
                        HirExprKind::Unary { expr: i, .. } | HirExprKind::Some(i) | HirExprKind::RefCreate(i) | HirExprKind::ArenaToRef(i) | HirExprKind::RefToArena(i) | HirExprKind::ObjectField { receiver: i, .. } | HirExprKind::Field { receiver: i, .. } => st.push(T::E(i)),
                        HirExprKind::ArrayLit { elements } | HirExprKind::ObjectConstruct { fields: elements, .. } | HirExprKind::EnumConstruct { fields: elements, .. } | HirExprKind::MakeClosure { captures: elements, .. } => {
                            for el in elements.iter().rev() { st.push(T::E(el)); }
                        }
                        HirExprKind::Int { .. } | HirExprKind::Float { .. } | HirExprKind::Bool { .. } | HirExprKind::Str { .. } | HirExprKind::None | HirExprKind::Ident { .. } => {}
                    },
                }
            }
        }

        // P0: `move` closure containing implicit `MoveBlock` (with capture, captureless, nested inside outer MoveBlock, and uncaptured isolation).
        let move_clo_ty = tcx.closure(vec![], int_ty, ClosureKind::FnOnce, true, vec![fnonce_ty]);
        let move_clo_nocap_ty = tcx.closure(vec![], int_ty, ClosureKind::FnOnce, true, vec![]);
        let mut site = 1100usize;
        let mut mc_body = HirBlock {
            stmts: vec![HirStmt::Expr(HirExpr::new(
                HirExprKind::Closure {
                    id: crate::span::AstId::DUMMY,
                    params: vec![],
                    is_move: true,
                    captures: vec![crate::hir::HirCapture { name: "f0".into(), ty: fnonce_ty, mode: CaptureMode::InPlace, span: None }],
                    body: HirBlock {
                        stmts: vec![
                            HirStmt::MoveBlock {
                                captures: None,
                                body: HirBlock {
                                    stmts: vec![HirStmt::Expr(mk_copy_use("f0", &mut site)), HirStmt::Expr(mk_copy_use("f0", &mut site))],
                                    ..HirBlock::default()
                                },
                            },
                            HirStmt::Expr(mk_copy_use("f0", &mut site)),
                        ],
                        ..HirBlock::default()
                    },
                },
                move_clo_ty,
            ))],
            ..HirBlock::default()
        };
        let mc_unnorm = mc_body.clone();
        let _ = crate::typeck::move_caps::test_resolve(&mut mc_body, &[HirParam { name: "f0".into(), ty: fnonce_ty, kind: crate::ast::BindingKind::Val }], &Default::default());
        assert_no_implicit_move_blocks(&mc_body, "move_closure_with_implicit_mb");
        crate::hir::rewrite(&mut mc_body, &mut |t| t, &mut |e| e.settle_use(&tcx));
        let (o_errs, _) = run_oracle(&tcx, &mk_fn("mc_imp", vec![("f0", fnonce_ty)], mc_unnorm));
        let p_diags = check_fnonce_instance(&tcx, &mk_fn("mc_imp", vec![("f0", fnonce_ty)], mc_body));
        assert_eq!(p_diags.len(), o_errs.len(), "move_closure_with_implicit_mb diag count mismatch prod={p_diags:?} oracle={o_errs:?}");
        assert_eq!(p_diags.len(), 2, "expected 2 errors (inner twice + outer after MoveBlock), got {p_diags:?}");

        // Isolation: captureless `move` closure inside an outer implicit `MoveBlock` referencing uncaptured outer `f0`
        // must NOT leak `f0` into either the outer or inner `MoveBlock` (`M57`).
        let mut site = 1200usize;
        let mut iso_body = HirBlock {
            stmts: vec![HirStmt::MoveBlock {
                captures: None,
                body: HirBlock {
                    stmts: vec![HirStmt::Expr(HirExpr::new(
                        HirExprKind::Closure {
                            id: crate::span::AstId::DUMMY,
                            params: vec![],
                            is_move: true,
                            captures: vec![],
                            body: HirBlock {
                                stmts: vec![HirStmt::MoveBlock {
                                    captures: None,
                                    body: HirBlock {
                                        stmts: vec![HirStmt::Expr(mk_copy_use("f0", &mut site))],
                                        ..HirBlock::default()
                                    },
                                }],
                                ..HirBlock::default()
                            },
                        },
                        move_clo_nocap_ty,
                    ))],
                    ..HirBlock::default()
                },
            }],
            ..HirBlock::default()
        };
        let _ = crate::typeck::move_caps::test_resolve(&mut iso_body, &[HirParam { name: "f0".into(), ty: fnonce_ty, kind: crate::ast::BindingKind::Val }], &Default::default());
        assert_no_implicit_move_blocks(&iso_body, "move_closure_isolation");
        match &iso_body.stmts[0] {
            HirStmt::MoveBlock { captures: Some(outer_caps), body } => {
                assert!(outer_caps.is_empty(), "outer MoveBlock must NOT leak uncaptured f0 across move closure: {outer_caps:?}");
                let HirStmt::Expr(ce) = &body.stmts[0] else { panic!("expected closure expr") };
                let HirExprKind::Closure { body: cb, .. } = &ce.kind else { panic!("expected closure") };
                assert!(
                    matches!(&cb.stmts[0], HirStmt::MoveBlock { captures: Some(inner_caps), .. } if inner_caps.is_empty()),
                    "inner MoveBlock inside captureless move closure must NOT capture uncaptured outer f0: {:?}",
                    cb.stmts[0]
                );
            }
            other => panic!("expected MoveBlock, got {other:?}"),
        }

        // Captureless `move` closure with local `FnOnce` inside implicit `MoveBlock`.
        let mut site = 1250usize;
        let mut nocap_local = HirBlock {
            stmts: vec![HirStmt::Expr(HirExpr::new(
                HirExprKind::Closure {
                    id: crate::span::AstId::DUMMY,
                    params: vec![],
                    is_move: true,
                    captures: vec![],
                    body: HirBlock {
                        stmts: vec![
                            HirStmt::VarDecl { kind: crate::ast::BindingKind::Val, name: "g".into(), ty: fnonce_ty, value: mk_copy_use("g_init", &mut site) },
                            HirStmt::MoveBlock {
                                captures: None,
                                body: HirBlock { stmts: vec![HirStmt::Expr(mk_copy_use("g", &mut site))], ..HirBlock::default() },
                            },
                            HirStmt::Expr(mk_copy_use("g", &mut site)),
                        ],
                        ..HirBlock::default()
                    },
                },
                move_clo_nocap_ty,
            ))],
            ..HirBlock::default()
        };
        let _ = crate::typeck::move_caps::test_resolve(&mut nocap_local, &[], &Default::default());
        assert_no_implicit_move_blocks(&nocap_local, "move_closure_nocap_local");
        let nocap_diags = check_fnonce_instance(&tcx, &mk_fn("mc_nocap_local", vec![], nocap_local));
        assert!(nocap_diags.iter().any(|d| d.message.contains("after move")), "local g in captureless move closure must be consumed by inner MoveBlock: {nocap_diags:?}");

        // 8. 1,000 additional deterministic random checkpoint cases with nested closures and shadowing.
        for seed in 0u64..1_000 {
            let mut rng = SplitMix64(0xCAFE_555A_0000u64.wrapping_add(seed));
            let mut site = 0usize;
            let body = gen_block(&mut rng, 4, false, fnonce_ty, int_ty, bool_ty, &mut site);
            verify_checkpoints(&tcx, &mk_fn(&format!("cp_{seed}"), vec![("f0", fnonce_ty), ("f1", fnonce_ty), ("f2", fnonce_ty)], body), &format!("cp_{seed}"));
        }
    }

    #[test]
    fn oracle_agrees_on_fnmut_calls_moves_and_closures_that_may_run_again() {
        let mut tcx = TyCtx::new(&Default::default());
        let (int_ty, bool_ty) = (tcx.prim_id(crate::hir::Prim::I32), tcx.prim_id(crate::hir::Prim::Bool));
        let fnmut_ty = tcx.func_of(ClosureKind::FnMut, vec![], int_ty);
        let fnonce_ty = tcx.func_of(ClosureKind::FnOnce, vec![], int_ty);
        let span = |at: usize| Span { start: at, end: at + 1 };
        let call = |at: usize, ty: TyId| {
            let callee = HirExpr::spanned(HirExprKind::Ident { name: "f".into(), use_kind: UseKind::Copy }, ty, span(at));
            HirStmt::Expr(HirExpr::new(HirExprKind::Call { callee: Box::new(callee), args: Vec::new() }, int_ty))
        };
        let moved = |at: usize, ty: TyId| HirStmt::Expr(HirExpr::spanned(HirExprKind::Ident { name: "f".into(), use_kind: UseKind::Move }, ty, span(at)));
        let block = |stmts: Vec<HirStmt>| HirBlock { stmts, ..HirBlock::default() };
        let looped = |stmts: Vec<HirStmt>| HirStmt::While { cond: HirExpr::new(HirExprKind::Bool { value: true }, bool_ty), body: block(stmts) };
        let mut closure = |at: usize, kind: ClosureKind, ty: TyId, mode: CaptureMode, stmts: Vec<HirStmt>| {
            let own = tcx.closure(vec![], int_ty, kind, false, vec![ty]);
            let captures = vec![crate::hir::HirCapture { name: "f".into(), ty, mode, span: None }];
            HirStmt::Expr(HirExpr::spanned(HirExprKind::Closure { id: crate::span::AstId::DUMMY, params: Vec::new(), body: block(stmts), is_move: false, captures }, own, span(at)))
        };
        use Decision::{AlreadyMoved, FnClosureCapturesFnOnce, InLoop};
        let cases = [
            ("calls", fnmut_ty, vec![call(1, fnmut_ty), call(2, fnmut_ty), looped(vec![call(3, fnmut_ty)])], vec![]),
            ("call_after_move", fnmut_ty, vec![moved(1, fnmut_ty), call(2, fnmut_ty)], vec![(2, AlreadyMoved)]),
            ("move_in_loop", fnmut_ty, vec![looped(vec![moved(1, fnmut_ty)])], vec![(1, InLoop)]),
            ("fn_closure_calls_and_moves", fnmut_ty, vec![closure(9, ClosureKind::Fn, fnmut_ty, CaptureMode::ByValue, vec![call(1, fnmut_ty), moved(2, fnmut_ty)])], vec![(2, InLoop)]),
            ("once_closure_moves", fnmut_ty, vec![closure(9, ClosureKind::FnOnce, fnmut_ty, CaptureMode::InPlace, vec![moved(1, fnmut_ty), call(2, fnmut_ty)])], vec![(2, AlreadyMoved)]),
            ("once_closure_that_borrows", fnmut_ty, vec![closure(9, ClosureKind::FnOnce, fnmut_ty, CaptureMode::ByValue, vec![call(1, fnmut_ty), moved(2, fnmut_ty)])], vec![(2, InLoop)]),
            ("fn_closure_captures_fnonce", fnonce_ty, vec![closure(9, ClosureKind::Fn, fnonce_ty, CaptureMode::ByValue, vec![moved(1, fnonce_ty)])], vec![(9, FnClosureCapturesFnOnce)]),
        ];
        for (name, ty, stmts, want) in cases {
            let func = HirFunction { name: name.into(), generics: Vec::new(), name_span: Span::default(), source: None, params: vec![HirParam { kind: BindingKind::Val, name: "f".into(), ty }], env_params: None, env_modes: Vec::new(), return_ty: int_ty, callable_rets: Vec::new(), body: block(stmts) };
            assert_eq!(run_oracle(&tcx, &func).0, want, "{name}: oracle");
            assert_eq!(run_prod(&tcx, &func).0, want, "{name}: production");
            verify_checkpoints(&tcx, &func, name);
        }
        // The random programs of the `FnOnce` run, over an `FnMut`.
        for seed in 0..2_000 {
            let (mut rng, mut site) = (SplitMix64(seed), 0);
            let body = gen_block(&mut rng, 3, false, fnmut_ty, int_ty, bool_ty, &mut site);
            let params = ["f0", "f1", "f2"].map(|n| HirParam { kind: BindingKind::Val, name: n.into(), ty: fnmut_ty });
            let func = HirFunction { name: "g".into(), generics: Vec::new(), name_span: Span::default(), source: None, params: params.to_vec(), env_params: None, env_modes: Vec::new(), return_ty: int_ty, callable_rets: Vec::new(), body };
            assert_eq!(run_prod(&tcx, &func), run_oracle(&tcx, &func), "seed {seed}");
        }
    }
}
