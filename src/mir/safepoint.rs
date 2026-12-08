//! Safepoint verifier (RFC 0008 8.4, #390): the source of truth for where a collection may run.
//!
//! Two independent halves, neither trusting the builder:
//!
//! - **Placement** (this file): every CFG cycle passes a `CollectionSafepoint` (so every backedge, `continue`, nested
//!   loop and recursion-free loop polls), each `Return` is preceded by one, `RegionExit`/`RegionReset` are followed by
//!   one before anything else happens, and a body with calls polls on entry. Drop glue, `bork_arena_pop` and
//!   `bork_arena_reset` are runtime code, not MIR, and never contain a poll.
//! - **State** (`lease.rs`, `sp_check`): at each safepoint and each call (a callee may poll before returning) no T1
//!   window or construction is open, and every value used afterwards that reaches its payload directly has a
//!   protection path. It needs the liveness computed here.
//!
//! Only executable MIR is checked ([`verify_executable`]); the neutral `Mode::Lifetimes` bodies of the planner are not
//! executable and never reach codegen.

use std::collections::{BTreeSet, HashMap};

use super::body::*;
use super::verify::{verify, VerifyError};
use crate::ty::TyCtx;

/// Locals used later, at each point that can collect.
#[derive(Default)]
pub(super) struct LivePoints {
    /// `CollectionSafepoint` statements, by site id (`lease::site_bases`): locals live after it.
    pub stmts: HashMap<u32, BTreeSet<Local>>,
    /// Call terminators, by block: locals live after the call, plus the arguments it is handed.
    pub calls: HashMap<usize, BTreeSet<Local>>,
}

fn place_locals(p: &Place, out: &mut Vec<Local>) {
    out.push(p.local);
    for pr in &p.proj {
        if let Proj::Index(o) = pr {
            if let Operand::Copy(i) | Operand::Move(i) | Operand::Reborrow(i) = &**o {
                place_locals(i, out);
            }
        }
    }
}

/// `(uses, defs)` of one statement or terminator. A bare `Def` defines; any other write needs its base.
fn uses_defs(walk: impl FnOnce(&mut dyn FnMut(Use<'_>))) -> (Vec<Local>, Vec<Local>) {
    let (mut uses, mut defs) = (Vec::new(), Vec::new());
    walk(&mut |u| match u {
        Use::Def(p) if p.is_bare() => defs.push(p.local),
        Use::Def(p) | Use::Read(p) | Use::Consume(p) | Use::Op(Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p)) => place_locals(p, &mut uses),
        Use::Arena(ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l)) => uses.push(*l),
        // The verifier and the lease pass both read `Use::Local` as a definition (`Observe`'s outputs, a region token).
        Use::Local(l) => defs.push(l),
        _ => {}
    });
    (uses, defs)
}

/// One backward step over a statement or terminator: its definitions end the liveness of a local, its uses start it.
fn step(live: &mut BTreeSet<Local>, walk: impl FnOnce(&mut dyn FnMut(Use<'_>))) {
    let (uses, defs) = uses_defs(walk);
    live.retain(|l| !defs.contains(l));
    live.extend(uses);
}

fn successors(body: &Body, b: usize) -> impl Iterator<Item = usize> + '_ {
    body.blocks[b].term.iter().flat_map(|t| t.kind.successors()).map(|s| s.0 as usize)
}

/// `Return` hands the `ret` local to the caller after the final poll, but `walk` reports no read of it.
fn reads_ret(body: &Body, t: &TermKind, live: &mut BTreeSet<Local>) {
    if matches!(t, TermKind::Return) {
        live.insert(body.ret);
    }
}

/// Backward liveness over the CFG, recorded at the points that can collect.
pub(super) fn live_points(body: &Body) -> LivePoints {
    let n = body.blocks.len();
    let mut live_in: Vec<BTreeSet<Local>> = vec![BTreeSet::new(); n];
    let out_of = |bi: usize, live_in: &[BTreeSet<Local>]| -> BTreeSet<Local> { successors(body, bi).flat_map(|s| live_in[s].iter().copied()).collect() };
    let mut changed = true;
    while changed {
        changed = false;
        for bi in (0..n).rev() {
            let block = &body.blocks[bi];
            let mut live = out_of(bi, &live_in);
            if let Some(t) = &block.term {
                step(&mut live, |f| t.kind.walk(f));
                reads_ret(body, &t.kind, &mut live);
            }
            for s in block.stmts.iter().rev() {
                step(&mut live, |f| s.kind.walk(f));
            }
            if live != live_in[bi] {
                live_in[bi] = live;
                changed = true;
            }
        }
    }
    let bases = super::lease::site_bases(body);
    let mut points = LivePoints::default();
    for (bi, block) in body.blocks.iter().enumerate() {
        let mut live = out_of(bi, &live_in);
        if let Some(t) = &block.term {
            if t.kind.is_call() {
                // The result is defined by the call, so it is not yet a payload to protect; the arguments are.
                let mut at = live.clone();
                step(&mut at, |f| t.kind.walk(f));
                points.calls.insert(bi, at);
            }
            step(&mut live, |f| t.kind.walk(f));
            reads_ret(body, &t.kind, &mut live);
        }
        for (si, s) in block.stmts.iter().enumerate().rev() {
            if s.kind == StmtKind::CollectionSafepoint {
                points.stmts.insert(bases[bi] + si as u32, live.clone());
            }
            step(&mut live, |f| s.kind.walk(f));
        }
    }
    points
}

fn is_sp(s: &Statement) -> bool {
    s.kind == StmtKind::CollectionSafepoint
}

/// Placement rules, checked on the CFG alone.
fn placement(body: &Body) -> Vec<VerifyError> {
    let mut errors = Vec::new();
    let mut err = |b: usize, s: Option<usize>, m: String| errors.push(VerifyError { block: Some(BlockId(b as u32)), stmt: s, message: m });
    let n = body.blocks.len();
    // Blocks reachable from the entry.
    let mut reach = vec![false; n];
    let mut stack = vec![0usize];
    while let Some(b) = stack.pop() {
        if std::mem::replace(&mut reach[b], true) {
            continue;
        }
        stack.extend(successors(body, b));
    }
    // A cycle that avoids every safepoint block is a loop that never polls: DFS over the blocks without one.
    let polls: Vec<bool> = body.blocks.iter().map(|b| b.stmts.iter().any(is_sp)).collect();
    let (mut color, mut found) = (vec![0u8; n], None);
    for root in (0..n).filter(|b| reach[*b] && !polls[*b]) {
        if color[root] != 0 || found.is_some() {
            continue;
        }
        let mut path: Vec<(usize, Vec<usize>)> = vec![(root, succ(body, root, &polls))];
        color[root] = 1;
        while let Some((b, next)) = path.last_mut() {
            let b = *b;
            match next.pop() {
                Some(s) if color[s] == 1 => {
                    found = Some((b, s));
                    break;
                }
                Some(s) if color[s] == 0 => {
                    color[s] = 1;
                    let ss = succ(body, s, &polls);
                    path.push((s, ss));
                }
                Some(_) => {}
                None => {
                    color[b] = 2;
                    path.pop();
                }
            }
        }
    }
    if let Some((from, to)) = found {
        err(from, None, format!("SP: the loop through bb{to} (backedge bb{from} -> bb{to}) has no CollectionSafepoint"));
    }
    for (bi, block) in body.blocks.iter().enumerate().filter(|(b, _)| reach[*b]) {
        if matches!(block.term.as_ref().map(|t| &t.kind), Some(TermKind::Return)) && !block.stmts.last().is_some_and(is_sp) {
            err(bi, None, "SP: return is not preceded by a CollectionSafepoint".into());
        }
        for (si, s) in block.stmts.iter().enumerate() {
            if !matches!(s.kind, StmtKind::RegionExit(_) | StmtKind::RegionReset { .. }) {
                continue;
            }
            let rest = &block.stmts[si + 1..];
            // Each exit or reset is polled on its own: a second exit in between would delay the first one's collection.
            let polled = rest.iter().find(|x| !matches!(x.kind, StmtKind::StorageDead(_))).is_some_and(is_sp);
            if !polled {
                err(bi, Some(si), "SP: a region exit or reset is not followed by a CollectionSafepoint".into());
            }
        }
    }
    let has_call = body.blocks.iter().enumerate().any(|(b, k)| reach[b] && k.term.as_ref().is_some_and(|t| t.kind.is_call()));
    if has_call {
        let entry = &body.blocks[0].stmts;
        let first = entry.iter().find(|s| !matches!(s.kind, StmtKind::RegionEnter(_) | StmtKind::StorageLive(_)));
        if !first.is_some_and(is_sp) {
            err(0, None, "SP: a body with calls does not poll on entry".into());
        }
    }
    errors
}

fn succ(body: &Body, b: usize, polls: &[bool]) -> Vec<usize> {
    successors(body, b).filter(|s| !polls[*s]).collect()
}

/// The safepoint condition alone (RFC 0008 8.4): placement from the CFG plus the `SP:` findings of the lease pass. This
/// is what codegen runs on every body before lowering, so executable lowering cannot bypass SP. The other lease rules
/// (T1, Conf) are not enforced by codegen on `main` either; widening it to them is a separate change.
pub fn verify_safepoints(body: &Body, tcx: &TyCtx) -> Vec<VerifyError> {
    let mut errors = placement(body);
    let live = live_points(body);
    errors.extend(super::lease::check_sp(body, tcx, &live).into_iter().filter(|(_, _, m)| m.starts_with("SP:")).map(|(b, s, m)| VerifyError { block: Some(b), stmt: s, message: m }));
    errors
}

/// [`verify`] plus [`verify_safepoints`], for `--emit-mir` and tests.
pub fn verify_executable(body: &Body, tcx: &TyCtx) -> Vec<VerifyError> {
    let errors = verify(body, tcx);
    if errors.is_empty() {
        verify_safepoints(body, tcx)
    } else {
        errors
    }
}

pub fn verify_executable_or_panic(body: &Body, tcx: &TyCtx) {
    let errors = verify_executable(body, tcx);
    if !errors.is_empty() {
        let list: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
        panic!("internal compiler error: invalid MIR for `{}`:\n  {}\n{}", body.name, list.join("\n  "), super::print::print_body(body, tcx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir::Prim;
    use crate::region_walk::RegionSite;
    use crate::span::Span;
    use crate::ty::TyId;

    const R0: RegionId = RegionId(0);
    const R1: RegionId = RegionId(1);

    struct Env {
        tcx: TyCtx,
        int: TyId,
        unit: TyId,
        boolean: TyId,
        weak: TyId,
    }

    fn env() -> Env {
        let mut tcx = TyCtx::new(&Default::default());
        let int = tcx.prim_id(Prim::I32);
        let unit = tcx.prim_id(Prim::Unit);
        let boolean = tcx.prim_id(Prim::Bool);
        let weak = tcx.adap_ref(int);
        Env { tcx, int, unit, boolean, weak }
    }

    fn p(n: u32) -> Place {
        Place::local(Local(n))
    }

    fn stmt(kind: StmtKind) -> Statement {
        Statement { span: Span::default(), node: None, kind, debug: None, region: R0 }
    }

    fn local(ty: TyId, kind: LocalKind) -> LocalDecl {
        LocalDecl { ty, kind, name: None, region: R0 }
    }

    /// `_0` int return, `_1` adaptive `Ref<i32>` var, `_2` dynamic arena, `_3` unit obs, `_4` int object handle, `_5` bool
    /// flag, `_6` int object, `_7` a second dynamic arena. One region `r0`.
    fn mk(e: &Env, blocks: Vec<(Vec<StmtKind>, TermKind)>) -> Body {
        Body {
            name: "f".into(),
            locals: vec![
                local(e.int, LocalKind::Return),
                local(e.weak, LocalKind::Var),
                local(e.unit, LocalKind::Hidden(HiddenKind::DynamicArena)),
                local(e.unit, LocalKind::Temp),
                local(e.int, LocalKind::Val),
                local(e.boolean, LocalKind::Temp),
                local(e.int, LocalKind::Val),
                local(e.unit, LocalKind::Hidden(HiddenKind::DynamicArena)),
            ],
            blocks: blocks
                .into_iter()
                .map(|(s, t)| Block { stmts: s.into_iter().map(stmt).collect(), term: Some(Terminator { span: Span::default(), node: None, kind: t, region: R0 }) })
                .collect(),
            regions: vec![RegionInfo { parent: None, site: RegionSite::Block, arena: 0 }],
            abi: CallAbi::default(),
            ret: Local(0),
            classes: Default::default(),
        }
    }

    const SP: StmtKind = StmtKind::CollectionSafepoint;

    fn go(b: u32) -> TermKind {
        TermKind::Goto(BlockId(b))
    }

    fn branch(then: u32, otherwise: u32) -> TermKind {
        TermKind::Switch { value: Operand::Copy(p(5)), cases: vec![(1, BlockId(then))], otherwise: BlockId(otherwise) }
    }

    fn call(target: u32) -> TermKind {
        TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![], dest: p(0), target: Some(BlockId(target)), ret_borrows: vec![], vec_method: None }
    }

    fn placed(b: &Body) -> Vec<String> {
        placement(b).into_iter().map(|e| e.message).collect()
    }

    fn state(e: &Env, b: &Body) -> Vec<String> {
        let live = live_points(b);
        super::super::lease::check_sp(b, &e.tcx, &live).into_iter().map(|(_, _, m)| m).filter(|m| m.starts_with("SP:")).collect()
    }

    fn has(msgs: &[String], needle: &str) {
        assert!(msgs.iter().any(|m| m.contains(needle)), "expected `{needle}` in {msgs:?}");
    }

    #[test]
    fn a_loop_that_never_polls_is_rejected_and_a_poll_anywhere_on_the_cycle_fixes_it() {
        let e = env();
        let spin = |poll: bool| mk(&e, vec![(vec![], go(1)), (if poll { vec![SP] } else { vec![] }, go(1))]);
        has(&placed(&spin(false)), "no CollectionSafepoint");
        assert_eq!(placed(&spin(true)), Vec::<String>::new());
    }

    #[test]
    fn an_inner_loop_needs_its_own_poll_even_when_the_outer_loop_has_one() {
        let e = env();
        // bb1 (polls) -> bb2 -> bb2 (inner, `continue` shape) or back to bb1; bb3 returns.
        let nested = |inner: bool| {
            mk(
                &e,
                vec![(vec![], go(1)), (vec![SP], branch(2, 3)), (if inner { vec![SP] } else { vec![] }, branch(2, 1)), (vec![SP], TermKind::Return)],
            )
        };
        has(&placed(&nested(false)), "no CollectionSafepoint");
        assert_eq!(placed(&nested(true)), Vec::<String>::new());
    }

    #[test]
    fn every_return_and_every_region_exit_polls() {
        let e = env();
        has(&placed(&mk(&e, vec![(vec![], TermKind::Return)])), "return is not preceded");
        assert_eq!(placed(&mk(&e, vec![(vec![SP], TermKind::Return)])), Vec::<String>::new());
        let exit = |poll: bool| mk(&e, vec![(vec![StmtKind::RegionEnter(R0), StmtKind::RegionExit(R0)].into_iter().chain(poll.then_some(SP)).chain([StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(1)))), SP]).collect(), TermKind::Return)]);
        assert_eq!(placed(&exit(true)), Vec::<String>::new());
        has(&placed(&exit(false)), "region exit or reset is not followed");
        // A region exit followed by anything but a poll: the trailing poll before `return` does not count for it.
        let late = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), StmtKind::RegionExit(R0), StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(1)))), SP], TermKind::Return)]);
        has(&placed(&late), "region exit or reset is not followed");
        // Two exits in a row (a `return` out of two regions): the first one needs its own poll.
        let two = |mid: bool| mk(&e, vec![(vec![StmtKind::RegionEnter(R0), StmtKind::RegionEnter(R1), StmtKind::RegionExit(R1)].into_iter().chain(mid.then_some(SP)).chain([StmtKind::RegionExit(R0), SP]).collect(), TermKind::Return)]);
        assert_eq!(placed(&two(true)), Vec::<String>::new());
        has(&placed(&two(false)), "region exit or reset is not followed");
    }

    #[test]
    fn a_body_with_a_call_polls_on_entry_for_plain_closure_and_recursive_calls() {
        let e = env();
        let with = |first: Vec<StmtKind>, t: TermKind| mk(&e, vec![(first, t), (vec![SP], TermKind::Return)]);
        has(&placed(&with(vec![StmtKind::RegionEnter(R0)], call(1))), "does not poll on entry");
        assert_eq!(placed(&with(vec![StmtKind::RegionEnter(R0), SP], call(1))), Vec::<String>::new());
        let closure = TermKind::CallClosure { callee: Operand::Copy(p(1)), args: vec![], hidden: vec![], dest: p(0), target: Some(BlockId(1)) };
        has(&placed(&with(vec![], closure)), "does not poll on entry");
        // A body that calls itself is just a body with a call.
        let mut recursive = with(vec![], TermKind::Call { callee: "f".into(), args: vec![], hidden: vec![], dest: p(0), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None });
        has(&placed(&recursive), "does not poll on entry");
        recursive.blocks[0].stmts.push(stmt(SP));
        assert_eq!(placed(&recursive), Vec::<String>::new());
    }

    fn observe() -> StmtKind {
        StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(1)) }
    }

    fn read_object() -> StmtKind {
        StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(4))))
    }

    fn init() -> Vec<StmtKind> {
        vec![StmtKind::RegionEnter(R0), StmtKind::Assign(p(1), Rvalue::Use(Operand::Const(Const::None)))]
    }

    /// `Observe`, then a switch on the absent flag: bb1 is the present path (runs `mid`, then `tail`), bb2 the absent one.
    fn observed(e: &Env, mid: Vec<StmtKind>, tail: (Vec<StmtKind>, TermKind), rest: Vec<(Vec<StmtKind>, TermKind)>) -> Body {
        let mut s = init();
        s.push(observe());
        let mut present = mid;
        present.extend(tail.0);
        let mut blocks = vec![(s, branch_absent()), (present, tail.1), (vec![SP], TermKind::Return)];
        blocks.extend(rest);
        mk(e, blocks)
    }

    fn branch_absent() -> TermKind {
        // Case 1 is "absent": that edge drops the pin, the other keeps it (`lease::edges`).
        TermKind::Switch { value: Operand::Copy(p(5)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }
    }

    fn run_alias(e: &Env) -> Body {
        let copy = StmtKind::Assign(p(6), Rvalue::Use(Operand::Copy(p(4))));
        let read = StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6))));
        observed(e, vec![copy, StmtKind::ObservationRelease(Local(3))], (vec![SP, read], TermKind::Return), vec![])
    }

    #[test]
    fn a_payload_handle_used_after_a_safepoint_needs_its_observation_pinned_or_registered() {
        let e = env();
        let run = |mid: Vec<StmtKind>| observed(&e, mid, (vec![SP, read_object()], TermKind::Return), vec![]);
        // Pinned across the safepoint, then used: protected by the pin.
        assert_eq!(state(&e, &run(vec![])), Vec::<String>::new());
        // Registered in the arena: protected until that arena dies.
        assert_eq!(state(&e, &run(vec![StmtKind::ObservationRegister { arena: ArenaTarget::Current, obs: Local(3) }])), Vec::<String>::new());
        // Released before the safepoint and still used after it: nothing keeps the payload alive.
        has(&state(&e, &run(vec![StmtKind::ObservationRelease(Local(3))])), "payload handle _4");
        // A copy of the handle taken before the release depends on the same pin.
        let alias = run_alias(&e);
        has(&state(&e, &alias), "payload handle _6");
        // Released and not used after the safepoint: nothing to protect.
        let done = observed(&e, vec![StmtKind::ObservationRelease(Local(3))], (vec![SP], TermKind::Return), vec![]);
        assert_eq!(state(&e, &done), Vec::<String>::new());
    }

    #[test]
    fn a_payload_handle_across_a_call_is_protected_like_across_a_safepoint() {
        let e = env();
        let across = |release: bool| {
            let mid = if release { vec![StmtKind::ObservationRelease(Local(3))] } else { vec![] };
            observed(&e, mid, (vec![], call(3)), vec![(vec![read_object()], TermKind::Return)])
        };
        assert_eq!(state(&e, &across(false)), Vec::<String>::new());
        has(&state(&e, &across(true)), "after the call");
    }

    #[test]
    fn a_pointer_into_a_dynamic_arena_needs_a_strong_root_that_is_still_open() {
        let e = env();
        let run = |root: bool| {
            let mut s = init();
            s.push(StmtKind::ArenaCreateDynamic { dst: Local(2), parent: ArenaTarget::Current, scoped: false });
            if root {
                s.push(StmtKind::RegisterStrongRoot { owner: ArenaTarget::Current, arena: Local(2) });
            }
            s.push(StmtKind::Alloc { dst: p(6), kind: AllocKind::Array, arena: ArenaTarget::Fresh(2) });
            // Sealed (named) before the safepoint, so only the root decides.
            s.push(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6)))));
            s.push(SP);
            s.push(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6)))));
            mk(&e, vec![(s, TermKind::Return)])
        };
        assert_eq!(state(&e, &run(true)), Vec::<String>::new());
        has(&state(&e, &run(false)), "no strong root");
    }

    #[test]
    fn a_returned_pointer_and_a_merged_dynamic_owner_still_need_a_strong_root() {
        let e = env();
        let create = |a: u32| StmtKind::ArenaCreateDynamic { dst: Local(a), parent: ArenaTarget::Current, scoped: false };
        let alloc = |a: u32| StmtKind::Alloc { dst: p(6), kind: AllocKind::Array, arena: ArenaTarget::Fresh(a) };
        // The returned local is read after the final poll, so it is live at it.
        let ret = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), create(2), alloc(2), StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6)))), SP], TermKind::Return)]);
        has(&state(&e, &ret), "no strong root");
        // Two branches point `_6` into different dynamic arenas: the merge keeps both as possible owners.
        let merged = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0)], branch(1, 2)),
                (vec![create(2), alloc(2), StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6))))], go(3)),
                (vec![create(7), alloc(7), StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6))))], go(3)),
                (vec![SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6))))], TermKind::Return),
            ],
        );
        has(&state(&e, &merged), "no strong root");
    }

    #[test]
    fn a_weak_handle_never_demands_a_live_target() {
        let e = env();
        // `_1` is an adaptive `Ref<i32>` whose target is unknown, live across a safepoint and a call: no SP finding.
        let mut s = init();
        s.push(SP);
        let b = mk(&e, vec![(s, call(1)), (vec![StmtKind::Assign(p(1), Rvalue::Use(Operand::Copy(p(1))))], TermKind::Return)]);
        assert_eq!(state(&e, &b), Vec::<String>::new());
    }

    #[test]
    fn an_object_that_is_still_being_built_must_not_cross_a_call_or_a_safepoint() {
        let e = env();
        let alloc = || StmtKind::Alloc { dst: p(6), kind: AllocKind::Array, arena: ArenaTarget::Current };
        let after = vec![StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6))))];
        // Half-built when the call happens and used afterwards (not handed to the call): rejected.
        has(&state(&e, &mk(&e, vec![(vec![StmtKind::RegionEnter(R0), alloc()], call(1)), (after.clone(), TermKind::Return)])), "under construction");
        // Sealed (read) before the call: fine.
        let sealed = vec![StmtKind::RegionEnter(R0), alloc(), StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6))))];
        assert_eq!(state(&e, &mk(&e, vec![(sealed, call(1)), (after.clone(), TermKind::Return)])), Vec::<String>::new());
        // Half-built on one path only (may-fact, union at the join) and used after the safepoint: rejected.
        let b = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0)], branch(1, 2)),
                (vec![alloc()], go(3)),
                (vec![alloc(), StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6))))], go(3)),
                (vec![SP].into_iter().chain(after).collect(), TermKind::Return),
            ],
        );
        has(&state(&e, &b), "under construction");
    }

    #[test]
    fn a_clone_not_yet_registered_is_an_open_t1_window_at_a_safepoint() {
        let e = env();
        let mut s = init();
        s.push(StmtKind::Ref(RefOp::Clone { dst: p(1), src: Operand::Copy(p(1)) }));
        s.push(SP);
        has(&state(&e, &mk(&e, vec![(s, TermKind::Return)])), "T1 window open");
    }

    #[test]
    fn executable_verification_rejects_a_body_the_builder_left_without_a_poll() {
        let e = env();
        let b = mk(&e, vec![(vec![StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0))))], TermKind::Return)]);
        assert!(verify_executable(&b, &e.tcx).iter().any(|m| m.message.contains("return is not preceded")));
        // Plain `verify` stays the planner's verifier and knows nothing about safepoints.
        assert!(verify(&b, &e.tcx).is_empty());
    }
}
