//! Single-pass iterative pre-`settle_use` resolver for implicit `MoveBlock { captures: None }`
//! (`P0-3`, `P0-4`).
//!
//! Runs right after AST->HIR lowering and BEFORE `settle_body` runs `HirExpr::settle_use_with`,
//! so `source_moves` distinguishes source-syntax `move x` / `promote x` from plain reads that
//! `settle_use` later rewrites to `UseKind::Move` for specialized `FnOnce` values.
//!
//! Algorithm: `O(N + C)` time, `O(N + C)` space, zero call-stack recursion, zero `HashSet` cloning,
//! zero subtree rescanning.
//! - Each binding gets a monotonic `SlotId` with `(decl_depth, captured_depth)` where `depth` is the
//!   number of enclosing open implicit `MoveBlock`s.
//! - Invariant: every currently-open implicit `MoveBlock` at 1-based depth
//!   `decl_depth + 1 ..= captured_depth` already lists `slot.name` in its `captures` vector.
//! - On a free non-`source_moves` reference at depth `cur`, advance `captured_depth` up to `cur`
//!   (recording at most one `(slot, old_depth)` undo entry per frame) and emit each capture entry once.
//! - On exiting an implicit `MoveBlock`, restore `captured_depth` via `cap_undo`.
//! - Pass 2 writes the resolved `Some(caps)` vectors back in matching DFS pre-order (100% safe Rust).

use std::collections::{HashMap, HashSet};

use crate::hir::{HirAssignTarget, HirBlock, HirExpr, HirExprKind, HirParam, HirPat, HirPatKind, HirStmt, NodeId};

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct MoveCapsWork {
    pub hir_nodes_visited: usize,
    pub binding_lookups: usize,
    pub cap_propagations: usize,
    pub caps_emitted: usize,
    pub elems_copied: usize,
    /// Peak auxiliary memory of Pass 1 (`slots`, `name_to_slot`, `slot_undo`, `implicit_stack` headers + inner `Vec<u32>` buffers, Pass 1 `stack`).
    pub pass1_aux_peak_bytes: usize,
    /// Peak auxiliary memory of Pass 2 (`WriteTask` stack).
    pub pass2_aux_peak_bytes: usize,
    /// Peak capacity of all inner `Vec<u32>` touched-slot lists inside `implicit_stack` (included in `pass1_aux_peak_bytes`).
    pub touched_cap_peak_bytes: usize,
    /// Peak capacity of persistent output vectors (`caps_by_id` header + inner `Vec<String>` buffers).
    pub output_vec_peak_bytes: usize,
    /// Total heap capacity of emitted capture `String` names (persistent output).
    pub output_name_bytes: usize,
    /// `max(pass1_aux_peak_bytes, pass2_aux_peak_bytes)` (non-overlapping lifetimes).
    pub aux_peak_bytes: usize,
}

#[cfg(test)]
thread_local! {
    pub(crate) static MOVE_CAPS_WORK: std::cell::Cell<MoveCapsWork> = const {
        std::cell::Cell::new(MoveCapsWork {
            hir_nodes_visited: 0,
            binding_lookups: 0,
            cap_propagations: 0,
            caps_emitted: 0,
            elems_copied: 0,
            pass1_aux_peak_bytes: 0,
            pass2_aux_peak_bytes: 0,
            touched_cap_peak_bytes: 0,
            output_vec_peak_bytes: 0,
            output_name_bytes: 0,
            aux_peak_bytes: 0,
        })
    };
}

#[cfg(test)]
pub(crate) fn reset_move_caps_work() {
    MOVE_CAPS_WORK.set(MoveCapsWork::default());
}

#[cfg(test)]
pub(crate) fn move_caps_work() -> MoveCapsWork {
    MOVE_CAPS_WORK.get()
}

macro_rules! mc_add {
    ($field:ident, $delta:expr) => {
        #[cfg(test)]
        {
            let mut w = MOVE_CAPS_WORK.get();
            w.$field += $delta;
            MOVE_CAPS_WORK.set(w);
        }
    };
}

#[cfg(test)]
macro_rules! mc_max {
    ($field:ident, $val:expr) => {
        #[cfg(test)]
        {
            let v = $val;
            let mut w = MOVE_CAPS_WORK.get();
            if v > w.$field {
                w.$field = v;
                MOVE_CAPS_WORK.set(w);
            }
        }
    };
}

struct BindingSlot<'a> {
    name: &'a str,
    captured_depth: usize,
}

enum ScanTask<'a> {
    Block(&'a HirBlock),
    Stmt(&'a HirStmt),
    Expr(&'a HirExpr),
    Declare(&'a str),
    RestoreScope(usize),
    ExitImplicitMove,
    ExitMoveClosure {
        undo_mark: usize,
        prev_slot_floor: u32,
        prev_implicit_floor: usize,
    },
}

fn push_pat_binds<'a>(p: &'a HirPat, stack: &mut Vec<ScanTask<'a>>) {
    let mut pat_stack = vec![p];
    while let Some(cur) = pat_stack.pop() {
        match &cur.kind {
            HirPatKind::Bind { name, .. } => stack.push(ScanTask::Declare(&name.name)),
            HirPatKind::Variant { fields, .. } => {
                for f in fields.iter().rev() {
                    pat_stack.push(f);
                }
            }
            HirPatKind::Some(inner) => pat_stack.push(inner),
            HirPatKind::Wildcard | HirPatKind::Lit(_) | HirPatKind::None => {}
        }
    }
}

/// Resolves every `HirStmt::MoveBlock { captures: None, body }` in `root` to `Some(caps)` in `O(N + C)`.
pub(super) fn resolve_implicit_move_captures(
    root: &mut HirBlock,
    params: &[HirParam],
    source_moves: &HashSet<NodeId>,
) {
    let mut caps_by_id = compute_implicit_move_caps(root, params, source_moves);
    if !caps_by_id.is_empty() {
        apply_implicit_move_caps(root, &mut caps_by_id);
    }
}

fn compute_implicit_move_caps<'a>(
    root: &'a HirBlock,
    params: &'a [HirParam],
    source_moves: &HashSet<NodeId>,
) -> Vec<Vec<String>> {
    let mut slots: Vec<BindingSlot<'a>> = Vec::new();
    let mut name_to_slot: HashMap<&'a str, u32> = HashMap::new();
    let mut slot_undo: Vec<(&'a str, Option<u32>)> = Vec::new();
    let mut implicit_stack: Vec<(usize, Vec<u32>)> = Vec::new(); // (move_id, slots captured at this depth)
    let mut caps_by_id: Vec<Vec<String>> = Vec::new();
    let mut stack: Vec<ScanTask<'a>> = vec![ScanTask::Block(root)];
    let mut slot_floor: u32 = 0;
    let mut implicit_floor: usize = 0;
    #[cfg(test)]
    let mut touched_cap_bytes: usize = 0;
    #[cfg(test)]
    let mut output_inner_vec_bytes: usize = 0;
    #[cfg(test)]
    let mut output_name_bytes: usize = 0;

    fn declare<'a>(
        slots: &mut Vec<BindingSlot<'a>>,
        name_to_slot: &mut HashMap<&'a str, u32>,
        slot_undo: &mut Vec<(&'a str, Option<u32>)>,
        name: &'a str,
        depth: usize,
    ) {
        let id = slots.len() as u32;
        slots.push(BindingSlot { name, captured_depth: depth });
        let prev = name_to_slot.insert(name, id);
        slot_undo.push((name, prev));
    }
    for p in params {
        declare(&mut slots, &mut name_to_slot, &mut slot_undo, p.name.as_str(), 0);
    }

    let note = |name: &str,
                name_to_slot: &HashMap<&'a str, u32>,
                slots: &mut [BindingSlot<'a>],
                implicit_stack: &mut [(usize, Vec<u32>)],
                caps_by_id: &mut [Vec<String>],
                slot_floor: u32,
                implicit_floor: usize,
                #[cfg(test)] touched_cap_bytes: &mut usize,
                #[cfg(test)] output_inner_vec_bytes: &mut usize,
                #[cfg(test)] output_name_bytes: &mut usize| {
        if implicit_stack.len() == implicit_floor {
            return;
        }
        mc_add!(binding_lookups, 1);
        let Some(&sid) = name_to_slot.get(name) else { return };
        // Bindings from outside an isolated `move` closure cannot leak into its inner `MoveBlock`s.
        if sid < slot_floor {
            return;
        }
        let cur = implicit_stack.len();
        let slot = &mut slots[sid as usize];
        while slot.captured_depth < cur {
            let idx = slot.captured_depth;
            slot.captured_depth += 1;
            let s = slot.name.to_string();
            let cv = &mut caps_by_id[implicit_stack[idx].0];
            #[cfg(test)]
            let cv_before = cv.capacity();
            #[cfg(test)]
            {
                *output_name_bytes += s.capacity();
            }
            cv.push(s);
            #[cfg(test)]
            {
                *output_inner_vec_bytes += (cv.capacity() - cv_before) * std::mem::size_of::<String>();
            }
            let tv = &mut implicit_stack[idx].1;
            #[cfg(test)]
            let tv_before = tv.capacity();
            tv.push(sid);
            #[cfg(test)]
            {
                *touched_cap_bytes += (tv.capacity() - tv_before) * std::mem::size_of::<u32>();
                mc_max!(touched_cap_peak_bytes, *touched_cap_bytes);
            }
            mc_add!(cap_propagations, 1);
            mc_add!(caps_emitted, 1);
        }
        #[cfg(test)]
        {
            mc_max!(
                output_vec_peak_bytes,
                std::mem::size_of_val(caps_by_id) + *output_inner_vec_bytes
            );
            mc_max!(output_name_bytes, *output_name_bytes);
        }
    };

    macro_rules! call_note {
        ($name:expr) => {{
            note(
                $name,
                &name_to_slot,
                &mut slots,
                &mut implicit_stack,
                &mut caps_by_id,
                slot_floor,
                implicit_floor,
                #[cfg(test)]
                &mut touched_cap_bytes,
                #[cfg(test)]
                &mut output_inner_vec_bytes,
                #[cfg(test)]
                &mut output_name_bytes,
            );
        }};
    }

    while let Some(task) = stack.pop() {
        #[cfg(test)]
        {
            let aux = slots.capacity() * std::mem::size_of::<BindingSlot<'a>>()
                + name_to_slot.capacity() * (std::mem::size_of::<&'a str>() + std::mem::size_of::<u32>() + 1)
                + slot_undo.capacity() * std::mem::size_of::<(&'a str, Option<u32>)>()
                + implicit_stack.capacity() * std::mem::size_of::<(usize, Vec<u32>)>()
                + touched_cap_bytes
                + stack.capacity() * std::mem::size_of::<ScanTask<'a>>();
            mc_max!(pass1_aux_peak_bytes, aux);
            mc_max!(aux_peak_bytes, aux);
            mc_max!(
                output_vec_peak_bytes,
                caps_by_id.capacity() * std::mem::size_of::<Vec<String>>() + output_inner_vec_bytes
            );
        }
        match task {
            ScanTask::Block(b) => {
                mc_add!(hir_nodes_visited, 1);
                stack.push(ScanTask::RestoreScope(slot_undo.len()));
                for s in b.stmts.iter().rev() {
                    stack.push(ScanTask::Stmt(s));
                }
            }
            ScanTask::Declare(name) => declare(&mut slots, &mut name_to_slot, &mut slot_undo, name, implicit_stack.len()),
            ScanTask::RestoreScope(mark) => {
                while slot_undo.len() > mark {
                    if let Some((name, prev)) = slot_undo.pop() {
                        match prev {
                            Some(id) => {
                                name_to_slot.insert(name, id);
                            }
                            None => {
                                name_to_slot.remove(name);
                            }
                        }
                    }
                }
            }
            ScanTask::ExitImplicitMove => {
                let (_mid, touched) = implicit_stack.pop().expect("implicit_stack");
                #[cfg(test)]
                {
                    touched_cap_bytes -= touched.capacity() * std::mem::size_of::<u32>();
                }
                let new_cur = implicit_stack.len();
                for sid in touched {
                    debug_assert_eq!(slots[sid as usize].captured_depth, new_cur + 1);
                    slots[sid as usize].captured_depth = new_cur;
                }
            }
            ScanTask::ExitMoveClosure {
                undo_mark,
                prev_slot_floor,
                prev_implicit_floor,
            } => {
                debug_assert_eq!(implicit_stack.len(), implicit_floor);
                while slot_undo.len() > undo_mark {
                    if let Some((name, prev)) = slot_undo.pop() {
                        match prev {
                            Some(id) => {
                                name_to_slot.insert(name, id);
                            }
                            None => {
                                name_to_slot.remove(name);
                            }
                        }
                    }
                }
                slot_floor = prev_slot_floor;
                implicit_floor = prev_implicit_floor;
            }
            ScanTask::Stmt(s) => {
                mc_add!(hir_nodes_visited, 1);
                match s {
                    HirStmt::Return { value } => {
                        if let Some(v) = value {
                            stack.push(ScanTask::Expr(v));
                        }
                    }
                    HirStmt::Break { .. } | HirStmt::Continue { .. } => {}
                    HirStmt::Block(b) => stack.push(ScanTask::Block(b)),
                    HirStmt::MoveBlock { captures: Some(caps), body } => {
                        for c in caps {
                            call_note!(c.as_str());
                        }
                        stack.push(ScanTask::RestoreScope(slot_undo.len()));
                        stack.push(ScanTask::Block(body));
                        for c in caps.iter().rev() {
                            stack.push(ScanTask::Declare(c.as_str()));
                        }
                    }
                    HirStmt::MoveBlock { captures: None, body } => {
                        let mid = caps_by_id.len();
                        caps_by_id.push(Vec::new());
                        implicit_stack.push((mid, Vec::new()));
                        stack.push(ScanTask::ExitImplicitMove);
                        stack.push(ScanTask::Block(body));
                    }
                    HirStmt::VarDecl { name, value, .. } => {
                        stack.push(ScanTask::Declare(name.as_str()));
                        stack.push(ScanTask::Expr(value));
                    }
                    HirStmt::Expr(e) => stack.push(ScanTask::Expr(e)),
                    HirStmt::Assign { target, value } => {
                        match target {
                            HirAssignTarget::Name { name } => {
                                call_note!(name.as_str());
                            }
                            HirAssignTarget::Index { name, index } => {
                                call_note!(name.as_str());
                                stack.push(ScanTask::Expr(index));
                            }
                            HirAssignTarget::Field { receiver, .. } => stack.push(ScanTask::Expr(receiver)),
                        }
                        stack.push(ScanTask::Expr(value));
                    }
                    HirStmt::For { name, iter, body } => {
                        stack.push(ScanTask::RestoreScope(slot_undo.len()));
                        stack.push(ScanTask::Block(body));
                        stack.push(ScanTask::Declare(name.as_str()));
                        stack.push(ScanTask::Expr(iter));
                    }
                    HirStmt::While { cond, body } => {
                        stack.push(ScanTask::Block(body));
                        stack.push(ScanTask::Expr(cond));
                    }
                }
            }
            ScanTask::Expr(e) => {
                mc_add!(hir_nodes_visited, 1);
                match &e.kind {
                    HirExprKind::Int { .. }
                    | HirExprKind::Float { .. }
                    | HirExprKind::Bool { .. }
                    | HirExprKind::Str { .. }
                    | HirExprKind::None => {}
                    HirExprKind::Ident { name, .. } => {
                        // Exclude strictly source-syntax `move x` / `promote x` (`P0-3`), never `settle_use` rewrites.
                        // Bare class fields are already lowered to `ObjectField { receiver: Ident("this") }` by `typeck::expr::method::implicit_field`.
                        if e.id == NodeId::DUMMY || !source_moves.contains(&e.id) {
                            call_note!(name.as_str());
                        }
                    }
                    HirExprKind::Unary { expr: inner, .. }
                    | HirExprKind::Some(inner)
                    | HirExprKind::RefCreate(inner)
                    | HirExprKind::ArenaToRef(inner)
                    | HirExprKind::RefToArena(inner)
                    | HirExprKind::ObjectField { receiver: inner, .. }
                    | HirExprKind::Field { receiver: inner, .. } => stack.push(ScanTask::Expr(inner)),
                    HirExprKind::Index { receiver, index, .. } => {
                        stack.push(ScanTask::Expr(index));
                        stack.push(ScanTask::Expr(receiver));
                    }
                    HirExprKind::Slice { receiver, lo, hi } => {
                        stack.push(ScanTask::Expr(hi));
                        stack.push(ScanTask::Expr(lo));
                        stack.push(ScanTask::Expr(receiver));
                    }
                    HirExprKind::Binary { lhs, rhs, .. } => {
                        stack.push(ScanTask::Expr(rhs));
                        stack.push(ScanTask::Expr(lhs));
                    }
                    HirExprKind::ArrayLit { elements }
                    | HirExprKind::ObjectConstruct { fields: elements, .. }
                    | HirExprKind::EnumConstruct { fields: elements, .. }
                    | HirExprKind::MakeClosure { captures: elements, .. } => {
                        for el in elements.iter().rev() {
                            stack.push(ScanTask::Expr(el));
                        }
                    }
                    HirExprKind::Call { callee, args } => {
                        for a in args.iter().rev() {
                            stack.push(ScanTask::Expr(a));
                        }
                        if callee.direct_callee().is_none() {
                            stack.push(ScanTask::Expr(callee));
                        }
                    }
                    HirExprKind::If { cond, then_block, else_block } => {
                        if let Some(eb) = else_block {
                            stack.push(ScanTask::Block(eb));
                        }
                        stack.push(ScanTask::Block(then_block));
                        stack.push(ScanTask::Expr(cond));
                    }
                    HirExprKind::PresenceMatch { bindings, some_block, none_block } => {
                        if let Some(nb) = none_block {
                            stack.push(ScanTask::Block(nb));
                        }
                        stack.push(ScanTask::RestoreScope(slot_undo.len()));
                        stack.push(ScanTask::Block(some_block));
                        for b in bindings.tail.iter().rev() {
                            stack.push(ScanTask::Declare(b.name.name.as_str()));
                            stack.push(ScanTask::Expr(&b.value));
                        }
                        stack.push(ScanTask::Declare(bindings.head.name.name.as_str()));
                        stack.push(ScanTask::Expr(&bindings.head.value));
                    }
                    HirExprKind::Match { scrutinee, arms } => {
                        for arm in arms.iter().rev() {
                            stack.push(ScanTask::RestoreScope(slot_undo.len()));
                            stack.push(ScanTask::Block(&arm.body));
                            push_pat_binds(&arm.pat, &mut stack);
                        }
                        stack.push(ScanTask::Expr(scrutinee));
                    }
                    HirExprKind::Closure { params, captures, body, is_move, .. } => {
                        if *is_move {
                            // 1. Observe captures in the enclosing context before isolating.
                            for c in captures {
                                call_note!(c.name.as_str());
                            }
                            // 2. Analyze body in its own isolated lexical and implicit-move scope.
                            stack.push(ScanTask::ExitMoveClosure {
                                undo_mark: slot_undo.len(),
                                prev_slot_floor: slot_floor,
                                prev_implicit_floor: implicit_floor,
                            });
                            stack.push(ScanTask::Block(body));
                            for p in params.iter().rev() {
                                stack.push(ScanTask::Declare(p.name.as_str()));
                            }
                            for c in captures.iter().rev() {
                                stack.push(ScanTask::Declare(c.name.as_str()));
                            }
                            slot_floor = slots.len() as u32;
                            implicit_floor = implicit_stack.len();
                        } else {
                            stack.push(ScanTask::RestoreScope(slot_undo.len()));
                            stack.push(ScanTask::Block(body));
                            for p in params.iter().rev() {
                                stack.push(ScanTask::Declare(p.name.as_str()));
                            }
                        }
                    }
                }
            }
        }
    }
    caps_by_id
}

/// Pass 2: writes resolved `Some(caps)` into every `HirStmt::MoveBlock { captures: None }` in exact
/// DFS pre-order matching Pass 1 (zero recursion, zero `unsafe`).
fn apply_implicit_move_caps(root: &mut HirBlock, caps_by_id: &mut [Vec<String>]) {
    enum WriteTask<'a> {
        Block(&'a mut HirBlock),
        Stmt(&'a mut HirStmt),
        Expr(&'a mut HirExpr),
    }
    let mut stack: Vec<WriteTask<'_>> = vec![WriteTask::Block(root)];
    let mut next_id = 0usize;
    while let Some(task) = stack.pop() {
        #[cfg(test)]
        {
            let aux2 = stack.capacity() * std::mem::size_of::<WriteTask<'_>>();
            mc_max!(pass2_aux_peak_bytes, aux2);
            mc_max!(aux_peak_bytes, aux2);
        }
        match task {
            WriteTask::Block(b) => {
                for s in b.stmts.iter_mut().rev() {
                    stack.push(WriteTask::Stmt(s));
                }
            }
            WriteTask::Stmt(s) => match s {
                HirStmt::Return { value } => {
                    if let Some(v) = value {
                        stack.push(WriteTask::Expr(v));
                    }
                }
                HirStmt::Break { .. } | HirStmt::Continue { .. } => {}
                HirStmt::Block(b) => stack.push(WriteTask::Block(b)),
                HirStmt::MoveBlock { captures, body } => {
                    if captures.is_none() {
                        *captures = Some(std::mem::take(&mut caps_by_id[next_id]));
                        next_id += 1;
                    }
                    stack.push(WriteTask::Block(body));
                }
                HirStmt::VarDecl { value, .. } | HirStmt::Expr(value) => stack.push(WriteTask::Expr(value)),
                HirStmt::Assign { target, value } => {
                    match target {
                        HirAssignTarget::Name { .. } => {}
                        HirAssignTarget::Index { index, .. } => stack.push(WriteTask::Expr(index)),
                        HirAssignTarget::Field { receiver, .. } => stack.push(WriteTask::Expr(receiver)),
                    }
                    stack.push(WriteTask::Expr(value));
                }
                HirStmt::For { iter, body, .. } => {
                    stack.push(WriteTask::Block(body));
                    stack.push(WriteTask::Expr(iter));
                }
                HirStmt::While { cond, body } => {
                    stack.push(WriteTask::Block(body));
                    stack.push(WriteTask::Expr(cond));
                }
            },
            WriteTask::Expr(e) => match &mut e.kind {
                HirExprKind::Int { .. }
                | HirExprKind::Float { .. }
                | HirExprKind::Bool { .. }
                | HirExprKind::Str { .. }
                | HirExprKind::None
                | HirExprKind::Ident { .. } => {}
                HirExprKind::Unary { expr: inner, .. }
                | HirExprKind::Some(inner)
                | HirExprKind::RefCreate(inner)
                | HirExprKind::ArenaToRef(inner)
                | HirExprKind::RefToArena(inner)
                | HirExprKind::ObjectField { receiver: inner, .. }
                | HirExprKind::Field { receiver: inner, .. } => stack.push(WriteTask::Expr(inner)),
                HirExprKind::Index { receiver, index, .. } => {
                    stack.push(WriteTask::Expr(index));
                    stack.push(WriteTask::Expr(receiver));
                }
                HirExprKind::Slice { receiver, lo, hi } => {
                    stack.push(WriteTask::Expr(hi));
                    stack.push(WriteTask::Expr(lo));
                    stack.push(WriteTask::Expr(receiver));
                }
                HirExprKind::Binary { lhs, rhs, .. } => {
                    stack.push(WriteTask::Expr(rhs));
                    stack.push(WriteTask::Expr(lhs));
                }
                HirExprKind::ArrayLit { elements }
                | HirExprKind::ObjectConstruct { fields: elements, .. }
                | HirExprKind::EnumConstruct { fields: elements, .. }
                | HirExprKind::MakeClosure { captures: elements, .. } => {
                    for el in elements.iter_mut().rev() {
                        stack.push(WriteTask::Expr(el));
                    }
                }
                HirExprKind::Call { callee, args } => {
                    for a in args.iter_mut().rev() {
                        stack.push(WriteTask::Expr(a));
                    }
                    if callee.direct_callee().is_none() {
                        stack.push(WriteTask::Expr(callee));
                    }
                }
                HirExprKind::If { cond, then_block, else_block } => {
                    if let Some(eb) = else_block {
                        stack.push(WriteTask::Block(eb));
                    }
                    stack.push(WriteTask::Block(then_block));
                    stack.push(WriteTask::Expr(cond));
                }
                HirExprKind::PresenceMatch { bindings, some_block, none_block } => {
                    if let Some(nb) = none_block {
                        stack.push(WriteTask::Block(nb));
                    }
                    stack.push(WriteTask::Block(some_block));
                    for b in bindings.tail.iter_mut().rev() {
                        stack.push(WriteTask::Expr(&mut b.value));
                    }
                    stack.push(WriteTask::Expr(&mut bindings.head.value));
                }
                HirExprKind::Match { scrutinee, arms } => {
                    for arm in arms.iter_mut().rev() {
                        stack.push(WriteTask::Block(&mut arm.body));
                    }
                    stack.push(WriteTask::Expr(scrutinee));
                }
                HirExprKind::Closure { body, .. } => {
                    stack.push(WriteTask::Block(body));
                }
            },
        }
    }
    debug_assert_eq!(next_id, caps_by_id.len(), "implicit MoveBlock pre-order mismatch");
}

#[cfg(test)]
pub(crate) fn test_resolve(
    root: &mut HirBlock,
    params: &[HirParam],
    source_moves: &HashSet<NodeId>,
) -> MoveCapsWork {
    reset_move_caps_work();
    resolve_implicit_move_captures(root, params, source_moves);
    move_caps_work()
}
