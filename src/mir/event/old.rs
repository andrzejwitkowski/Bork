//! The decoders as they were before #572, copied by a script from the base: what the events are compared with. PR B removes this file.
use super::super::body::*;
use super::super::lease::{class_handle_slot, place_field_effect, place_ty, FieldEffects};
use super::super::Summaries;
use crate::ty::TyCtx;

type Take<'a> = (&'static str, bool, &'a Place);

fn rvalue_uses<'a>(r: &'a Rvalue, f: &mut dyn FnMut(Use<'a>)) {
    match r {
        Rvalue::Use(a) | Rvalue::Unary(_, a) | Rvalue::Cast(a, _) => f(Use::Op(a)),
        Rvalue::Binary(_, a, b) => {
            f(Use::Op(a));
            f(Use::Op(b));
        }
        Rvalue::Len(p) => f(Use::Read(p)),
        Rvalue::Slice { base, lo, hi } => {
            f(Use::Op(base));
            f(Use::Op(lo));
            f(Use::Op(hi));
        }
        Rvalue::Closure { captures, arena, .. } => {
            captures.iter().for_each(|c| f(Use::Op(c)));
            f(Use::Arena(arena));
        }
    }
}

impl StmtKind {
    /// Operands and sources are reported before destinations.
    pub fn old_walk<'a>(&'a self, f: &mut dyn FnMut(Use<'a>)) {
        match self {
            StmtKind::Assign(dst, r) => {
                rvalue_uses(r, f);
                f(Use::Def(dst));
            }
            StmtKind::Alloc { dst, arena, .. } => {
                f(Use::Arena(arena));
                f(Use::Def(dst));
            }
            StmtKind::ArenaCreateDynamic { dst, parent, .. } => {
                f(Use::Arena(parent));
                f(Use::Local(*dst));
            }
            StmtKind::RegisterStrongRoot { owner, arena } => {
                f(Use::Arena(owner));
                f(Use::Local(*arena));
            }
            StmtKind::CopyInto { dst, src, arena } | StmtKind::Promote { dst, src, arena } => {
                f(Use::Arena(arena));
                f(Use::Read(src));
                f(Use::Def(dst));
            }
            StmtKind::Borrow { dst, src, .. } => {
                f(Use::Read(src));
                f(Use::Def(dst));
            }
            StmtKind::Move { dst, src } => {
                f(Use::Consume(src));
                f(Use::Def(dst));
            }
            StmtKind::Ref(op) => match op {
                RefOp::Create { dst, source, target, object, .. } => {
                    f(Use::Arena(source));
                    f(Use::Arena(target));
                    f(Use::Op(object));
                    f(Use::Def(dst));
                }
                RefOp::Clone { dst, src } => {
                    f(Use::Op(src));
                    f(Use::Def(dst));
                }
                RefOp::MoveOut { dst, src } => {
                    f(Use::Consume(src));
                    f(Use::Def(dst));
                }
                RefOp::Store { slot, owner, value, .. } => {
                    f(Use::Arena(owner));
                    f(Use::Op(value));
                    f(Use::Def(slot));
                }
                RefOp::Rehome { dst, owner, value, .. } => {
                    f(Use::Arena(owner));
                    f(Use::Op(value));
                    f(Use::Def(dst));
                }
                RefOp::Drop(v) => f(Use::Op(v)),
                RefOp::Eq { dst, lhs, rhs } => {
                    f(Use::Op(lhs));
                    f(Use::Op(rhs));
                    f(Use::Def(dst));
                }
                RefOp::Count { dst, value, .. } | RefOp::IsNone { dst, value } => {
                    f(Use::Op(value));
                    f(Use::Def(dst));
                }
            },
            StmtKind::Observe { obs, object, absent, value } => {
                f(Use::Op(value));
                f(Use::Local(*obs));
                f(Use::Local(*object));
                f(Use::Local(*absent));
            }
            StmtKind::ObservationRegister { arena, obs } => {
                f(Use::Arena(arena));
                f(Use::Local(*obs));
            }
            StmtKind::CollectionSafepoint => {}
            StmtKind::ObservationRelease(l) | StmtKind::StorageLive(l) | StmtKind::StorageDead(l) => {
                f(Use::Local(*l))
            }
            StmtKind::RegisterDrop { arena, place, .. } => {
                f(Use::Arena(arena));
                f(Use::Read(place));
            }
            StmtKind::RegionEnter(r) | StmtKind::RegionExit(r) => f(Use::Region(*r)),
            StmtKind::RegionReset { region, dst } => {
                f(Use::Region(*region));
                f(Use::Local(*dst));
            }
            StmtKind::Intrinsic { dst, args, arena, .. } => {
                args.iter().for_each(|a| f(Use::Op(a)));
                if let Some(a) = arena {
                    f(Use::Arena(a));
                }
                if let Some(d) = dst {
                    f(Use::Def(d));
                }
            }
        }
    }
}

impl TermKind {
    pub fn old_walk<'a>(&'a self, f: &mut dyn FnMut(Use<'a>)) {
        match self {
            TermKind::Switch { value, .. } => f(Use::Op(value)),
            TermKind::Match { scrutinee, arms } => {
                f(Use::Read(scrutinee));
                for arm in arms {
                    for (bound, place) in &arm.bindings {
                        f(Use::Local(*bound));
                        f(Use::Read(place));
                    }
                }
            }
            TermKind::Call { args, hidden, dest, .. } => {
                args.iter().for_each(|a| f(Use::Op(a)));
                hidden.iter().for_each(|a| f(Use::Arena(a)));
                f(Use::Def(dest));
            }
            TermKind::CallClosure { callee, args, hidden, dest, .. } => {
                f(Use::Op(callee));
                args.iter().for_each(|a| f(Use::Op(a)));
                hidden.iter().for_each(|a| f(Use::Arena(a)));
                f(Use::Def(dest));
            }
            TermKind::Goto(_) | TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => {}
        }
    }
}

/// Whether a statement goes on to what its operands lead to (#591). The ones that do not take the bits of a value: a copy keeps what the value
/// depends on (`Ends`), and a handle can be cloned, moved, compared, asked for `None` and dropped when its target is gone, as an expired weak
/// one is (RFC 0008 5.5, `refs.rs`: only `observe`, `rehome`, `store` and the counts read the control of a handle without a lease). What is not
/// named here goes on.
pub fn looks_at_target(s: &StmtKind) -> bool {
    !matches!(s, StmtKind::Assign(_, Rvalue::Use(_)) | StmtKind::Borrow { .. } | StmtKind::Move { .. } | StmtKind::RegisterDrop { .. })
        && !matches!(s, StmtKind::Ref(RefOp::Clone { .. } | RefOp::MoveOut { .. } | RefOp::Eq { .. } | RefOp::IsNone { .. } | RefOp::Drop(_)))
}

/// Single-pass `O(L + S + C + E)` classifier for the capture parameters of a lifted closure body (#558),
/// where `L = body.locals.len()` (initializing `cap_of` and scanning leading `Arg` locals), `S` = statements +
/// terminators, `C = body.env_modes.len()`, and `E` = operands of nested closures.
///
/// Tracks binding/handle immutability (not deep immutability of object contents): a capture `i` stays
/// `true` only if its local slot is never overwritten, moved/consumed, mutably borrowed (`&rw`),
/// passed `ByAddress` to a nested closure, or mutated through a mutating buffer intrinsic or `&rw`
/// reborrow. Only the leading `body.env_modes.len()` `Arg` locals are classified; ordinary parameters
/// are never added to `cap_of` or inspected as captures. Absent entries remain fail-closed (`false`).
pub fn read_only_captures(body: &Body, tcx: &TyCtx) -> Vec<bool> {
    let capture_count = body.env_modes.len();
    if capture_count == 0 {
        return Vec::new();
    }
    count!(capture_ro_index_init, body.locals.len());
    // Build `Local -> capture index` directly from `body.locals` (no brittle `Local(i + 1)` assumption).
    let mut cap_of: Vec<Option<usize>> = vec![None; body.locals.len()];
    for (idx, (local_i, _)) in body
        .locals
        .iter()
        .enumerate()
        .filter(|(_, l)| l.kind == LocalKind::Arg)
        .take(capture_count)
        .enumerate()
    {
        cap_of[local_i] = Some(idx);
    }
    let mut ro = vec![true; capture_count];
    let mark = |l: Local, ro: &mut [bool]| {
        if let Some(Some(i)) = cap_of.get(l.0 as usize) {
            ro[*i] = false;
        }
    };
    let mark_op_if_move = |op: &Operand, ro: &mut [bool]| {
        if let Operand::Move(p) = op {
            if let Some(Some(i)) = cap_of.get(p.local.0 as usize) {
                ro[*i] = false;
            }
        }
    };
    let mark_op_if_rw_reborrow = |op: &Operand, ro: &mut [bool]| {
        if let Operand::Reborrow(p) = op {
            let is_rw = place_ty(body, tcx, p).is_some_and(|t| tcx.is_rw_ref(t));
            if is_rw {
                mark(p.local, ro);
            }
        }
    };
    for block in &body.blocks {
        for stmt in &block.stmts {
            match &stmt.kind {
                StmtKind::Assign(dst, rv) => {
                    mark(dst.local, &mut ro);
                    match rv {
                        Rvalue::Closure { captures, modes, .. } => {
                            for (c, &mode) in captures.iter().zip(modes) {
                                if mode == crate::hir::CaptureMode::ByAddress || matches!(c, Operand::Move(_)) {
                                    if let Some(p) = c.place() {
                                        mark(p.local, &mut ro);
                                    }
                                }
                            }
                        }
                        Rvalue::Use(o) | Rvalue::Unary(_, o) | Rvalue::Cast(o, _) => mark_op_if_move(o, &mut ro),
                        Rvalue::Binary(_, l, r) => {
                            mark_op_if_move(l, &mut ro);
                            mark_op_if_move(r, &mut ro);
                        }
                        Rvalue::Slice { base, lo, hi } => {
                            mark_op_if_move(base, &mut ro);
                            mark_op_if_move(lo, &mut ro);
                            mark_op_if_move(hi, &mut ro);
                        }
                        Rvalue::Len(_) => {}
                    }
                }
                StmtKind::Alloc { dst, .. }
                | StmtKind::CopyInto { dst, .. }
                | StmtKind::Promote { dst, .. } => mark(dst.local, &mut ro),
                StmtKind::ArenaCreateDynamic { dst, .. }
                | StmtKind::RegionReset { dst, .. } => mark(*dst, &mut ro),
                StmtKind::Borrow { dst, src, rw } => {
                    mark(dst.local, &mut ro);
                    if *rw {
                        mark(src.local, &mut ro);
                    }
                }
                StmtKind::Move { dst, src } => {
                    mark(dst.local, &mut ro);
                    mark(src.local, &mut ro);
                }
                StmtKind::Ref(op) => match op {
                    RefOp::Create { dst, object, .. } => {
                        mark(dst.local, &mut ro);
                        mark_op_if_move(object, &mut ro);
                    }
                    RefOp::Clone { dst, src } => {
                        mark(dst.local, &mut ro);
                        mark_op_if_move(src, &mut ro);
                    }
                    RefOp::MoveOut { dst, src } => {
                        mark(dst.local, &mut ro);
                        mark(src.local, &mut ro);
                    }
                    RefOp::Store { slot, value, .. } => {
                        mark(slot.local, &mut ro);
                        mark_op_if_move(value, &mut ro);
                    }
                    RefOp::Rehome { dst, value, .. } => {
                        mark(dst.local, &mut ro);
                        mark_op_if_move(value, &mut ro);
                    }
                    RefOp::Drop(v) => {
                        if let Some(p) = v.place() {
                            mark(p.local, &mut ro);
                        }
                    }
                    RefOp::Eq { dst, lhs, rhs } => {
                        mark(dst.local, &mut ro);
                        mark_op_if_move(lhs, &mut ro);
                        mark_op_if_move(rhs, &mut ro);
                    }
                    RefOp::Count { dst, value, .. } => {
                        mark(dst.local, &mut ro);
                        mark_op_if_move(value, &mut ro);
                    }
                    RefOp::IsNone { dst, value } => {
                        mark(dst.local, &mut ro);
                        mark_op_if_move(value, &mut ro);
                    }
                },
                StmtKind::Observe { obs, object, absent, value } => {
                    mark(*obs, &mut ro);
                    mark(*object, &mut ro);
                    mark(*absent, &mut ro);
                    mark_op_if_move(value, &mut ro);
                }
                StmtKind::Intrinsic { dst, op, args, .. } => {
                    if let Some(d) = dst {
                        mark(d.local, &mut ro);
                    }
                    match op {
                        IntrinsicOp::SlotStore
                        | IntrinsicOp::SlotTake
                        | IntrinsicOp::SlotDrop
                        | IntrinsicOp::BufGrow
                        | IntrinsicOp::SegGrow => {
                            if let Some(p) = args.first().and_then(Operand::place) {
                                mark(p.local, &mut ro);
                            }
                        }
                        IntrinsicOp::SlotViewRw => {
                            if let Some(p) = args.get(1).and_then(Operand::place) {
                                mark(p.local, &mut ro);
                            }
                        }
                        IntrinsicOp::PrintInt
                        | IntrinsicOp::PrintlnInt
                        | IntrinsicOp::PrintStr
                        | IntrinsicOp::PrintlnStr
                        | IntrinsicOp::StringEq
                        | IntrinsicOp::Utf8Valid
                        | IntrinsicOp::StringFromUtf8
                        | IntrinsicOp::Concat
                        | IntrinsicOp::StrongCount
                        | IntrinsicOp::WeakCount
                        | IntrinsicOp::BufAlloc
                        | IntrinsicOp::BufEmpty
                        | IntrinsicOp::SlotLoad
                        | IntrinsicOp::SlotView
                        | IntrinsicOp::BufCap
                        | IntrinsicOp::ArenaOf => {}
                    }
                    for a in args {
                        mark_op_if_move(a, &mut ro);
                    }
                }
                StmtKind::RegisterStrongRoot { .. }
                | StmtKind::ObservationRegister { .. }
                | StmtKind::ObservationRelease(_)
                | StmtKind::RegisterDrop { .. }
                | StmtKind::RegionEnter(_)
                | StmtKind::RegionExit(_)
                | StmtKind::StorageLive(_)
                | StmtKind::StorageDead(_)
                | StmtKind::CollectionSafepoint => {}
            }
        }
        if let Some(term) = &block.term {
            match &term.kind {
                TermKind::Call { args, dest, .. } => {
                    mark(dest.local, &mut ro);
                    for a in args {
                        mark_op_if_move(a, &mut ro);
                        mark_op_if_rw_reborrow(a, &mut ro);
                    }
                }
                TermKind::CallClosure { callee, args, dest, .. } => {
                    mark(dest.local, &mut ro);
                    mark_op_if_move(callee, &mut ro);
                    mark_op_if_rw_reborrow(callee, &mut ro);
                    for a in args {
                        mark_op_if_move(a, &mut ro);
                        mark_op_if_rw_reborrow(a, &mut ro);
                    }
                }
                TermKind::Switch { value, .. } => mark_op_if_move(value, &mut ro),
                TermKind::Match { arms, .. } => {
                    for arm in arms {
                        for (l, _) in &arm.bindings {
                            mark(*l, &mut ro);
                        }
                    }
                }
                TermKind::Goto(_) | TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => {}
            }
        }
    }
    ro
}

pub fn operand_field_effect(body: &Body, tcx: &TyCtx, sums: &Summaries, op: &Operand) -> FieldEffects {
    match op {
        Operand::Const(_) | Operand::Copy(_) | Operand::Reborrow(_) => FieldEffects::empty(),
        Operand::Move(p) => place_field_effect(body, tcx, sums, p),
    }
}

pub fn rvalue_field_effects(body: &Body, tcx: &TyCtx, sums: &Summaries, r: &Rvalue) -> FieldEffects {
    match r {
        Rvalue::Use(a) | Rvalue::Unary(_, a) | Rvalue::Cast(a, _) => operand_field_effect(body, tcx, sums, a),
        Rvalue::Binary(_, a, b) => {
            let mut fx = operand_field_effect(body, tcx, sums, a);
            fx.join(&operand_field_effect(body, tcx, sums, b));
            fx
        }
        Rvalue::Len(_) => FieldEffects::empty(),
        Rvalue::Slice { base, lo, hi } => {
            let mut fx = operand_field_effect(body, tcx, sums, base);
            fx.join(&operand_field_effect(body, tcx, sums, lo));
            fx.join(&operand_field_effect(body, tcx, sums, hi));
            fx
        }
        Rvalue::Closure { .. } => FieldEffects::Unknown,
    }
}

pub fn ref_op_field_effects(body: &Body, tcx: &TyCtx, sums: &Summaries, op: &RefOp) -> FieldEffects {
    let mut fx = FieldEffects::empty();
    match op {
        RefOp::Create { dst, object, .. } => {
            fx.join(&place_field_effect(body, tcx, sums, dst));
            fx.join(&operand_field_effect(body, tcx, sums, object));
        }
        RefOp::Clone { dst, src } => {
            fx.join(&place_field_effect(body, tcx, sums, dst));
            fx.join(&operand_field_effect(body, tcx, sums, src));
        }
        RefOp::Rehome { dst, value, .. } => {
            fx.join(&place_field_effect(body, tcx, sums, dst));
            fx.join(&operand_field_effect(body, tcx, sums, value));
        }
        RefOp::Store { slot, value, .. } => {
            fx.join(&place_field_effect(body, tcx, sums, slot));
            fx.join(&operand_field_effect(body, tcx, sums, value));
        }
        RefOp::MoveOut { dst, src } => {
            fx.join(&place_field_effect(body, tcx, sums, dst));
            fx.join(&place_field_effect(body, tcx, sums, src));
        }
        RefOp::Drop(v) => {
            if let Some(p) = v.place() {
                fx.join(&place_field_effect(body, tcx, sums, p));
            }
        }
        RefOp::Eq { dst, lhs, rhs } => {
            fx.join(&place_field_effect(body, tcx, sums, dst));
            fx.join(&operand_field_effect(body, tcx, sums, lhs));
            fx.join(&operand_field_effect(body, tcx, sums, rhs));
        }
        RefOp::Count { dst, value, .. } | RefOp::IsNone { dst, value } => {
            fx.join(&place_field_effect(body, tcx, sums, dst));
            fx.join(&operand_field_effect(body, tcx, sums, value));
        }
    }
    fx
}

pub fn stmt_field_effects(body: &Body, tcx: &TyCtx, sums: &Summaries, s: &StmtKind) -> FieldEffects {
    match s {
        StmtKind::StorageLive(_)
        | StmtKind::StorageDead(_)
        | StmtKind::RegionEnter(_)
        | StmtKind::RegionExit(_)
        | StmtKind::RegionReset { .. }
        | StmtKind::ArenaCreateDynamic { .. }
        | StmtKind::ObservationRegister { .. }
        | StmtKind::ObservationRelease(_)
        | StmtKind::RegisterStrongRoot { .. }
        | StmtKind::CollectionSafepoint => FieldEffects::empty(),
        StmtKind::Observe { value, .. } => operand_field_effect(body, tcx, sums, value),
        StmtKind::RegisterDrop { place, .. } | StmtKind::Alloc { dst: place, .. } => place_field_effect(body, tcx, sums, place),
        StmtKind::Borrow { dst, src, rw } => {
            let mut fx = place_field_effect(body, tcx, sums, dst);
            if *rw {
                fx.join(&place_field_effect(body, tcx, sums, src));
            }
            fx
        }
        StmtKind::Move { dst, src } => {
            let mut fx = place_field_effect(body, tcx, sums, dst);
            fx.join(&place_field_effect(body, tcx, sums, src));
            fx
        }
        StmtKind::Assign(dst, r) => {
            let mut fx = if class_handle_slot(body, tcx, dst).is_some() { FieldEffects::empty() } else { place_field_effect(body, tcx, sums, dst) };
            fx.join(&rvalue_field_effects(body, tcx, sums, r));
            fx
        }
        StmtKind::Ref(op) => ref_op_field_effects(body, tcx, sums, op),
        // Buffer intrinsics (`SlotStore`/`SlotTake`/`SlotDrop`/`BufGrow`/`SegGrow`) mutate raw buffer slots, not class-object fields;
        // any projected `dst` or moved operand is still recorded. `intrinsic_preserves_fields` stays false for those 5 for buffer revivals.
        StmtKind::Intrinsic { dst, args, .. } => {
            let mut fx = dst.as_ref().map_or_else(FieldEffects::empty, |p| place_field_effect(body, tcx, sums, p));
            for a in args {
                fx.join(&operand_field_effect(body, tcx, sums, a));
            }
            fx
        }
        StmtKind::CopyInto { dst, .. } => place_field_effect(body, tcx, sums, dst),
        StmtKind::Promote { dst, .. } => {
            if dst.is_bare() {
                FieldEffects::empty()
            } else {
                FieldEffects::Unknown
            }
        }
    }
}

pub fn term_direct_field_effects(t: &TermKind, body: &Body, tcx: &TyCtx, sums: &Summaries) -> FieldEffects {
    match t {
        TermKind::Goto(_) | TermKind::Switch { .. } | TermKind::Match { .. } | TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => FieldEffects::empty(),
        TermKind::Call { args, dest, .. } => {
            let mut fx = place_field_effect(body, tcx, sums, dest);
            for a in args {
                fx.join(&operand_field_effect(body, tcx, sums, a));
            }
            fx
        }
        TermKind::CallClosure { .. } => FieldEffects::ClosureUnknown,
    }
}

/// Reading is preserving; moving out of a projected place mutates the field or slot it names.
pub fn operand_preserves(op: &Operand) -> bool {
    match op {
        Operand::Const(_) | Operand::Copy(_) | Operand::Reborrow(_) => true,
        Operand::Move(p) => p.is_bare(),
    }
}

pub fn rvalue_preserves_fields(r: &Rvalue) -> bool {
    match r {
        Rvalue::Use(a) | Rvalue::Unary(_, a) | Rvalue::Cast(a, _) => operand_preserves(a),
        Rvalue::Binary(_, a, b) => operand_preserves(a) && operand_preserves(b),
        Rvalue::Len(_) => true,
        Rvalue::Slice { base, lo, hi } => operand_preserves(base) && operand_preserves(lo) && operand_preserves(hi),
        Rvalue::Closure { .. } => false,
    }
}

pub fn ref_op_preserves_fields(op: &RefOp) -> bool {
    match op {
        RefOp::Create { dst, object, .. } => dst.is_bare() && operand_preserves(object),
        RefOp::Clone { dst, src } => dst.is_bare() && operand_preserves(src),
        RefOp::Rehome { dst, value, .. } => dst.is_bare() && operand_preserves(value),
        RefOp::Store { slot, value, .. } => slot.is_bare() && operand_preserves(value),
        RefOp::MoveOut { dst, src } => dst.is_bare() && src.is_bare(),
        RefOp::Drop(v) => v.place().is_none_or(Place::is_bare),
        RefOp::Eq { dst, lhs, rhs } => dst.is_bare() && operand_preserves(lhs) && operand_preserves(rhs),
        RefOp::Count { dst, value, .. } | RefOp::IsNone { dst, value } => dst.is_bare() && operand_preserves(value),
    }
}

pub fn intrinsic_preserves_fields(op: IntrinsicOp) -> bool {
    match op {
        IntrinsicOp::PrintInt
        | IntrinsicOp::PrintlnInt
        | IntrinsicOp::PrintStr
        | IntrinsicOp::PrintlnStr
        | IntrinsicOp::StringEq
        | IntrinsicOp::Utf8Valid
        | IntrinsicOp::StrongCount
        | IntrinsicOp::WeakCount
        | IntrinsicOp::BufAlloc
        | IntrinsicOp::BufEmpty
        | IntrinsicOp::BufCap
        | IntrinsicOp::SlotLoad
        | IntrinsicOp::SlotView
        | IntrinsicOp::SlotViewRw
        | IntrinsicOp::ArenaOf
        | IntrinsicOp::StringFromUtf8
        | IntrinsicOp::Concat => true,
        IntrinsicOp::SlotStore | IntrinsicOp::SlotTake | IntrinsicOp::SlotDrop | IntrinsicOp::BufGrow | IntrinsicOp::SegGrow => false,
    }
}

pub fn stmt_preserves_fields(s: &StmtKind) -> bool {
    match s {
        StmtKind::StorageLive(_)
        | StmtKind::StorageDead(_)
        | StmtKind::RegionEnter(_)
        | StmtKind::RegionExit(_)
        | StmtKind::RegionReset { .. }
        | StmtKind::ArenaCreateDynamic { .. }
        | StmtKind::ObservationRegister { .. }
        | StmtKind::ObservationRelease(_)
        | StmtKind::RegisterStrongRoot { .. }
        | StmtKind::CollectionSafepoint => true,
        StmtKind::Observe { value, .. } => operand_preserves(value),
        StmtKind::RegisterDrop { place, .. } | StmtKind::Alloc { dst: place, .. } => place.is_bare(),
        StmtKind::Borrow { dst, src, rw } => dst.is_bare() && (!*rw || src.is_bare()),
        StmtKind::Move { dst, src } => dst.is_bare() && src.is_bare(),
        StmtKind::Assign(dst, r) => dst.is_bare() && rvalue_preserves_fields(r),
        StmtKind::Ref(op) => ref_op_preserves_fields(op),
        StmtKind::Intrinsic { dst, op, args, .. } => dst.as_ref().is_none_or(Place::is_bare) && intrinsic_preserves_fields(*op) && args.iter().all(operand_preserves),
        StmtKind::CopyInto { .. } | StmtKind::Promote { .. } => false,
    }
}

/// Whether a terminator keeps every class field as it was: a `Call` only to a `field_preserving` callee, with preserving
/// arguments and a bare destination (a projected one is a field write `block` does not apply to `fo`). Shared by the
/// summary and the caller's transfer, so the two cannot disagree.
pub fn term_preserves_fields(t: &TermKind, sums: &Summaries) -> bool {
    match t {
        TermKind::Goto(_) | TermKind::Switch { .. } | TermKind::Match { .. } | TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => true,
        TermKind::Call { callee, args, dest, .. } => dest.is_bare() && sums.preserves_field_owners(callee) && args.iter().all(operand_preserves),
        TermKind::CallClosure { .. } => false,
    }
}

pub fn take<'a>(what: &'static str, op: &'a Operand) -> Option<Take<'a>> {
    op.place().map(|p| (what, matches!(op, Operand::Move(_)), p))
}

/// The operands a statement takes over, if they are references. Not here, because they only look: `Observe`, `IsNone`, the source of a `Clone`, and a
/// capture that the environment does not own.
pub fn stmt_takes(kind: &StmtKind) -> Vec<Take<'_>> {
    let one = |what, op| take(what, op).into_iter().collect();
    match kind {
        StmtKind::Assign(_, Rvalue::Use(v)) => one("an assignment", v),
        StmtKind::Assign(_, Rvalue::Closure { captures, owned_refs, .. }) => captures.iter().zip(owned_refs).filter(|(_, owned)| **owned).filter_map(|(c, _)| take("a closure", c)).collect(),
        StmtKind::Move { src, .. } => vec![("a move", true, src)],
        StmtKind::Ref(RefOp::Store { value, .. }) => one("a store", value),
        StmtKind::Ref(RefOp::Rehome { value, .. }) => one("a rehome", value),
        StmtKind::Ref(RefOp::Drop(value)) => one("a drop", value),
        StmtKind::Ref(RefOp::Count { value, .. }) => one("a count", value),
        StmtKind::Ref(RefOp::Eq { lhs, rhs, .. }) => take("a comparison", lhs).into_iter().chain(take("a comparison", rhs)).collect(),
        StmtKind::Intrinsic { op: IntrinsicOp::SlotStore, args, .. } => args.get(2).and_then(|v| take("a slot store", v)).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// The arguments of a call. A parameter of type `Ref` belongs to the callee, which releases it; for a `&Ref` parameter the operand is a borrow, not a `Ref`.
pub fn term_takes(kind: &TermKind) -> Vec<Take<'_>> {
    match kind {
        TermKind::Call { args, .. } | TermKind::CallClosure { args, .. } => args.iter().filter_map(|a| take("a call", a)).collect(),
        _ => Vec::new(),
    }
}
